//! Formats results. Each file is buffered and written under one lock, so
//! output from parallel workers never interleaves.

use std::borrow::Cow;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::{Mutex, MutexGuard};

use regex_automata::{Input, meta::Regex};

use crate::search::{Line, Outcome, Sink};

/// Beyond this a worker takes the lock and streams instead of buffering more.
const MAX_BUFFERED: usize = 1024 * 1024;

const RESET: &[u8] = b"\x1b[0m";
const PATH: &[u8] = b"\x1b[1;35m";
const NUMBER: &[u8] = b"\x1b[32m";
const MATCH: &[u8] = b"\x1b[1;31m";
const DIM: &[u8] = b"\x1b[2m";

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Lines,
    OnlyMatching,
    Count,
    Files,
    Json,
    Quiet,
}

#[derive(Clone)]
pub struct Format {
    pub mode: Mode,
    pub color: bool,
    /// Path on its own line with an aligned gutter below it.
    pub heading: bool,
    pub with_path: bool,
    pub line_numbers: bool,
    pub column: bool,
    pub context: bool,
    pub invert: bool,
    /// Longest text shown per line, in bytes. 0 means no limit.
    pub max_columns: usize,
    /// End file names with NUL (for `xargs -0`).
    pub null: bool,
}

/// The shared end of standard output.
#[derive(Default)]
pub struct Output {
    any: bool,
}

/// Prints the results of one file.
pub struct Printer<'a> {
    fmt: &'a Format,
    re: &'a Regex,
    /// `None` only collects, for a caller that writes in its own order.
    shared: Option<&'a Mutex<Output>>,
    lock: Option<MutexGuard<'a, Output>>,
    /// Write after every buffer; used when there is only one input.
    stream: bool,
    path: Vec<u8>,
    out: Vec<u8>,
    started: bool,
}

impl<'a> Printer<'a> {
    /// `out` is an empty buffer to reuse; `finish` gives it back.
    pub fn new(
        fmt: &'a Format,
        re: &'a Regex,
        shared: &'a Mutex<Output>,
        stream: bool,
        path: Vec<u8>,
        out: Vec<u8>,
    ) -> Self {
        Printer { fmt, re, shared: Some(shared), lock: None, stream, path, out, started: false }
    }

    pub fn collecting(fmt: &'a Format, re: &'a Regex, path: Vec<u8>, out: Vec<u8>) -> Self {
        Printer { fmt, re, shared: None, lock: None, stream: false, path, out, started: false }
    }

    pub fn path(&self) -> &[u8] {
        &self.path
    }

    pub fn into_buffer(self) -> Vec<u8> {
        self.out
    }

    /// Writes per-file summaries and releases standard output.
    pub fn finish(mut self, outcome: &Outcome) -> Vec<u8> {
        match self.fmt.mode {
            Mode::Count if outcome.matches > 0 || !self.fmt.with_path => {
                if self.fmt.with_path {
                    self.path_field();
                    self.out.push(if self.fmt.null { 0 } else { b':' });
                }
                self.number(outcome.matches);
                self.out.push(b'\n');
            }
            Mode::Files if outcome.matches > 0 => {
                self.path_field();
                self.out.push(if self.fmt.null { 0 } else { b'\n' });
            }
            _ => {}
        }
        self.write_out();
        self.out
    }

    fn write_out(&mut self) {
        let Some(shared) = self.shared.filter(|_| !self.out.is_empty()) else { return };
        let mut separator: &[u8] = b"";
        // Always take this lock before stdout's: the other order deadlocks with
        // a worker that is already streaming.
        if self.lock.is_none() {
            // The field is a plain flag, so a poisoned lock is still usable.
            let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
            if shared.any && matches!(self.fmt.mode, Mode::Lines | Mode::OnlyMatching) {
                if self.fmt.heading {
                    separator = b"\n";
                } else if self.fmt.context {
                    separator = b"--\n";
                }
            }
            shared.any = true;
            self.lock = Some(shared);
        }
        write_stdout(&[separator, &self.out]);
        self.out.clear();
    }

    fn styled(&mut self, style: &[u8], text: &[u8]) {
        if self.fmt.color {
            self.out.extend_from_slice(style);
            self.out.extend_from_slice(text);
            self.out.extend_from_slice(RESET);
        } else {
            self.out.extend_from_slice(text);
        }
    }

    fn path_field(&mut self) {
        let path = std::mem::take(&mut self.path);
        self.styled(PATH, &path);
        self.path = path;
    }

    fn number(&mut self, n: u64) {
        push_decimal(&mut self.out, n);
    }

    /// Everything left of the text: path, line number, column.
    fn prefix(&mut self, number: u64, column: Option<usize>, is_match: bool) {
        if self.fmt.heading {
            if self.fmt.with_path && !self.started {
                self.path_field();
                self.out.push(b'\n');
            }
            self.started = true;
            if self.fmt.line_numbers {
                let gutter = match column {
                    Some(c) if self.fmt.column => format!("{number:>5}:{c:<3}"),
                    _ if self.fmt.column => format!("{number:>5}    "),
                    _ => format!("{number:>5}"),
                };
                self.styled(if is_match { NUMBER } else { DIM }, gutter.as_bytes());
                self.styled(DIM, " │ ".as_bytes());
            }
            return;
        }
        let separator = if is_match { b':' } else { b'-' };
        if self.fmt.with_path {
            self.path_field();
            self.out.push(if self.fmt.null { 0 } else { separator });
        }
        if self.fmt.line_numbers {
            if self.fmt.color {
                self.out.extend_from_slice(NUMBER);
            }
            self.number(number);
            if self.fmt.color {
                self.out.extend_from_slice(RESET);
            }
            self.out.push(separator);
        }
        if let Some(c) = column.filter(|_| self.fmt.column) {
            self.number(c as u64);
            self.out.push(separator);
        }
    }

    fn text(&mut self, line: &Line<'_>, highlight: bool, first: Option<&Range<usize>>) {
        let (mut start, mut end) = (line.range.start, line.range.end);
        let max = self.fmt.max_columns;
        if max > 0 && end - start > max {
            // Keep the first match in view, with some text before it.
            let focus = first.map_or(start, |m| m.start);
            start = floor_char(line.buf, focus.saturating_sub(max / 4).max(start), start);
            end = floor_char(line.buf, (start + max).min(end), start);
        }
        if start > line.range.start {
            self.styled(DIM, "…".as_bytes());
        }
        let mut pos = start;
        if highlight && self.fmt.color {
            for m in matches(self.re, line.buf, line.range.clone()) {
                if m.start >= end {
                    break;
                }
                let (from, to) = (m.start.max(start), m.end.min(end));
                if from < to {
                    self.out.extend_from_slice(&line.buf[pos..from]);
                    self.styled(MATCH, &line.buf[from..to]);
                    pos = to;
                }
            }
        }
        self.out.extend_from_slice(&line.buf[pos..end]);
        if end < line.range.end {
            self.styled(DIM, "…".as_bytes());
        }
        self.out.push(b'\n');
    }

    fn json(&mut self, line: &Line<'_>) {
        let kind = if line.is_match { "match" } else { "context" };
        let _ = write!(self.out, "{{\"type\":\"{kind}\",\"path\":");
        json_string(&mut self.out, &String::from_utf8_lossy(&self.path));
        let _ = write!(self.out, ",\"line\":{},\"text\":", line.number);
        let bytes = &line.buf[line.range.clone()];
        let text = String::from_utf8_lossy(bytes);
        json_string(&mut self.out, &text);
        self.out.extend_from_slice(b",\"spans\":[");
        if line.is_match && !self.fmt.invert {
            // Replacing invalid UTF-8 changes lengths; spans must fit the text.
            let is_valid = matches!(text, Cow::Borrowed(_));
            let (mut from, mut shown) = (0, 0);
            let mut position = |to: usize| {
                let piece = &bytes[from..to];
                shown += if is_valid { piece.len() } else { String::from_utf8_lossy(piece).len() };
                from = to;
                shown
            };
            for (i, m) in matches(self.re, line.buf, line.range.clone()).enumerate() {
                let comma = if i > 0 { "," } else { "" };
                let start = position(m.start - line.range.start);
                let end = position(m.end - line.range.start);
                let _ = write!(self.out, "{comma}[{start},{end}]");
            }
        }
        self.out.extend_from_slice(b"]}\n");
    }
}

/// Writes the parts and flushes; exits if standard output is gone.
pub fn write_stdout(parts: &[&[u8]]) {
    let mut stdout = io::stdout().lock();
    let result = parts.iter().try_for_each(|part| stdout.write_all(part));
    if let Err(e) = result.and_then(|()| stdout.flush()) {
        // The reader (`head`, `less`) going away is a normal way to stop.
        if e.kind() == io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        crate::report!("kg: write error: {e}");
        std::process::exit(2);
    }
}

impl Sink for Printer<'_> {
    fn line(&mut self, line: Line<'_>) {
        let has_spans = line.is_match && !self.fmt.invert;
        match self.fmt.mode {
            Mode::Lines => {
                let needs_first = self.fmt.column
                    || (self.fmt.max_columns > 0 && line.range.len() > self.fmt.max_columns);
                let first = if has_spans && needs_first {
                    matches(self.re, line.buf, line.range.clone()).next()
                } else {
                    None
                };
                let column = first.as_ref().map(|m| m.start - line.range.start + 1);
                self.prefix(line.number, column, line.is_match);
                self.text(&line, has_spans, first.as_ref());
            }
            Mode::OnlyMatching if has_spans => {
                let re = self.re;
                for m in matches(re, line.buf, line.range.clone()).filter(|m| !m.is_empty()) {
                    self.prefix(line.number, Some(m.start - line.range.start + 1), true);
                    self.styled(MATCH, &line.buf[m]);
                    self.out.push(b'\n');
                }
            }
            Mode::Json => self.json(&line),
            _ => {}
        }
        if self.out.len() >= MAX_BUFFERED {
            self.write_out();
        }
    }

    fn gap(&mut self) {
        match self.fmt.mode {
            Mode::Lines if self.fmt.heading => self.styled(DIM, "    ⋮\n".as_bytes()),
            Mode::Lines => self.styled(DIM, b"--\n"),
            _ => {}
        }
    }

    fn flush(&mut self) {
        if self.stream {
            self.write_out();
        }
    }
}

/// `write!` and `to_string` cost more than finding the line does.
fn push_decimal(out: &mut Vec<u8>, mut n: u64) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[at..]);
}

/// Non-overlapping matches within one line.
fn matches<'a>(
    re: &'a Regex,
    buf: &'a [u8],
    range: Range<usize>,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let input = Input::new(buf).range(range);
    re.find_iter(input).map(|m| m.range())
}

/// Moves `pos` back to the start of a UTF-8 character, but not below `floor`.
fn floor_char(buf: &[u8], mut pos: usize, floor: usize) -> usize {
    while pos > floor && pos < buf.len() && buf[pos] & 0xC0 == 0x80 {
        pos -= 1;
    }
    pos
}

fn json_string(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    for c in text.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    out.push(b'"');
}
