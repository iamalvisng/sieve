#!/usr/bin/env python3
"""Ask rustc about the exact Rust links that have no oracle row.

Usage: python3 -I rs-confirm.py <repo> <rows.jsonl> <empty work dir> [cargo check options]

rs-compare.py counts a link as wrong when rust-analyzer has no row for it. That
is no proof: rust-analyzer can miss a call. This script copies the repo, puts
`#[deprecated]` on the target of each such link, and runs `cargo check`. The
compiler then warns at each use of the target, so it says if the caller really
calls it. Read `<repo>/sieve/.graph/wiring.json` from a fresh `sieve build`.
Prints: confirmed, refuted, not compiled (the caller or the target is behind a
`cfg` that is off here), and calls outside a function, which need a look.
Exit 1 on a refuted link.
"""
import collections, json, os, re, shutil, subprocess, sys


def source(repo, path):
    return open(os.path.join(repo, path), encoding="utf-8").read().split("\n")


def run(repo, work, options, marked):
    """Marks each target and gives the file, the line and the name of each warning."""
    texts = {}
    for path, line, _ in marked:
        text = texts.setdefault(path, source(repo, path))
        old = text[line - 1]
        cut = len(old) - len(old.lstrip())
        text[line - 1] = f"{old[:cut]}#[deprecated] {old[cut:]}"
    for path, text in texts.items():
        open(os.path.join(work, path), "w", encoding="utf-8").write("\n".join(text))
    env = dict(os.environ, RUSTFLAGS="--cap-lints=warn --force-warn=deprecated")
    out = subprocess.run(["cargo", "check", "--message-format=json", "--keep-going", *options], cwd=work, capture_output=True, text=True, env=env)
    for path in texts:
        open(os.path.join(work, path), "w", encoding="utf-8").write("\n".join(source(repo, path)))
    if out.returncode:
        sys.exit("not measured, cargo check gave an error: " + out.stderr[-600:])
    found = set()
    for line in out.stdout.splitlines():
        m = json.loads(line)
        if m.get("reason") != "compiler-message" or (m["message"].get("code") or {}).get("code") != "deprecated":
            continue
        name = re.search(r"`([^`]*)`", m["message"]["message"])[1].split("::")[-1]
        for s in m["message"]["spans"]:
            while s:
                found.add((s["file_name"], s["line_start"], name))
                s = (s.get("expansion") or {}).get("span")
    return found


def main():
    repo, rows_path, work = sys.argv[1:4]
    options = sys.argv[4:] or ["--workspace", "--bins", "--tests"]
    graph = json.load(open(os.path.join(repo, "sieve/.graph/wiring.json")))
    node = {n["id"]: n for n in graph["nodes"]}
    rows, live = collections.defaultdict(list), collections.defaultdict(list)
    for line in open(rows_path):
        r = json.loads(line)
        if r["shape"] == "def":  # a function that is not behind an inactive `cfg`
            live[r["src"]].append(r["line"])
        elif r["shape"] != "doc":
            rows[r["src"]].append(r)

    def span(n):
        return tuple(map(int, re.fullmatch(r"L(\d+)-L(\d+)", n["span"]).groups()))

    def is_live(n):
        a, b = span(n)
        return any(a <= line <= b for line in live[n["path"]])

    ask = []
    for e in graph["edges"]:
        s, t = node.get(e["source"]), node.get(e["target"])
        if e["relation"] != "calls" or e["confidence"] != "extracted" or not s or not t or not s["path"].endswith(".rs"):
            continue
        (a, b), start = span(s), span(t)[0]
        if not any(a <= r["line"] <= b and r["dst"] == t["path"] and r["dst_start"] <= start <= r["dst_end"] for r in rows[s["path"]]):
            ask.append((s, t))
    shutil.copytree(repo, work, dirs_exist_ok=True, ignore=shutil.ignore_patterns("target", ".git", "sieve"))
    # The warning gives only the name of the target. So no two targets of one
    # name get the mark in the same run.
    names = collections.defaultdict(list)
    for key in sorted({(t["path"], span(t)[0], t["name"].split(".")[-1]) for _, t in ask}):
        names[key[2]].append(key)
    uses = collections.defaultdict(set)
    for turn in range(max(map(len, names.values()), default=0)):
        marked = {n: keys[turn] for n, keys in names.items() if turn < len(keys)}
        for warned_path, line, name in run(repo, work, options, marked.values()):
            path, start, _ = marked.get(name, (None, 0, None))
            # A `#[test]` function gives a warning on its own first lines.
            head = start
            while path and not re.search(rf"\bfn\s+(r#)?{re.escape(name)}\b", source(repo, path)[head - 1]):
                head += 1
            if path and not (warned_path == path and start <= line <= head):
                uses[path, start].add((warned_path, line))
    tally, bad = collections.Counter(), []
    for s, t in ask:
        a, b = span(s)
        if any(p == s["path"] and a <= n <= b for p, n in uses[t["path"], span(t)[0]]):
            tally["confirmed"] += 1
        elif s["kind"] != "file" and not (is_live(s) and is_live(t)):
            tally["not compiled"] += 1
            bad.append(("not compiled", s["id"], t["id"]))
        elif s["kind"] == "file":
            # The call stands in an item macro. Read the source for a `cfg`.
            tally["read by hand"] += 1
            bad.append(("read by hand", s["id"], t["id"]))
        else:
            tally["refuted"] += 1
            bad.append(("refuted", s["id"], t["id"]))
    print(f"links with no oracle row: {len(ask)}; " + ", ".join(f"{k} {tally[k]}" for k in ("confirmed", "refuted", "not compiled", "read by hand")))
    for b in sorted(bad, reverse=True)[:20]:
        print("  [%s] %s -> %s" % b)
    sys.exit(1 if tally["refuted"] else 0)


if __name__ == "__main__":
    main()
