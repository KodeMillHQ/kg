//! Runs the real binary against a small tree.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = fs::remove_dir_all(&dir);
        for sub in [".git", "src", "build"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let write = |path: &str, data: &[u8]| fs::write(dir.join(path), data).unwrap();
        write(".gitignore", b"build/\n");
        write(".hidden", b"needle hidden\n");
        write("build/out.txt", b"needle ignored\n");
        write("src/a.rs", b"one\nlet needle = 1;\nthree\nfour\nfive\nNeedle needle\n");
        write("src/b.txt", b"needles\nnothing\n");
        write("bin.dat", b"needle\0\x01\n");
        Tree(dir)
    }

    fn run_with(&self, args: &[&str], stdin: Option<&[u8]>) -> (String, String, i32) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kg"))
            .args(args)
            .current_dir(&self.0)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(data) = stdin {
            child.stdin.take().unwrap().write_all(data).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        (text(out.stdout), text(out.stderr), out.status.code().unwrap())
    }

    fn run(&self, args: &[&str]) -> (String, i32) {
        let (out, _, code) = self.run_with(args, None);
        (out, code)
    }
}

#[test]
fn walks_tree_skipping_hidden_ignored_and_binary() {
    let t = Tree::new("walk");
    let want = "src/a.rs:let needle = 1;\nsrc/a.rs:Needle needle\nsrc/b.txt:needles\n";
    assert_eq!(t.run(&["--sort", "needle"]), (want.into(), 0));
    let (all, _) = t.run(&["--sort", "-l", "-.", "-I", "needle"]);
    assert_eq!(all, ".hidden\nbuild/out.txt\nsrc/a.rs\nsrc/b.txt\n");
}

#[test]
fn filters_files() {
    let t = Tree::new("filters");
    assert_eq!(t.run(&["-l", "-t", "rust", "needle"]).0, "src/a.rs\n");
    assert_eq!(t.run(&["-l", "-g", "!*.rs", "needle"]).0, "src/b.txt\n");
    assert_eq!(t.run(&["-l", "-0", "-g", "*.rs", "needle"]).0, "src/a.rs\0");
    assert_eq!(t.run_with(&["-t", "nope", "x"], None).2, 2);
}

#[test]
fn matching_options() {
    let t = Tree::new("matching");
    let f = "src/a.rs";
    assert_eq!(t.run(&["-ic", "NEEDLE", f]).0, "2\n");
    assert_eq!(t.run(&["-c", "NEEDLE", f]), ("0\n".into(), 1));
    assert_eq!(t.run(&["-Sc", "needle", f]).0, "2\n");
    assert_eq!(t.run(&["-Sc", "Needle", f]).0, "1\n");
    assert_eq!(t.run(&["-F", "1;", f]).0, "let needle = 1;\n");
    assert_eq!(t.run(&["-F", "n.edle", f]).1, 1);
    assert_eq!(t.run(&["-w", "needle", "src/b.txt"]).1, 1);
    assert_eq!(t.run(&["-x", "one|fiv", f]).0, "one\n");
    assert_eq!(t.run(&["-v", "e", f]).0, "four\n");
    assert_eq!(t.run(&["-e", "one", "-e", "four", f]).0, "one\nfour\n");
    assert_eq!(t.run(&["-m1", "needle", f]).0, "let needle = 1;\n");
    assert_eq!(t.run(&["-on", "[Nn]eedle", f]).0, "2:needle\n6:Needle\n6:needle\n");
}

#[test]
fn context_and_layouts() {
    let t = Tree::new("layout");
    assert_eq!(
        t.run(&["-n", "-C1", "needle", "src/a.rs"]).0,
        "1-one\n2:let needle = 1;\n3-three\n--\n5-five\n6:Needle needle\n"
    );
    assert_eq!(
        t.run(&["-p", "--color=never", "-t", "rust", "-A1", "needle"]).0,
        "src/a.rs\n    2 │ let needle = 1;\n    3 │ three\n    ⋮\n    6 │ Needle needle\n"
    );
    assert_eq!(
        t.run(&["--color=always", "-h", "1", "src/a.rs"]).0,
        "let needle = \x1b[1;31m1\x1b[0m;\n"
    );
    assert_eq!(
        t.run(&["--json", "needle", "src/b.txt"]).0,
        "{\"type\":\"match\",\"path\":\"src/b.txt\",\"line\":1,\"text\":\"needles\",\"spans\":[[0,6]]}\n"
    );
}

#[test]
fn long_lines_are_shortened_around_the_match() {
    let t = Tree::new("long");
    let line = format!("{}needle{}\n", "\u{e9}".repeat(500), "b".repeat(500));
    let (out, _, _) = t.run_with(&["-N", "--max-columns", "41", "needle"], Some(line.as_bytes()));
    assert_eq!(out, format!("…{}needle{}…\n", "\u{e9}".repeat(5), "b".repeat(25)));
}

#[test]
fn standard_input() {
    let t = Tree::new("stdin");
    let (out, _, code) = t.run_with(&["b"], Some(b"abc\nxyz\nb"));
    assert_eq!((out.as_str(), code), ("abc\nb\n", 0));
}

#[test]
fn explicit_binary_is_reported_not_printed() {
    let t = Tree::new("binary");
    let (out, err, code) = t.run_with(&["needle", "bin.dat"], None);
    assert_eq!((out.as_str(), code), ("", 0));
    assert!(err.contains("binary file matches"));
    assert_eq!(t.run(&["-a", "needle", "bin.dat"]).0, "needle\0\x01\n");
}

#[test]
fn errors_exit_with_two() {
    let t = Tree::new("errors");
    for args in [&["x", "missing"][..], &["("], &["a\\nb"], &["--bogus", "x"], &[]] {
        let (_, err, code) = t.run_with(args, None);
        assert_eq!(code, 2, "{args:?}");
        assert!(err.starts_with("kg: "), "{args:?}: {err}");
    }
}

/// Outputs over 1 MiB make workers stream while holding the output lock.
#[test]
fn large_parallel_output_neither_deadlocks_nor_interleaves() {
    let t = Tree::new("large");
    let (files, lines) = (16, 60_000);
    for i in 0..files {
        let text = format!("match line of file {i:02} with some padding\n").repeat(lines);
        fs::write(t.0.join(format!("f{i:02}.log")), text).unwrap();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_kg"))
        .args(["-j8", "-g", "*.log", "match"])
        .current_dir(&t.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut out).unwrap();
        tx.send(out).unwrap();
    });
    let out = rx.recv_timeout(std::time::Duration::from_secs(30));
    if out.is_err() {
        child.kill().unwrap();
    }
    child.wait().unwrap();
    let out = out.expect("kg hung");
    assert_eq!(out.lines().count(), files * lines);
    let mut order: Vec<&str> = out.lines().map(|l| l.split(':').next().unwrap()).collect();
    order.dedup();
    assert_eq!(order.len(), files, "each file's lines must be contiguous");
}

#[test]
fn refuses_to_search_its_own_output() {
    let t = Tree::new("own_output");
    let path = t.0.join("src/b.txt");
    let before = fs::read(&path).unwrap();
    for (arg, stdin) in [("src/b.txt", false), ("-", true)] {
        let out = fs::OpenOptions::new().append(true).open(&path).unwrap();
        let input = if stdin { fs::File::open(&path).unwrap().into() } else { Stdio::null() };
        let status = Command::new(env!("CARGO_BIN_EXE_kg"))
            .args(["needle", arg])
            .current_dir(&t.0)
            .stdin(input)
            .stdout(out)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(2));
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}

#[test]
fn parallel_search_of_a_big_file_equals_sequential() {
    let t = Tree::new("parallel");
    let mut text = String::new();
    for i in 0.. {
        match i % 7 {
            0 => text += "needle here and needle there\n",
            1 => text += "\n",
            2 => text += &"wide ".repeat(i % 1000),
            _ => text += "nothing to see on this line\n",
        }
        if i % 5000 == 0 {
            text += &"x".repeat(300_000); // longer than a chunk
        }
        if text.len() > 9 << 20 {
            break;
        }
    }
    fs::write(t.0.join("big"), &text).unwrap();
    for args in [
        &["-n", "needle"][..],
        &["-nv", "e"],
        &["-c", "^"],
        &["-n", "^$"],
        &["-on", "needle"],
        &["--json", "there$"],
        &["-p", "needle"],
        &["absent"],
    ] {
        let run = |j: &str| t.run(&[args, &[j, "big"]].concat());
        assert!(run("-j8") == run("-j1"), "{args:?}");
    }
    fs::write(t.0.join("big"), text + "\0 needle\n").unwrap();
    let run = |j: &str| t.run_with(&["-c", "needle", j, "big"], None);
    assert_eq!(run("-j8"), run("-j1"));
}

#[test]
fn a_file_named_dash_is_not_stdin() {
    let t = Tree::new("dash");
    fs::write(t.0.join("-"), "needle\n").unwrap();
    assert_eq!(t.run(&["-l", "-g", "-", "needle"]).0, "-\n");
    assert_eq!(t.run_with(&["needle", "-"], Some(b"a needle")).0, "a needle\n");
}

#[test]
fn context_nearly_filling_the_buffer_stays_fast() {
    let t = Tree::new("context");
    fs::write(t.0.join("f"), format!("{}\n", "z".repeat(31)).repeat(600_000)).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(t.run(&["-j1", "-B2047", "needle", "f"]).1, 1);
    assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
}

#[test]
fn warns_when_binary_data_cuts_a_search_short() {
    let t = Tree::new("cut");
    let text = format!("needle\n{}\0\nneedle\n", "filler\n".repeat(50_000));
    fs::write(t.0.join("late.txt"), text).unwrap();
    let (out, err, _) = t.run_with(&["-g", "late.txt", "needle"], None);
    assert_eq!(out, "late.txt:needle\n");
    assert!(err.contains("late.txt: stopped at binary data"), "{err}");
}

#[test]
fn json_spans_index_the_emitted_text() {
    let t = Tree::new("spans");
    fs::write(t.0.join("f"), b"a\xff\xffneedle \xc3\xa9 needle\n").unwrap();
    let (out, _) = t.run(&["--json", "needle", "f"]);
    // Each invalid byte became U+FFFD, which is three bytes long.
    assert!(out.contains("\"spans\":[[7,13],[17,23]]"), "{out}");
}

#[test]
fn smart_case_ignores_escapes() {
    let t = Tree::new("smart");
    let input = Some(&b"Foo\nfoo\n"[..]);
    assert_eq!(t.run_with(&["-S", r"\p{Lu}oo"], input).0, "Foo\nfoo\n");
    assert_eq!(t.run_with(&["-S", r"\x46oo"], input).0, "Foo\nfoo\n");
    assert_eq!(t.run_with(&["-S", r"\w*Foo"], input).0, "Foo\n");
}

#[cfg(target_os = "linux")]
#[test]
fn non_utf8_names_and_full_devices() {
    use std::os::unix::ffi::OsStrExt;
    let t = Tree::new("names");
    let name = std::ffi::OsStr::from_bytes(b"n\xff.log");
    fs::write(t.0.join(name), "needle\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kg"))
        .args(["-l0", "-g", "*.log", "needle"])
        .current_dir(&t.0)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"n\xff.log\0");
    let status = Command::new(env!("CARGO_BIN_EXE_kg"))
        .args(["x", "missing"])
        .stderr(fs::OpenOptions::new().write(true).open("/dev/full").unwrap())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}
