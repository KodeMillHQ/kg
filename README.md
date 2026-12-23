# kodemill-grep (kg)

A fast grep alternative in Rust, with readable output.

```sh
kg 'fn \w+_test' src        # regex, recursive
kg -t rust -C2 unwrap       # Rust files only, 2 lines of context
kg -Fw 'user.id' -g '!*.md' # plain text, whole word, skip Markdown
kg -l0 TODO | xargs -0 wc   # file names only
tail -f app.log | kg ERROR  # live pipes print immediately
kg --json panic | jq .line  # structured output
```

In a terminal, matches are grouped by file, highlighted and numbered. In a pipe,
output is plain `path:text` (add `-n` for line numbers). Hidden, binary and
git-ignored files are skipped; `-.`, `-a` and `-I` include them. Exit status is
0 for a match, 1 for none, 2 for an error. See `kg --help` for all options.

## Install

Linux, with [Rust](https://rustup.rs) 1.88 or newer:

```sh
git clone https://github.com/KodeMillHQ/kg.git && cd kg
./install.sh               # in ~/.local/bin
./install.sh --system      # in /usr/local/bin, asks for sudo
./install.sh --uninstall   # remove; add --system if you used it
```

Run it again after `git pull` to upgrade.

Or download a binary for x86_64 or aarch64 from the
[releases](https://github.com/KodeMillHQ/kg/releases). It needs no Rust, only
glibc 2.34 or newer (Ubuntu 22.04, Debian 12, RHEL 9). With the GitHub CLI:

```sh
gh release download -R KodeMillHQ/kg -p "*$(uname -m)-linux.tar.gz"
tar -xzf kg-*-linux.tar.gz && install -Dm755 kg-*-linux/kg ~/.local/bin/kg
```

## Performance

Median time in milliseconds, 11 runs (3 for grep), warm cache, output to a pipe:

| Search | kg | ripgrep 15.2 | GNU grep |
| --- | ---: | ---: | ---: |
| 275 MB file, literal | **11** | 36 | 152 |
| 275 MB file, regex | **28** | 300 | 252 |
| 275 MB file, literal with `-C2` | 40 | **39** | 191 |
| Flutter source tree, literal | **18** | 20 | 189 |
| Flutter source tree, regex | **19** | 21 | 247 |

Measured on an Intel Core Ultra 5 245K (14 threads) with Linux 7.3. To run it on
your own code: `cargo build --release && bench/bench.py ~/some/checkout`

## How it works

| File in `kg/src` | Role |
| --- | --- |
| `cli.rs` | Parses arguments |
| `pattern.rs` | Compiles patterns to a regex that cannot cross lines |
| `search.rs` | Scans a rolling buffer; finds lines only around matches |
| `parallel.rs` | Splits one big file between threads, keeping output in order |
| `printer.rs` | Formats text and JSON |
| `main.rs` | Walks directories in parallel |

- Files are streamed, never memory-mapped, so a log truncated during a search
  cannot crash it. Memory use depends on line length and `-B`, not file size.
- Files over 4 MiB named on the command line are split between threads, except
  with context, `-m`, `-l` or `-q`.

## Limits

- No look-around or back-references, and matches never span lines.
- UTF-16 files look binary and are skipped.
- `$` does not match before `\r\n`, and `^` does not match after a UTF-8 byte
  order mark.
- With no path, `kg` reads standard input if it is a pipe, and waits for it.

## Develop

```sh
cargo build --release      # target/release/kg
cargo test --release
```

To release, set the version in `kg/Cargo.toml`, run `cargo build` to update
`Cargo.lock`, commit, and push a matching tag such as `v0.1.0`. GitHub Actions
tests it, builds the binaries and publishes the release.

## License

[MIT](LICENSE)
