#!/usr/bin/env python3
"""Count which real calls Sieve links exactly, guesses, gets wrong or misses.

Usage: python3 -I coverage.py <repo> <wiring.json> <oracle-rows.jsonl> <language>
         [-o out.json] [--missing out.jsonl] [--table]
language: rust, java, go, python, typescript.

COUNTING RULE
  Callee: a function, method or constructor declared inside the repo. The
    oracle decides it. Rows outside the repo (Java oor) or with no declaration
    (Java impl) are dropped.
  Caller: the smallest Sieve node whose span holds the call line (a file node
    or no node means module level).
  Call site (the headline unit): one distinct (file, line, callee). The oracles
    give no column, so two calls to one callee on one line count once.
  Pair: one distinct (caller, callee).
  A pair can differ from a site: Sieve stores one edge per (caller, callee) with
    no position. So every site of a pair gets the pair's verdict, a caller with
    20 calls to one function weighs 20 in sites and 1 in pairs.
  Buckets, a strict partition, first match wins:
    exact_right     an extracted call edge from the caller to the callee
    wrong_exact     an extracted edge from the caller to a node of the same name
                    that no oracle row of this caller and name allows
    guessed_right   an inferred edge from the caller to the callee
    guessed_wrong   an inferred edge from the caller to a wrong node of that name
    missing         nothing
  Apart, never in the totals:
    ambiguous       no single right target: the oracle marks the row ambiguous,
                    the Java target is overridden below the receiver type, or
                    the Rust or TypeScript target is a trait or interface
                    declaration (run-time dispatch). Counted, not scored.
    value_refs      a function passed as a value, not called (fn_arg, ref_*).
  Test code is inside the totals and also shown apart (test / non_test).
  "Test" is a test path, or for Rust a line after the first #[cfg(test)] mod.
  exact_edges_with_no_row: extracted edges that match no oracle row. This is a
    hint for review, not a wrong-link count; the language compare script judges
    wrong links.
"""
import argparse, collections, json, os, re, sys

BUCKETS = ["exact_right", "wrong_exact", "guessed_right", "guessed_wrong", "missing"]
EXT = {"rust": (".rs",), "java": (".java",), "go": (".go",), "python": (".py",),
       "typescript": (".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts")}
TESTPATH = re.compile(r"(^|/)(tests?|__tests__|testdata|benches)/|_test\.go$|(^|/)test_[^/]*\.py$|"
                      r"(^|/)conftest\.py$|Test\.java$|\.(test|spec)\.[mc]?[jt]sx?$")
_files = {}


def lines(repo, p):
    if p not in _files:
        try:
            with open(os.path.join(repo, p), encoding="utf-8", errors="replace") as f:
                _files[p] = f.read().split("\n")
        except OSError:
            _files[p] = []
    return _files[p]


def span(n):
    m = re.fullmatch(r"L(\d+)-L(\d+)", n.get("span") or "")
    return (int(m[1]), int(m[2])) if m else None


def last(name):
    return re.split(r"\.|::", name)[-1]


def load_rows(path, lang):
    """Rows -> list of calls {src,line,shape,name,dsts:[(dst,lo,hi,name)],amb,ref}."""
    raw = [json.loads(l) for l in open(path, encoding="utf-8") if l.strip()]
    out, seen = [], {}
    for r in raw:
        sh = r["shape"]
        if sh in ("doc", "def") or r.get("oor") or r.get("impl"):
            continue
        if lang == "python":
            lo = hi = r["dst_line"]
        elif lang == "typescript":
            lo, hi = r.get("dst_start", r.get("dst_line")), r.get("dst_end", r.get("dst_line"))
        else:
            lo, hi = r["dst_start"], r["dst_end"]
        amb = bool(r.get("ambiguous") or r.get("ovr") or (lang == "rust" and r.get("owner") == "trait"))
        ref = bool(sh == "fn_arg" or sh.startswith("ref_") or r.get("arg"))
        dst = (r["dst"], lo, hi, r["name"])
        if lang == "python" and r["name"] == "__init__":
            # A class call gives a class row and an __init__ row: one call, either target.
            twin = seen.get(("ctor", r["src"], r["line"], sh))
            if twin is not None:
                twin["dsts"].append(dst)
                continue
        key = (r["src"], r["line"], r["dst"], lo, r["name"])
        if key in seen:
            continue
        c = {"src": r["src"], "line": r["line"], "shape": sh, "name": r["name"], "dsts": [dst], "amb": amb,
             "ref": ref, "owner": r.get("owner"), "abs": bool(r.get("abs") or r.get("iface"))}
        seen[key] = c
        if lang == "python" and sh.endswith("ctor"):
            seen[("ctor", r["src"], r["line"], sh)] = c
        out.append(c)
    return out


class Graph:
    def __init__(self, path, lang):
        g = json.load(open(path, encoding="utf-8"))
        self.lang = lang
        self.node = {n["id"]: n for n in g["nodes"]}
        self.by_path = collections.defaultdict(list)
        for n in g["nodes"]:
            s = span(n)
            if s and n.get("kind") not in ("file", "module"):
                self.by_path[n["path"]].append((s[1] - s[0], s, n["id"]))
        for v in self.by_path.values():
            v.sort()
        self.out = collections.defaultdict(lambda: {"extracted": set(), "inferred": set()})
        self.exact = []
        for e in g["edges"]:
            if e["relation"] != "calls":
                continue
            s, t = self.node.get(e["source"]), self.node.get(e["target"])
            if not s or not t or not s["path"].endswith(EXT[lang]):
                continue
            conf = "extracted" if e["confidence"] == "extracted" else "inferred"
            caller = e["source"] if span(s) and s.get("kind") not in ("file", "module") else "file:" + s["path"]
            self.out[caller][conf].add(e["target"])
            if conf == "extracted":
                self.exact.append((caller, e["target"]))

    def caller(self, p, line):
        for _, s, i in self.by_path.get(p, ()):
            if s[0] <= line <= s[1]:
                return i
        return "file:" + p

    def tline(self, t):
        """Start line used for matching; a Java constructor node maps to its class."""
        if self.lang == "java":
            m = re.fullmatch(r"(.*#)(?:[\w$.]*\.)?(\w+)\.(\w+)(~\d+)?", t["id"])
            if m and m[2] == m[3]:
                c = self.node.get(m[1] + m[2])
                if c and span(c):
                    return span(c)[0]
        s = span(t)
        return s[0] if s else None

    def matches(self, tid, dsts):
        t = self.node[tid]
        ln = self.tline(t)
        if ln is None:
            return False
        tn = last(t["name"])
        for path, lo, hi, name in dsts:
            if t["path"] != path:
                continue
            if self.lang == "typescript":
                if tn == name and lo - 2 <= ln <= hi:
                    return True
            elif lo <= ln <= hi and (tn == name or (name == "__init__" and self.lang == "python")):
                return True
        return False


def score(rows, g):
    allowed = collections.defaultdict(list)  # (caller, name) -> every oracle target
    for c in rows:
        c["caller"] = g.caller(c["src"], c["line"])
        allowed[(c["caller"], c["name"])] += c["dsts"]
    for c in rows:
        e = g.out.get(c["caller"], {"extracted": set(), "inferred": set()})
        def pick(conf, good):
            for t in e[conf]:
                if good:
                    if g.matches(t, c["dsts"]):
                        return True
                elif last(g.node[t]["name"]) == c["name"] and not g.matches(t, allowed[(c["caller"], c["name"])]):
                    return True
            return False
        c["bucket"] = ("exact_right" if pick("extracted", True) else
                       "wrong_exact" if pick("extracted", False) else
                       "guessed_right" if pick("inferred", True) else
                       "guessed_wrong" if pick("inferred", False) else "missing")


def is_test(repo, lang, c, cfg={}):
    if TESTPATH.search(c["src"]):
        return True
    if lang == "rust":
        if c["src"] not in cfg:
            ls = lines(repo, c["src"])
            cfg[c["src"]] = next((i + 1 for i, l in enumerate(ls) if l.strip().startswith("#[cfg(test)]")
                                  and re.search(r"\bmod\b", " ".join(ls[i:i + 3]))), 10 ** 9)
        return c["line"] > cfg[c["src"]]
    return False


def tally(rows):
    d = {b: 0 for b in BUCKETS}
    for c in rows:
        d[c["bucket"]] += 1
    d["rows"] = len(rows)
    d["exact_pct"] = round(100 * d["exact_right"] / len(rows), 1) if rows else None
    assert sum(d[b] for b in BUCKETS) == len(rows)
    return d


def pairs_of(rows):
    p = {}
    for c in rows:
        p.setdefault((c["caller"], c["dsts"][0][0], c["dsts"][0][1], c["name"]), c)
    return list(p.values())


def report(rows):
    shapes = sorted({c["shape"] for c in rows})
    by = {s: [c for c in rows if c["shape"] == s] for s in shapes}
    return {"sites": tally(rows), "pairs": tally(pairs_of(rows)),
            "by_shape_sites": {s: tally(v) for s, v in by.items()},
            "by_shape_pairs": {s: tally(pairs_of(v)) for s, v in by.items()}}


def call_text(repo, c):
    ls = lines(repo, c["src"])
    return ls[c["line"] - 1].strip() if 0 < c["line"] <= len(ls) else ""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("repo"); ap.add_argument("wiring"); ap.add_argument("rows")
    ap.add_argument("language", choices=sorted(EXT))
    ap.add_argument("-o"); ap.add_argument("--missing"); ap.add_argument("--table", action="store_true")
    a = ap.parse_args()
    g = Graph(a.wiring, a.language)
    rows = load_rows(a.rows, a.language)
    score(rows, g)
    calls = [c for c in rows if not c["ref"]]
    main_rows = [c for c in calls if not c["amb"]]
    for c in main_rows:
        c["test"] = is_test(a.repo, a.language, c)
    hit = set()
    want = collections.defaultdict(list)
    for c in rows:
        want[c["caller"]] += c["dsts"]
    noroW = sum(1 for s, t in g.exact if not g.matches(t, want.get(s, [])))
    res = {"repo": os.path.basename(os.path.abspath(a.repo)), "language": a.language,
           "all": report(main_rows),
           "test": report([c for c in main_rows if c["test"]])["sites"],
           "non_test": report([c for c in main_rows if not c["test"]])["sites"],
           "ambiguous": tally([c for c in calls if c["amb"]]),
           "value_refs": tally([c for c in rows if c["ref"] and not c["amb"]]),
           "exact_edges": len(g.exact), "exact_edges_with_no_row": noroW}
    if a.o:
        with open(a.o, "w") as f:
            json.dump(res, f, indent=1)
    if a.missing:
        from reasons import reason
        with open(a.missing, "w") as f:
            for c in main_rows:
                if c["bucket"] in ("missing", "guessed_right", "guessed_wrong"):
                    cls, macro = reason(a.repo, a.language, c, g, lines)
                    f.write(json.dumps({"file": c["src"], "line": c["line"], "text": call_text(a.repo, c),
                                        "shape": c["shape"], "target": "%s:%d %s" % (c["dsts"][0][0], c["dsts"][0][1], c["name"]),
                                        "status": c["bucket"], "class": cls, "in_macro": macro,
                                        "test": c["test"]}) + "\n")
    if a.table or not a.o:
        print("%-20s %7s %7s %6s %7s %7s %8s %6s" % (res["repo"] + " (sites)", "rows", "exact", "wrong", "g.right", "g.wrong", "missing", "exact%"))
        def row(n, t):
            print("%-20s %7d %7d %6d %7d %7d %8d %6s" % (n, t["rows"], *[t[b] for b in BUCKETS], t["exact_pct"]))
        for s, t in res["all"]["by_shape_sites"].items():
            row("  " + s, t)
        for n, t in (("TOTAL", res["all"]["sites"]), ("TOTAL pairs", res["all"]["pairs"]), ("test", res["test"]),
                     ("non_test", res["non_test"]), ("ambiguous", res["ambiguous"]), ("value_refs", res["value_refs"])):
            row(n, t)
        print("exact edges %d, with no oracle row %d" % (res["exact_edges"], noroW))


if __name__ == "__main__":
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    main()
