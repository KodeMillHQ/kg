# kg

A fast grep alternative with readable output.

```sh
kg 'fn \w+_test' src        # regex, recursive
kg -t rust -C2 unwrap       # Rust files only, 2 lines of context
kg -Fw 'user.id' -g '!*.md' # plain text, whole word, skip Markdown
kg -l0 TODO | xargs -0 wc   # file names only
tail -f app.log | kg ERROR  # live pipes print immediately
kg --json panic | jq .line  # structured output
```

In a terminal, results are grouped by file with aligned line numbers and
highlighted matches, and very long lines are shortened around the match. In a
pipe the output is plain `path:text`; add `-n` for line numbers. Hidden, binary
and git-ignored files are skipped (`-.`, `-a` and `-I` include them). Exit
status is 0 for a match, 1 for none, 2 for an error. See `kg --help`.

## How it stays fast

- Whole buffers are scanned with a SIMD-accelerated regex engine; lines are only
  located around actual matches.
- Directories are walked and searched in parallel, with no locks in the hot path.
- A single file over 4 MiB is split between threads, and the results are written
  in order. This does not apply to context (`-A`, `-B`, `-C`), `-m`, `-l`, `-q`,
  or big files found while walking a directory.
- Files are streamed, never memory-mapped, so a log truncated during a search
  cannot crash it. Memory depends on the longest line and the amount of `-B`
  context, not on file size.

To measure it against `rg` and `grep` on your own code:

```sh
cargo build --release && bench/bench.py ~/some/large/checkout
```

## Limits

- No look-around or back-references; those would require a slower engine.
- Matches never span lines.
- UTF-16 files look binary and are skipped.
- `$` does not match before a Windows `\r\n` line end, and `^` does not match
  after a UTF-8 byte order mark.
- With no path, `kg` reads standard input if it is a pipe, and waits for it.
- `--sort` uses one thread.
