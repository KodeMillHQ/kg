#!/usr/bin/env python3
"""Compare kg with other greps: speed and, for ripgrep, identical output.

  bench/bench.py SOURCE_TREE [-r RUNS] [NAME=BINARY ...]

SOURCE_TREE is any large checkout. A ~350 MB file built from its text files is
cached in ~/.cache/kg-bench. Extra binaries (such as an older kg) get a column.
Runs are interleaved in random order; times are min/median milliseconds with a
warm cache, reading the output through a pipe.
"""
import argparse, os, random, shutil, statistics, subprocess, sys, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CASES = [
    ("literal", ["RenderObject"]), ("absent", ["zqxjkv"]), ("ignore case", ["-i", "renderobject"]),
    ("regex", ["[a-z]+_[0-9]+x"]), ("word", ["-w", "build"]), ("dense", ["e"]),
    ("invert", ["-v", "e"]), ("count", ["-c", "e"]), ("context", ["-C2", "setState"]),
]

def build_big(tree, size=350 << 20):
    path = os.path.expanduser("~/.cache/kg-bench/big.txt")
    if os.path.exists(path):
        return path
    data = bytearray()
    for folder, dirs, files in os.walk(tree):
        dirs[:] = sorted(d for d in dirs if not d.startswith("."))
        for name in sorted(files):
            full = os.path.join(folder, name)
            if len(data) < size // 4 and os.path.isfile(full) and os.path.getsize(full) < 1 << 20:
                text = open(full, "rb").read()
                if b"\0" not in text:
                    data += text + b"\n"
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as out:
        for _ in range(max(1, size // max(1, len(data)))):
            out.write(data)
    return path

BUFFER = bytearray(1 << 20)

def timed(cmd, cwd):
    start = time.perf_counter()
    with subprocess.Popen(cmd, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, bufsize=0) as p:
        while p.stdout.readinto(BUFFER):
            pass
    if p.returncode not in (0, 1):
        sys.exit(f"{cmd} failed with {p.returncode}")
    return (time.perf_counter() - start) * 1000

def output(cmd, cwd):
    out = subprocess.run(cmd, cwd=cwd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL).stdout
    return out if os.path.isfile(cmd[-1]) else sorted(out.split(b"\n"))

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("tree"); ap.add_argument("-r", "--runs", type=int, default=15); ap.add_argument("extra", nargs="*")
    args = ap.parse_args()
    tools = {"kg": [ROOT + "/target/release/kg", "-n"]}
    tools |= {n: [os.path.abspath(b), "-n"] for n, b in (x.split("=", 1) for x in args.extra)}
    if shutil.which("rg"):
        tools["rg"] = [shutil.which("rg"), "-n"]
    if os.path.exists("/usr/bin/grep"):
        tools["grep"] = ["/usr/bin/grep", "-nE"]
    big = build_big(args.tree)
    for title, target, cwd in [("one big file", big, None), ("source tree", ".", args.tree)]:
        print(f"\n{title:12}" + "".join(f"{n:>16}" for n in tools) + "   same as rg")
        for name, pattern in CASES:
            cmds = {n: t + ((["-rI", "--exclude-dir=.?*"] if target == "." else ["-a"]) if n == "grep" else []) + pattern + [target]
                    for n, t in tools.items()}
            times = {n: [] for n in tools}
            for i in range(args.runs + 1):  # the first round only warms up
                for n in random.sample(list(tools), len(tools)):
                    if n == "grep" and i > 3:
                        continue
                    t = timed(cmds[n], cwd)
                    if i:
                        times[n].append(t)
            same = output(cmds["kg"], cwd) == output(cmds["rg"], cwd) if "rg" in tools else "-"
            print(f"{name:12}" + "".join(f"{min(v):8.1f}/{statistics.median(v):7.1f}" for v in times.values()) + f"   {same}", flush=True)

main()
