# kodemill-cli-tools

Small, fast command-line tools in Rust.

| Tool | What it does |
| --- | --- |
| [`kg`](kg/README.md) | A fast grep alternative with readable output |

## Install on Linux

Needs [Rust](https://rustup.rs) 1.88 or newer.

```sh
./install.sh               # for you, in ~/.local/bin
./install.sh --system      # for all users, in /usr/local/bin (asks for sudo)
./install.sh --prefix DIR  # in DIR/bin
./install.sh --uninstall   # remove; add --system or --prefix if you used it
```

Run it again to upgrade.

## Develop

```sh
cargo build --release      # binaries land in target/release
cargo test --release
```
