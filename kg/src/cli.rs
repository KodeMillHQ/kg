//! Command-line parsing.

use std::io::IsTerminal;
use std::path::PathBuf;

use lexopt::prelude::*;

use crate::pattern::PatternOptions;
use crate::printer::{Format, Mode};
use crate::search::SearchOptions;

pub const HELP: &str = "\
kg - a fast grep with readable output

USAGE
  kg [OPTIONS] PATTERN [PATH...]
  command | kg [OPTIONS] PATTERN

Searches directories recursively, skipping hidden, binary and git-ignored
files. In a terminal, results are grouped by file and coloured; in a pipe they
are plain grep-style lines.

MATCHING
  -e, --regexp PATTERN   Pattern to search for; repeat for several
  -F, --fixed-strings    Treat patterns as plain text, not regex
  -i, --ignore-case      Ignore case
  -S, --smart-case       Ignore case unless the pattern has uppercase letters
  -w, --word-regexp      Match whole words only
  -x, --line-regexp      Match whole lines only
  -v, --invert-match     Select lines that do not match
  -m, --max-count N      Stop after N matching lines per file

FILES
  -g, --glob GLOB        Only search matching files; '!GLOB' excludes
  -t, --type TYPE        Only search a file type (rust, py, js, ...)
      --type-list        List the file types
  -., --hidden           Search hidden files too
  -I, --no-ignore        Search ignored files too
  -L, --follow           Follow symbolic links
  -a, --text             Search binary files as if they were text
  -j, --threads N        Number of threads (default: automatic)

OUTPUT
  -A, -B, -C N           Show N lines after, before or around each match
  -n, --line-number      Show line numbers (default in a terminal)
  -N, --no-line-number   Hide line numbers
      --column           Show the column of the first match, in bytes
  -H, --with-filename    Always show file names
  -h, --no-filename      Never show file names
  -o, --only-matching    Print only the matched text
  -c, --count            Print the number of matching lines per file
  -l, --files-with-matches
                         Print only the names of matching files
  -0, --null             End file names with NUL, for xargs -0
  -q, --quiet            Print nothing; only set the exit status
      --json             Print one JSON object per line
      --sort             Sort by path (uses one thread)
      --stats            Print a summary to standard error
  -p, --pretty           Force terminal formatting, for example into less -R
      --max-columns N    Shorten longer lines (default 400 in a terminal, 0: off)
      --color WHEN       auto, always or never

      --help, --version

EXIT STATUS  0 match found, 1 no match, 2 error
";

pub enum Command {
    Search(Box<Args>),
    TypeList,
    Help,
    Version,
}

pub struct Args {
    pub patterns: Vec<String>,
    pub paths: Vec<PathBuf>,
    pub pattern: PatternOptions,
    pub search: SearchOptions,
    pub format: Format,
    pub globs: Vec<String>,
    pub types: Vec<String>,
    pub hidden: bool,
    pub no_ignore: bool,
    pub follow: bool,
    pub text: bool,
    pub threads: usize,
    pub sort: bool,
    pub stats: bool,
}

pub fn parse() -> Result<Command, lexopt::Error> {
    let tty = std::io::stdout().is_terminal();
    let mut patterns: Vec<String> = Vec::new();
    let mut positional = Vec::new();
    let mut pattern = PatternOptions::default();
    let mut search = SearchOptions::default();
    let mut mode = Mode::Lines;
    let (mut globs, mut types) = (Vec::new(), Vec::new());
    let (mut hidden, mut no_ignore, mut follow, mut text) = (false, false, false, false);
    let (mut sort, mut stats, mut null, mut column, mut pretty) =
        (false, false, false, false, false);
    let mut threads = 0;
    let (mut line_numbers, mut with_path, mut max_columns) = (None, None, None);
    let (mut before, mut after, mut around) = (None, None, 0);
    let mut color = String::from("auto");

    let mut parser = lexopt::Parser::from_env();
    while let Some(arg) = parser.next()? {
        match arg {
            Short('e') | Long("regexp") => patterns.push(parser.value()?.string()?),
            Short('F') | Long("fixed-strings") => pattern.fixed = true,
            Short('i') | Long("ignore-case") => pattern.ignore_case = true,
            Short('S') | Long("smart-case") => pattern.smart_case = true,
            Short('w') | Long("word-regexp") => pattern.word = true,
            Short('x') | Long("line-regexp") => pattern.line = true,
            Short('v') | Long("invert-match") => search.invert = true,
            Short('m') | Long("max-count") => search.max_count = Some(parser.value()?.parse()?),

            Short('g') | Long("glob") => globs.push(parser.value()?.string()?),
            Short('t') | Long("type") => types.push(parser.value()?.string()?),
            Long("type-list") => return Ok(Command::TypeList),
            Short('.') | Long("hidden") => hidden = true,
            Short('I') | Long("no-ignore") => no_ignore = true,
            Short('L') | Long("follow") => follow = true,
            Short('a') | Long("text") => text = true,
            Short('j') | Long("threads") => threads = parser.value()?.parse()?,

            Short('A') | Long("after-context") => after = Some(parser.value()?.parse()?),
            Short('B') | Long("before-context") => before = Some(parser.value()?.parse()?),
            Short('C') | Long("context") => around = parser.value()?.parse()?,
            Short('n') | Long("line-number") => line_numbers = Some(true),
            Short('N') | Long("no-line-number") => line_numbers = Some(false),
            Long("column") => column = true,
            Short('H') | Long("with-filename") => with_path = Some(true),
            Short('h') | Long("no-filename") => with_path = Some(false),
            Short('o') | Long("only-matching") => mode = Mode::OnlyMatching,
            Short('c') | Long("count") => mode = Mode::Count,
            Short('l') | Long("files-with-matches") => mode = Mode::Files,
            Short('q') | Long("quiet") => mode = Mode::Quiet,
            Long("json") => mode = Mode::Json,
            Short('0') | Long("null") => null = true,
            Long("sort") => sort = true,
            Long("stats") => stats = true,
            Short('p') | Long("pretty") => pretty = true,
            Long("max-columns") => max_columns = Some(parser.value()?.parse()?),
            Long("color") => color = parser.value()?.string()?,

            // Recursion is the default; accepted so grep habits keep working.
            Short('r' | 'R') | Long("recursive") => {}
            Long("help") => return Ok(Command::Help),
            Short('V') | Long("version") => return Ok(Command::Version),
            Value(value) => positional.push(value),
            _ => return Err(arg.unexpected()),
        }
    }

    let mut positional = positional.into_iter();
    if patterns.is_empty() {
        let first = positional.next().ok_or("no pattern given (see kg --help)")?;
        patterns.push(first.string()?);
    }
    let paths: Vec<PathBuf> = positional.map(PathBuf::from).collect();

    let color = match color.as_str() {
        "always" => true,
        "never" => false,
        "auto" => {
            pretty
                || (tty
                    && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
                    && std::env::var_os("TERM").is_none_or(|v| v != "dumb"))
        }
        other => return Err(format!("invalid --color '{other}': use auto, always or never").into()),
    };
    let heading = pretty || tty;
    let line_numbers = line_numbers.unwrap_or(heading || column);

    // Context makes no sense for modes that do not print whole lines.
    if matches!(mode, Mode::Lines | Mode::Json) {
        search.before = before.unwrap_or(around);
        search.after = after.unwrap_or(around);
    }
    search.line_numbers = line_numbers || mode == Mode::Json;
    search.first_only = matches!(mode, Mode::Files | Mode::Quiet);
    search.count_only = mode == Mode::Count;

    // One file or standard input needs no name; anything else does.
    let single = paths.len() == 1 && !paths[0].is_dir();
    let format = Format {
        mode,
        color,
        heading,
        with_path: with_path.unwrap_or(!single),
        line_numbers,
        column,
        context: search.before > 0 || search.after > 0,
        invert: search.invert,
        max_columns: max_columns.unwrap_or(if heading { 400 } else { 0 }),
        null,
    };
    Ok(Command::Search(Box::new(Args {
        patterns,
        paths,
        pattern,
        search,
        format,
        globs,
        types,
        hidden,
        no_ignore,
        follow,
        text,
        threads,
        sort,
        stats,
    })))
}
