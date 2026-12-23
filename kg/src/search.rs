//! The search loop: one rolling buffer, whole-buffer regex scans, constant memory.

use std::io::{self, Read};
use std::ops::Range;

use memchr::{memchr, memchr_iter, memrchr};
use regex_automata::{Input, meta::Regex};

pub const BUFFER_SIZE: usize = 64 * 1024;

#[derive(Clone, Copy, PartialEq)]
pub enum Binary {
    /// Stop at the first NUL byte (files found while walking).
    Skip,
    /// Say whether it matches, but do not print lines (files named explicitly).
    Report,
    /// Treat it like any other text.
    Text,
}

#[derive(Clone, Default)]
pub struct SearchOptions {
    pub before: usize,
    pub after: usize,
    pub max_count: Option<u64>,
    pub invert: bool,
    pub line_numbers: bool,
    /// Only whether the file matches is needed.
    pub first_only: bool,
    /// Only the number of matching lines is needed.
    pub count_only: bool,
}

/// A line handed to the sink. `buf` ends at a line boundary, so searching
/// `buf` within `range` sees the correct surroundings for `^`, `$` and `\b`.
pub struct Line<'b> {
    pub buf: &'b [u8],
    /// Excludes the trailing `\n`.
    pub range: Range<usize>,
    /// 1-based; 0 when line numbers were not requested.
    pub number: u64,
    pub is_match: bool,
}

pub trait Sink {
    fn line(&mut self, line: Line<'_>);
    /// Lines were skipped between two printed groups.
    fn gap(&mut self);
    /// A buffer is done; a chance to write out what has accumulated.
    fn flush(&mut self);
}

#[derive(Default)]
pub struct Outcome {
    pub matches: u64,
    /// A match was found in binary data and its lines were withheld.
    pub binary_match: bool,
    /// Binary data ended the search after lines had already matched.
    pub cut_short: bool,
}

pub struct Searcher {
    re: Regex,
    opts: SearchOptions,
    buf: Vec<u8>,
}

/// Progress within one file. Positions are offsets into the current buffer.
struct State {
    matches: u64,
    binary: bool,
    number: u64,
    /// `number` is the number of the line starting here.
    counted_to: usize,
    /// End of the last printed line.
    printed_to: usize,
    printed_any: bool,
    /// Unprinted lines have already left the buffer since the last print.
    gap: bool,
    after_left: usize,
}

impl Searcher {
    pub fn new(re: Regex, opts: SearchOptions) -> Self {
        Self::with_buffer_size(re, opts, BUFFER_SIZE)
    }

    pub fn with_buffer_size(re: Regex, opts: SearchOptions, size: usize) -> Self {
        Searcher { re, opts, buf: vec![0; size.max(1)] }
    }

    /// `eager` searches after every read, so live pipes print immediately.
    /// Otherwise the buffer is filled first, which is faster for files.
    pub fn search<R: Read, S: Sink>(
        &mut self,
        mut reader: R,
        binary: Binary,
        eager: bool,
        sink: &mut S,
    ) -> io::Result<Outcome> {
        let mut buf = std::mem::take(&mut self.buf);
        let result = self.search_in(&mut buf, &mut reader, binary, eager, sink);
        self.buf = buf;
        result
    }

    /// Searches complete lines already in memory, the first being `number`.
    /// Context and match limits need the whole file and are not supported.
    pub fn search_chunk<S: Sink>(
        &mut self,
        text: &[u8],
        number: u64,
        binary: bool,
        sink: &mut S,
    ) -> u64 {
        let mut st = State { number, binary, ..State::new() };
        self.search_region(text, 0, &mut st, sink);
        st.matches
    }

    fn search_in<S: Sink>(
        &self,
        buf: &mut Vec<u8>,
        reader: &mut dyn Read,
        binary: Binary,
        eager: bool,
        sink: &mut S,
    ) -> io::Result<Outcome> {
        let mut st = State::new();
        let mut from = 0; // start of the first unsearched line
        let mut filled = 0;
        loop {
            // A long line or much context left little room: tiny reads are slow.
            if filled > buf.len() / 2 {
                buf.resize(buf.len() * 2, 0);
            }
            let old = filled;
            let mut eof = false;
            while filled < buf.len() {
                match reader.read(&mut buf[filled..]) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
                if eager {
                    break;
                }
            }

            if binary != Binary::Text && !st.binary && memchr(0, &buf[old..filled]).is_some() {
                if binary == Binary::Skip {
                    return Ok(Outcome {
                        matches: st.matches,
                        cut_short: st.matches > 0,
                        ..Default::default()
                    });
                }
                st.binary = true;
            }
            if st.binary {
                // As grep does: binary data may have no line breaks for
                // gigabytes, and a "line" must fit in memory.
                buf[old..filled].iter_mut().filter(|b| **b == 0).for_each(|b| *b = b'\n');
            }

            let end = if eof {
                filled
            } else {
                match memrchr(b'\n', &buf[old..filled]) {
                    Some(i) => old + i + 1,
                    None => continue,
                }
            };
            let done = from < end && self.search_region(&buf[..end], from, &mut st, sink);
            sink.flush();
            if done || eof {
                break;
            }

            let keep = self.context_start(buf, end, 0);
            if self.opts.line_numbers {
                if st.counted_to < keep {
                    st.advance_number(buf, keep);
                }
                st.counted_to -= keep;
            }
            if st.printed_to < keep {
                st.gap = true;
                st.printed_to = 0;
            } else {
                st.printed_to -= keep;
            }
            buf.copy_within(keep..filled, 0);
            filled -= keep;
            from = end - keep;
        }
        Ok(Outcome {
            matches: st.matches,
            binary_match: st.binary && st.matches > 0,
            ..Default::default()
        })
    }

    /// Searches the complete lines in `buf[pos..]`. Returns true when the rest
    /// of the file no longer matters.
    fn search_region<S: Sink>(
        &self,
        buf: &[u8],
        mut pos: usize,
        st: &mut State,
        sink: &mut S,
    ) -> bool {
        let mut hit = self.next_hit(buf, pos);
        while !self.limit_reached(st) {
            let line = if self.opts.invert {
                while let Some(h) = hit.clone().filter(|h| h.start == pos) {
                    pos = h.end;
                    hit = self.next_hit(buf, pos);
                }
                if pos >= buf.len() {
                    break;
                }
                pos..line_end(buf, pos)
            } else {
                match hit.take() {
                    Some(h) => h,
                    None => break,
                }
            };
            pos = line.end;
            st.matches += 1;
            if self.opts.first_only || (st.binary && !self.opts.count_only) {
                return true;
            }
            if !self.opts.count_only {
                self.print_after(buf, line.start, st, sink);
                self.print_match(buf, line, st, sink);
            }
            if !self.opts.invert && !self.limit_reached(st) {
                hit = self.next_hit(buf, pos);
            }
        }
        self.print_after(buf, buf.len(), st, sink);
        self.limit_reached(st) && st.after_left == 0
    }

    fn limit_reached(&self, st: &State) -> bool {
        self.opts.max_count.is_some_and(|max| st.matches >= max)
    }

    /// The next line at or after `pos` that the pattern matches.
    #[inline]
    fn next_hit(&self, buf: &[u8], pos: usize) -> Option<Range<usize>> {
        if pos >= buf.len() {
            return None;
        }
        let at = self.re.search_half(&Input::new(buf).range(pos..).earliest(true))?.offset();
        // `at` is where some match ends. Matches never contain `\n`, so it is on
        // the matching line. Past a final `\n` there is no line to match.
        if at == buf.len() && buf[at - 1] == b'\n' {
            return None;
        }
        let start = memrchr(b'\n', &buf[pos..at]).map_or(pos, |i| pos + i + 1);
        Some(start..line_end(buf, at))
    }

    fn print_match<S: Sink>(&self, buf: &[u8], line: Range<usize>, st: &mut State, sink: &mut S) {
        let first = self.context_start(buf, line.start, st.printed_to);
        let has_context = self.opts.before > 0 || self.opts.after > 0;
        if has_context && st.printed_any && (st.gap || first > st.printed_to) {
            sink.gap();
        }
        let mut pos = first;
        while pos < line.start {
            let end = line_end(buf, pos);
            self.print(buf, pos..end, false, st, sink);
            pos = end;
        }
        self.print(buf, line, true, st, sink);
        st.after_left = self.opts.after;
    }

    fn print_after<S: Sink>(&self, buf: &[u8], limit: usize, st: &mut State, sink: &mut S) {
        while st.after_left > 0 && st.printed_to < limit {
            let line = st.printed_to..line_end(buf, st.printed_to);
            self.print(buf, line, false, st, sink);
            st.after_left -= 1;
        }
    }

    fn print<S: Sink>(
        &self,
        buf: &[u8],
        line: Range<usize>,
        is_match: bool,
        st: &mut State,
        sink: &mut S,
    ) {
        if self.opts.line_numbers {
            st.advance_number(buf, line.start);
        }
        let text_end = if buf[line.end - 1] == b'\n' { line.end - 1 } else { line.end };
        let number = if self.opts.line_numbers { st.number } else { 0 };
        sink.line(Line { buf, range: line.start..text_end, number, is_match });
        if self.opts.line_numbers && text_end < line.end {
            // This line has exactly one line break, so do not scan it again.
            st.number += 1;
            st.counted_to = line.end;
        }
        st.printed_to = line.end;
        st.printed_any = true;
        st.gap = false;
    }

    /// Start of the `before` lines preceding `pos`, going no further than `floor`.
    fn context_start(&self, buf: &[u8], mut pos: usize, floor: usize) -> usize {
        for _ in 0..self.opts.before {
            if pos <= floor {
                break;
            }
            pos = memrchr(b'\n', &buf[floor..pos - 1]).map_or(floor, |i| floor + i + 1);
        }
        pos
    }
}

impl State {
    fn new() -> Self {
        State {
            matches: 0,
            binary: false,
            number: 1,
            counted_to: 0,
            printed_to: 0,
            printed_any: false,
            gap: false,
            after_left: 0,
        }
    }

    #[inline]
    fn advance_number(&mut self, buf: &[u8], to: usize) {
        self.number += memchr_iter(b'\n', &buf[self.counted_to..to]).count() as u64;
        self.counted_to = to;
    }
}

#[inline]
fn line_end(buf: &[u8], pos: usize) -> usize {
    memchr(b'\n', &buf[pos..]).map_or(buf.len(), |i| pos + i + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::{self, PatternOptions};

    #[derive(Default)]
    struct Record(Vec<String>);

    impl Sink for Record {
        fn line(&mut self, l: Line<'_>) {
            let text = String::from_utf8_lossy(&l.buf[l.range]);
            self.0.push(format!("{}{}{}", l.number, if l.is_match { ':' } else { '-' }, text));
        }
        fn gap(&mut self) {
            self.0.push("--".into());
        }
        fn flush(&mut self) {}
    }

    /// Returns at most three bytes per read, to hit every buffer boundary.
    struct Trickle<'a>(&'a [u8]);

    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(out.len()).min(3);
            out[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    /// Obviously-correct reference: test each line on its own.
    fn naive(text: &str, pattern: &str, o: &SearchOptions) -> Vec<String> {
        let re = pattern::build(&[pattern.into()], &PatternOptions::default()).unwrap();
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        let hits: Vec<usize> = (0..lines.len())
            .filter(|&i| re.is_match(lines[i]) != o.invert)
            .take(o.max_count.unwrap_or(u64::MAX) as usize)
            .collect();
        let mut out = Vec::new();
        let mut last = None;
        for (i, line) in lines.iter().enumerate() {
            let is_match = hits.contains(&i);
            let near = hits.iter().any(|&h| i + o.before >= h && i <= h + o.after);
            if !near {
                continue;
            }
            if o.before + o.after > 0 && last.is_some_and(|l| l + 1 != i) {
                out.push("--".into());
            }
            out.push(format!("{}{}{}", i + 1, if is_match { ':' } else { '-' }, line));
            last = Some(i);
        }
        out
    }

    #[test]
    fn agrees_with_naive_search_across_buffer_boundaries() {
        let texts = [
            "",
            "\n",
            "\n\n",
            "foo",
            "foo\n",
            "foo\nbar\n\nbaz foo\nqux\n",
            "a\nb\nc\nfoo\nd\ne\nf\ng\nh\nfoo\nfoo\ni\nj\nk\nl\nbar",
            "a very long line without a break that outgrows the buffer foo\nx\ny\nfoo",
            "h\u{e9}llo\nw\u{f6}rld foo\n\n\n\nfoo bar\nz",
        ];
        let patterns =
            ["foo", "^", "$", "^$", "", "o+", r"\s", r"[^a]+", "^foo$", r"\bbar\b", "zzz", "a|foo"];
        let mut checked = 0;
        for text in texts {
            for pattern in patterns {
                for (before, after) in [(0, 0), (1, 0), (0, 1), (2, 3)] {
                    for invert in [false, true] {
                        for max_count in [None, Some(0), Some(1), Some(2)] {
                            let opts = SearchOptions {
                                before,
                                after,
                                max_count,
                                invert,
                                line_numbers: true,
                                ..Default::default()
                            };
                            let want = naive(text, pattern, &opts);
                            for (size, eager) in [(1, true), (8, false), (4096, false)] {
                                let re = pattern::build(&[pattern.into()], &Default::default());
                                let mut s =
                                    Searcher::with_buffer_size(re.unwrap(), opts.clone(), size);
                                let mut got = Record::default();
                                s.search(Trickle(text.as_bytes()), Binary::Skip, eager, &mut got)
                                    .unwrap();
                                assert_eq!(
                                    got.0, want,
                                    "{text:?} {pattern:?} -B{before} -A{after} invert={invert} \
                                     max={max_count:?} size={size}"
                                );
                                checked += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(checked > 10_000);
    }
}
