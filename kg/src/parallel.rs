//! Searches one large regular file with several threads.
//!
//! The file is cut into fixed chunks; a chunk owns the lines that start in it.
//! Two short ordered hand-offs keep the result identical to a sequential scan:
//! each chunk passes its line count to the next one before searching, and
//! finished output is written in file order. A worker holds one chunk at a
//! time, so memory is bounded by threads x (chunk + its output).

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};

use memchr::{memchr, memchr_iter, memchr2};
use regex_automata::meta::Regex;

use crate::printer::{Format, Printer, write_stdout};
use crate::search::{Binary, Outcome, SearchOptions, Searcher};

/// Measured break-even. Below this, starting threads costs more than it saves.
pub const MIN_FILE: u64 = 4 * 1024 * 1024;
const CHUNK: usize = 128 * 1024;

/// Hands a value from each chunk to the next, in order.
struct Relay<T> {
    state: Mutex<(usize, T)>,
    moved: Condvar,
}

impl<T> Relay<T> {
    fn new(value: T) -> Self {
        Relay { state: Mutex::new((0, value)), moved: Condvar::new() }
    }

    /// Waits for chunk `i`'s turn. Every claimed chunk must call `pass`.
    fn wait(&self, i: usize) -> MutexGuard<'_, (usize, T)> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.moved.wait_while(guard, |s| s.0 != i).unwrap_or_else(|e| e.into_inner())
    }

    fn pass(&self, mut guard: MutexGuard<'_, (usize, T)>) {
        guard.0 += 1;
        drop(guard);
        self.moved.notify_all();
    }
}

/// What a chunk must know about everything before it.
struct Before {
    line: u64,
    binary: bool,
}

#[derive(Default)]
struct Written {
    outcome: Outcome,
    binary: bool,
    error: Option<io::Error>,
}

#[allow(clippy::too_many_arguments)]
pub fn search(
    file: &File,
    len: u64,
    threads: usize,
    re: &Regex,
    opts: &SearchOptions,
    fmt: &Format,
    path: &[u8],
    binary: Binary,
) -> io::Result<Outcome> {
    let chunks = len.div_ceil(CHUNK as u64) as usize;
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let before = Relay::new(Before { line: 1, binary: false });
    let written = Relay::new(Written::default());

    let work = || {
        let mut searcher = Searcher::new(re.clone(), opts.clone());
        let highlight = re.clone();
        let (mut buf, mut out) = (Vec::new(), Vec::new());
        while !stop.load(Relaxed) {
            let i = next.fetch_add(1, Relaxed);
            if i >= chunks {
                break;
            }
            let zap = binary != Binary::Text;
            let (lines, error) = match read_lines(file, i, CHUNK, len, zap, &mut buf) {
                Ok(lines) => (lines, None),
                Err(e) => (0..0, Some(e)),
            };
            let has_nul = zap && memchr(0, &buf[lines.clone()]).is_some();
            if has_nul {
                buf[lines.clone()].iter_mut().filter(|b| **b == 0).for_each(|b| *b = b'\n');
            }
            let text = &buf[lines];
            let breaks =
                if opts.line_numbers { memchr_iter(b'\n', text).count() as u64 } else { 0 };

            let mut turn = before.wait(i);
            let first_line = turn.1.line;
            turn.1.line += breaks;
            turn.1.binary |= has_nul;
            let is_binary = turn.1.binary;
            before.pass(turn);

            let mut printer = Printer::collecting(fmt, &highlight, path.into(), out);
            let matches = searcher.search_chunk(text, first_line, is_binary, &mut printer);
            out = printer.into_buffer();

            let mut turn = written.wait(i);
            let done = &mut turn.1;
            if done.error.is_none() && !done.outcome.binary_match {
                write_stdout(&[&out]);
                done.outcome.matches += matches;
                done.binary |= is_binary;
                // Same as the sequential search: one hit in binary data is enough.
                if is_binary && matches > 0 && !opts.count_only {
                    done.outcome.binary_match = true;
                }
                done.error = error;
                if done.error.is_some() || done.outcome.binary_match {
                    stop.store(true, Relaxed);
                }
            }
            written.pass(turn);
            out.clear();
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads.min(chunks) {
            scope.spawn(work);
        }
        work();
    });

    let done = written.state.into_inner().unwrap_or_else(|e| e.into_inner()).1;
    match done.error {
        Some(e) => Err(e),
        None => Ok(Outcome {
            matches: done.outcome.matches,
            binary_match: done.binary && done.outcome.matches > 0,
            ..Default::default()
        }),
    }
}

/// Reads the lines that start in chunk `i` and returns where they are in `buf`.
/// With `zap`, NUL ends a line too: binary data may have no line breaks for
/// gigabytes, and a line must fit in memory.
fn read_lines(
    file: &File,
    i: usize,
    chunk: usize,
    len: u64,
    zap: bool,
    buf: &mut Vec<u8>,
) -> io::Result<Range<usize>> {
    let line_break = |text: &[u8]| memchr2(b'\n', if zap { 0 } else { b'\n' }, text);
    // One byte early, to see whether a line starts exactly at the boundary.
    let lead = usize::from(i > 0);
    let base = (i * chunk - lead) as u64;
    let mut want = chunk + lead;
    let mut filled = 0;
    let mut start = 0;
    loop {
        want = want.min((len - base) as usize);
        if buf.len() < want {
            buf.resize(want, 0);
        }
        let old = filled;
        while filled < want {
            match file.read_at(&mut buf[filled..want], base + filled as u64) {
                Ok(0) => break, // the file shrank
                Ok(n) => filled += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let eof = filled < want || base + filled as u64 == len;
        if old == 0 {
            if lead == 1 {
                match line_break(&buf[..filled]) {
                    Some(at) if at < chunk => start = at + 1,
                    _ => return Ok(0..0), // an earlier line covers this chunk
                }
            }
            if eof {
                return Ok(start..filled);
            }
            if line_break(&buf[filled - 1..filled]).is_some() {
                return Ok(start..filled);
            }
        } else if let Some(at) = line_break(&buf[old..filled]) {
            return Ok(start..old + at + 1);
        } else if eof {
            return Ok(start..filled);
        }
        // The last line runs into the next chunk.
        want = filled + filled.max(64 * 1024) / 4;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_cover_every_line_exactly_once() {
        let path = std::env::temp_dir().join(format!("kg-chunks-{}", std::process::id()));
        let texts = [
            "a\nbb\n\n\nccc\nlong line crossing several chunks\nx".to_string(),
            "no line break at all, and longer than a chunk".into(),
            "\n".repeat(20),
            "nul\0ends\0lines\0too\n\0\0x".into(),
            format!("{}\nend\n", "y".repeat(70_000)),
        ];
        for text in &texts {
            std::fs::write(&path, text).unwrap();
            let file = File::open(&path).unwrap();
            let len = text.len() as u64;
            let sizes = (1..=40).chain([4096]).filter(|size| text.len() / size < 2000);
            for (chunk, zap) in sizes.flat_map(|size| [(size, false), (size, true)]) {
                let (mut joined, mut buf) = (Vec::new(), Vec::new());
                for i in 0..text.len().div_ceil(chunk) {
                    let lines = read_lines(&file, i, chunk, len, zap, &mut buf).unwrap();
                    let ends_line = |b: &u8| *b == b'\n' || (zap && *b == 0);
                    assert!(
                        joined.is_empty()
                            || lines.is_empty()
                            || joined.last().is_some_and(ends_line)
                    );
                    joined.extend_from_slice(&buf[lines]);
                }
                assert_eq!(joined, text.as_bytes(), "chunk={chunk} zap={zap}");
            }
        }
        std::fs::remove_file(&path).unwrap();
    }
}
