//! Turns user patterns into one regex that can never match across a line break.
//!
//! That guarantee is what lets the searcher scan whole buffers at once instead
//! of splitting them into lines first, which is where most of the speed is.

use regex_automata::meta::Regex;
use regex_automata::util::syntax;
use regex_syntax::hir::{
    Class, ClassBytes, ClassBytesRange, ClassUnicode, ClassUnicodeRange, Hir, HirKind, Look,
    Repetition,
};

#[derive(Default)]
pub struct PatternOptions {
    pub fixed: bool,
    pub ignore_case: bool,
    pub smart_case: bool,
    pub word: bool,
    pub line: bool,
}

pub fn build(patterns: &[String], opts: &PatternOptions) -> Result<Regex, String> {
    let ignore_case = opts.ignore_case
        || (opts.smart_case && !patterns.iter().any(|p| has_uppercase(p, opts.fixed)));
    let config = syntax::Config::new()
        .case_insensitive(ignore_case)
        .multi_line(true)
        .utf8(false);

    let mut branches = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        let hir = if opts.fixed {
            syntax::parse_with(&regex_syntax::escape(pattern), &config)
        } else {
            syntax::parse_with(pattern, &config)
        }
        .map_err(|e| e.to_string())?;
        branches.push(single_line(&hir)?);
    }

    let mut hir = Hir::alternation(branches);
    if opts.line {
        hir = Hir::concat(vec![Hir::look(Look::StartLF), hir, Hir::look(Look::EndLF)]);
    } else if opts.word {
        hir = Hir::concat(vec![
            Hir::look(Look::WordStartHalfUnicode),
            hir,
            Hir::look(Look::WordEndHalfUnicode),
        ]);
    }

    Regex::builder()
        .configure(Regex::config().utf8_empty(false))
        .build_from_hir(&hir)
        .map_err(|e| e.to_string())
}

/// Uppercase letters that are part of an escape (`\W`, `\p{Lu}`, `\x4A`) do not count.
fn has_uppercase(pattern: &str, fixed: bool) -> bool {
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '\\' && !fixed {
            let digits = match chars.next() {
                Some('p' | 'P') => 1,
                Some('x') => 2,
                Some('u') => 4,
                Some('U') => 8,
                _ => continue,
            };
            if chars.as_str().starts_with('{') {
                chars.find(|&c| c == '}');
            } else {
                chars.nth(digits - 1);
            }
        } else if c.is_uppercase() {
            return true;
        }
    }
    false
}

/// Removes `\n` from every class and drops capture groups, which we never read.
fn single_line(hir: &Hir) -> Result<Hir, String> {
    let all = |subs: &[Hir]| subs.iter().map(single_line).collect::<Result<Vec<_>, _>>();
    Ok(match hir.kind() {
        HirKind::Empty => Hir::empty(),
        HirKind::Literal(lit) => {
            if lit.0.contains(&b'\n') {
                return Err("a pattern cannot contain a line break: search is per line".into());
            }
            Hir::literal(lit.0.clone())
        }
        HirKind::Class(Class::Unicode(class)) => {
            let mut class = class.clone();
            class.difference(&ClassUnicode::new([ClassUnicodeRange::new('\n', '\n')]));
            Hir::class(Class::Unicode(class))
        }
        HirKind::Class(Class::Bytes(class)) => {
            let mut class = class.clone();
            class.difference(&ClassBytes::new([ClassBytesRange::new(b'\n', b'\n')]));
            Hir::class(Class::Bytes(class))
        }
        // `\A` and `\z` mean the line here, since a line is all a match can see.
        HirKind::Look(Look::Start) => Hir::look(Look::StartLF),
        HirKind::Look(Look::End) => Hir::look(Look::EndLF),
        HirKind::Look(look) => Hir::look(*look),
        HirKind::Repetition(rep) => Hir::repetition(Repetition {
            min: rep.min,
            max: rep.max,
            greedy: rep.greedy,
            sub: Box::new(single_line(&rep.sub)?),
        }),
        HirKind::Capture(cap) => single_line(&cap.sub)?,
        HirKind::Concat(subs) => Hir::concat(all(subs)?),
        HirKind::Alternation(subs) => Hir::alternation(all(subs)?),
    })
}
