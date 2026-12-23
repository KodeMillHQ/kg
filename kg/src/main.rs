#![forbid(unsafe_code)]

/// `eprintln!` panics when standard error cannot be written.
#[macro_export]
macro_rules! report {
    ($($arg:tt)*) => {{
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("{}\n", format_args!($($arg)*)));
    }};
}

mod cli;
#[cfg(unix)]
mod parallel;
mod pattern;
mod printer;
mod search;

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use ignore::overrides::OverrideBuilder;
use ignore::types::TypesBuilder;
use ignore::{DirEntry, WalkBuilder, WalkState};
use regex_automata::meta::Regex;
use same_file::Handle;

use cli::{Args, Command};
use printer::{Mode, Output, Printer};
use search::{Binary, Outcome, Searcher};

/// More threads than this mostly contend on the file system.
const MAX_DEFAULT_THREADS: usize = 12;
/// Far beyond any benefit; keeps a typo from exhausting the machine.
const MAX_THREADS: usize = 256;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct Totals {
    files: AtomicU64,
    matched_files: AtomicU64,
    lines: AtomicU64,
    failed: AtomicBool,
}

impl Totals {
    fn error(&self, message: impl std::fmt::Display) {
        self.failed.store(true, Relaxed);
        crate::report!("kg: {message}");
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            crate::report!("kg: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<u8> {
    let mut args = match cli::parse()? {
        Command::Search(args) => args,
        Command::Help => return print(cli::HELP),
        Command::Version => return print(concat!("kg ", env!("CARGO_PKG_VERSION"), "\n")),
        Command::TypeList => {
            let mut text = String::new();
            for def in TypesBuilder::new().add_defaults().definitions() {
                text += &format!("{}: {}\n", def.name(), def.globs().join(", "));
            }
            return print(&text);
        }
    };
    let started = Instant::now();
    let re = pattern::build(&args.patterns, &args.pattern)?;

    let default_path = args.paths.is_empty();
    if default_path {
        let path = if stdin_has_data() { "-" } else { "." };
        args.paths.push(path.into());
        args.format.with_path &= path != "-";
    }

    let totals = Totals::default();
    let output = Mutex::new(Output::default());
    if let [path] = args.paths.as_slice()
        && !path.is_dir()
    {
        let is_stdin = path == Path::new("-");
        Worker::new(&args, &re, &totals, &output, true).search_path(path, true, is_stdin);
    } else {
        search_tree(&args, &re, &totals, &output, default_path)?;
    }

    let matched = totals.matched_files.load(Relaxed);
    if args.stats {
        crate::report!(
            "{} matching lines in {matched} files; {} files searched in {:.1} ms",
            totals.lines.load(Relaxed),
            totals.files.load(Relaxed),
            started.elapsed().as_secs_f64() * 1000.0,
        );
    }
    let failed = totals.failed.load(Relaxed);
    Ok(match (matched > 0, failed) {
        (true, true) if args.format.mode == Mode::Quiet => 0,
        (_, true) => 2,
        (true, false) => 0,
        (false, false) => 1,
    })
}

fn print(text: &str) -> Result<u8> {
    match io::stdout().write_all(text.as_bytes()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(0),
    }
}

fn search_tree(
    args: &Args,
    re: &Regex,
    totals: &Totals,
    output: &Mutex<Output>,
    strip_dot: bool,
) -> Result<()> {
    let mut walk = WalkBuilder::new(&args.paths[0]);
    for path in &args.paths[1..] {
        walk.add(path);
    }
    walk.hidden(!args.hidden).follow_links(args.follow).skip_stdout(true);
    if args.no_ignore {
        walk.ignore(false).git_ignore(false).git_global(false).git_exclude(false).parents(false);
    }
    if !args.globs.is_empty() {
        let mut overrides = OverrideBuilder::new(".");
        for glob in &args.globs {
            overrides.add(glob)?;
        }
        walk.overrides(overrides.build()?);
    }
    if !args.types.is_empty() {
        let mut types = TypesBuilder::new();
        types.add_defaults();
        for name in &args.types {
            types.select(name);
        }
        walk.types(types.build()?);
    }

    let threads = thread_count(args);
    if args.sort || threads == 1 {
        walk.sort_by_file_path(Path::cmp);
        let mut worker = Worker::new(args, re, totals, output, true);
        for entry in walk.build() {
            if worker.visit(entry, strip_dot) == WalkState::Quit {
                break;
            }
        }
    } else {
        walk.threads(threads).build_parallel().run(|| {
            let mut worker = Worker::new(args, re, totals, output, false);
            Box::new(move |entry| worker.visit(entry, strip_dot))
        });
    }
    Ok(())
}

fn thread_count(args: &Args) -> usize {
    match args.threads {
        0 => std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_DEFAULT_THREADS),
        n => n.min(MAX_THREADS),
    }
}

/// One thread's state, reused for every file it handles.
struct Worker<'a> {
    args: &'a Args,
    totals: &'a Totals,
    output: &'a Mutex<Output>,
    searcher: Searcher,
    /// For highlighting. Like the searcher's, a clone with its own scratch
    /// space, so threads never contend.
    re: Regex,
    stream: bool,
    out: Vec<u8>,
}

impl<'a> Worker<'a> {
    fn new(
        args: &'a Args,
        re: &Regex,
        totals: &'a Totals,
        output: &'a Mutex<Output>,
        stream: bool,
    ) -> Self {
        Worker {
            args,
            totals,
            output,
            searcher: Searcher::new(re.clone(), args.search.clone()),
            re: re.clone(),
            stream,
            out: Vec::new(),
        }
    }

    fn visit(
        &mut self,
        entry: std::result::Result<DirEntry, ignore::Error>,
        strip_dot: bool,
    ) -> WalkState {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                self.totals.error(e);
                return WalkState::Continue;
            }
        };
        // Named inputs may be pipes or devices; found ones must be real files.
        let explicit = entry.depth() == 0;
        let wanted = entry.is_stdin()
            || entry.file_type().is_some_and(|t| t.is_file() || (explicit && !t.is_dir()));
        if !wanted {
            return WalkState::Continue;
        }
        let path = entry.path();
        let path = if strip_dot { path.strip_prefix(".").unwrap_or(path) } else { path };
        let found = self.search_path(path, explicit, entry.is_stdin());
        if found && self.args.format.mode == Mode::Quiet {
            return WalkState::Quit;
        }
        WalkState::Continue
    }

    /// Returns whether anything matched.
    fn search_path(&mut self, path: &Path, explicit: bool, is_stdin: bool) -> bool {
        let name = if is_stdin { Path::new("<stdin>") } else { path };
        // The walker already skips this case for files it finds.
        if explicit && is_output(path, is_stdin) {
            self.totals.error(format_args!("{}: input file is also the output", name.display()));
            return false;
        }
        let binary = match (self.args.text, explicit) {
            (true, _) => Binary::Text,
            (false, true) => Binary::Report,
            (false, false) => Binary::Skip,
        };
        let out = std::mem::take(&mut self.out);
        let mut printer = Printer::new(
            &self.args.format,
            &self.re,
            self.output,
            self.stream,
            name.as_os_str().as_encoded_bytes().to_vec(),
            out,
        );
        let result = if is_stdin {
            self.searcher.search(io::stdin().lock(), binary, true, &mut printer)
        } else {
            File::open(path).and_then(|file| {
                #[cfg(unix)]
                if let Some((len, threads)) = split(self.args, &file, explicit) {
                    let (search, fmt) = (&self.args.search, &self.args.format);
                    let name = printer.path();
                    return parallel::search(
                        &file, len, threads, &self.re, search, fmt, name, binary,
                    );
                }
                // A named pipe may be live, like standard input.
                let eager = explicit && file.metadata().is_ok_and(|m| !m.is_file());
                self.searcher.search(file, binary, eager, &mut printer)
            })
        };
        let outcome = result.unwrap_or_else(|e| {
            self.totals.error(format_args!("{}: {e}", path.display()));
            Outcome::default()
        });
        self.out = printer.finish(&outcome);
        if outcome.binary_match
            && matches!(self.args.format.mode, Mode::Lines | Mode::OnlyMatching | Mode::Json)
        {
            crate::report!("kg: {}: binary file matches (use -a to print)", path.display());
        }
        if outcome.cut_short && self.args.format.mode != Mode::Quiet {
            crate::report!(
                "kg: {}: stopped at binary data after a match (use -a to search it all)",
                path.display()
            );
        }
        self.totals.files.fetch_add(1, Relaxed);
        self.totals.lines.fetch_add(outcome.matches, Relaxed);
        if outcome.matches > 0 {
            self.totals.matched_files.fetch_add(1, Relaxed);
        }
        outcome.matches > 0
    }
}

/// The length and thread count, if this file is worth searching in parallel.
#[cfg(unix)]
fn split(args: &Args, file: &File, explicit: bool) -> Option<(u64, usize)> {
    let (search, fmt) = (&args.search, &args.format);
    // These depend on earlier lines, or usually stop early anyway.
    if !explicit
        || args.paths.len() != 1
        || search.first_only
        || search.max_count.is_some()
        || fmt.context
        || (fmt.heading && fmt.with_path)
    {
        return None;
    }
    let threads = thread_count(args);
    let meta = file.metadata().ok()?;
    (threads > 1 && meta.is_file() && meta.len() >= parallel::MIN_FILE)
        .then_some((meta.len(), threads))
}

/// Searching the file we are writing to would never end.
fn is_output(path: &Path, is_stdin: bool) -> bool {
    let input = || if is_stdin { Handle::stdin() } else { Handle::from_path(path) };
    Handle::stdout().is_ok_and(|out| {
        out.as_file().metadata().is_ok_and(|m| m.is_file())
            && input().is_ok_and(|input| input == out)
    })
}

/// Whether standard input is something to search, rather than a terminal or
/// `/dev/null` as in cron jobs and editors.
#[cfg(unix)]
fn stdin_has_data() -> bool {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;
    let Ok(fd) = io::stdin().as_fd().try_clone_to_owned() else { return false };
    File::from(fd).metadata().is_ok_and(|m| {
        let t = m.file_type();
        t.is_file() || t.is_fifo() || t.is_socket()
    })
}

#[cfg(not(unix))]
fn stdin_has_data() -> bool {
    !io::IsTerminal::is_terminal(&io::stdin())
}
