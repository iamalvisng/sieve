"""Compare the rows of ts-jsx.mjs with the exact call links of Sieve in TS and JS files.

Usage: python3 jsx-compare.py rows.jsonl wiring.json [old wiring.json]
A link is right when a row on a line of its source symbol has the same target
file and start line. A call of a parameter confirms no link. A link with no
such row is wrong. With the old wiring, a
link is new when the old one has no exact link from the same file to the same
place, so a new id for an old link is not new. A link of the old wiring with no
exact link between the two places now is lost. A link is not checked when the
compiler has a row for its name on a line of its source and cannot open the
module (a package that needs a build first).
"""
import collections
import json
import re
import sys

EXT = re.compile(r"\.(ts|tsx|js|jsx|mjs|cjs|mts|cts)$")


def load(path):
    graph = json.load(open(path))
    nodes = {n["id"]: n for n in graph["nodes"]}
    links = {}
    for e in graph["edges"]:
        s, t = nodes.get(e["source"]), nodes.get(e["target"])
        if e["relation"] == "calls" and s and t and EXT.search(s["path"]):
            links[e["source"], e["target"]] = e["confidence"]
    return nodes, links


def span(node):
    m = re.match(r"L(\d+)-L(\d+)", node.get("span") or "")
    return (int(m[1]), int(m[2])) if m else (1, 10**9)


rows = [json.loads(line) for line in open(sys.argv[1]) if line.strip()]
nodes, links = load(sys.argv[2])


def places(nodes, links):
    """The (source file, target file, target line) of each exact link."""
    exact = [k for k, c in links.items() if c == "extracted"]
    return {(nodes[s]["path"], nodes[t]["path"], span(nodes[t])[0]) for s, t in exact}


old = places(*load(sys.argv[3])) if len(sys.argv) > 3 else None
by_target = collections.defaultdict(list)
for r in rows:
    if r["dst"] and r["kind"] != "param":
        for line in r["starts"]:
            by_target[r["src"], r["dst"], line].append(r)
closed = collections.defaultdict(list)
for r in rows:
    if not r["dst"] and r["kind"] == "unresolved" and "." not in r.get("tag", "."):
        closed[r["src"], r["tag"]].append(r["line"])
covered = set()
count = collections.Counter()
for (source, target), confidence in links.items():
    s, t = nodes[source], nodes[target]
    a, b = span(s)
    hits = [r for r in by_target[s["path"], t["path"], span(t)[0]] if a <= r["line"] <= b]
    exact = confidence == "extracted"
    if exact:
        covered.update(id(r) for r in hits)
    place = (s["path"], t["path"], span(t)[0])
    fresh = exact and old is not None and place not in old
    count["exact" if exact else "guess", bool(hits)] += 1
    if fresh:
        count["new exact", bool(hits)] += 1
    if exact and not hits:
        blind = any(a <= line <= b for line in closed[s["path"], t["name"]])
        count["exact, not checked"] += blind
        print("NOT CHECKED" if blind else "NO ROW", "new" if fresh else "old", source, "->", target)
if old is not None:
    lost = sorted(old - places(nodes, links))
    count["exact links lost", ""] = len(lost)
    for place in lost[:20]:
        print("LOST", *place)
for key, n in sorted(count.items(), key=str):
    print(n, *key) if isinstance(key, tuple) else print(n, key)
for form in ("jsx", "call"):
    here = [r for r in rows if r["form"] == form and r["dst"]]
    kinds = collections.Counter(re.sub(r":.*", "", r["kind"]) for r in here)
    done = collections.Counter(re.sub(r":.*", "", r["kind"]) for r in here if id(r) in covered)
    total = sum(done.values())
    print(f"{form}: {total} of {len(here)} sites with a target in the repo ({100 * total / max(1, len(here)):.1f}%)")
    print("  ", ", ".join(f"{k} {done[k]}/{n}" for k, n in kinds.most_common(12)))
