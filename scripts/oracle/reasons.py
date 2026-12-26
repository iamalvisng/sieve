"""Best-effort reason class for a call Sieve did not link (Rust and Java).

A text heuristic, not a parser: it reads the receiver before the call name and
looks for its declaration in the enclosing function.
reason(repo, lang, call, graph, lines) -> (class, in_macro)
"""
import re

_types = {}


def repo_types(g):
    if id(g) not in _types:
        _types[id(g)] = {re.split(r"\.|::", n["name"])[-1] for n in g.node.values()
                         if n.get("kind") in ("class", "struct", "enum", "interface", "trait", "record", "type")}
    return _types[id(g)]


def receiver(text):
    """The receiver expression that ends `text` (text ends just before the '.')."""
    i, depth = len(text) - 1, 0
    end = len(text)
    while i >= 0:
        ch = text[i]
        if ch in ")]}":
            depth += 1
        elif ch in "([{":
            if depth == 0:
                break
            depth -= 1
        elif ch == '"' and depth == 0:
            return text[i:end].strip() or '"'
        elif depth == 0 and not (ch.isalnum() or ch in "_.?:!<>"):
            if ch.isspace():
                j = i
                while j >= 0 and text[j].isspace():
                    j -= 1
                # a line break inside a method chain
                if text[i + 1:end].lstrip().startswith(".") or (j >= 0 and text[j] == "."):
                    i = j
                    continue
            break
        i -= 1
    return text[i + 1:end].strip()


def declared(lang, v, body, header):
    """Find how local name v is bound: (class, declared type or None)."""
    v = re.escape(v)
    if lang == "rust":
        m = re.search(r"\b%s\s*:(?!:)\s*([^,)=|{]+)" % v, header)
        if m:
            return "parameter with type", m[1]
        m = re.findall(r"\blet\s+(?:mut\s+)?%s\s*:\s*([^=;]+)" % v, body)
        if m:
            return "local with declared type", m[-1]
        m = re.findall(r"\blet\s+(?:mut\s+)?%s\s*=\s*([^\n]*)" % v, body)
        if m:
            x = m[-1]
            if re.match(r"&?(mut\s+)?([\w]+::)*[A-Z]\w*(::<[^>]*>)?(::\w+)?\s*[({]", x):
                return "local, no type, set from constructor", None
            return "local, no type, set from other expression", None
        if re.search(r"\|[^|\n]*\b%s\b[^|\n]*\|" % v, body):
            return "closure parameter", None
        if re.search(r"\bfor\s+[^\n]*\b%s\b[^\n]*\bin\b|\bif let\b[^\n=]*\b%s\b[^\n]*=|=>|\blet\s+[\w:]*[({\[][^=\n]*\b%s\b" % (v, v, v), body) \
                and re.search(r"(for|let)\b[^\n]*\b%s\b|\b%s\b[^\n]*=>" % (v, v), body):
            return "pattern binding (for / if let / match)", None
    else:
        if re.search(r"(?:\(\s*|,\s*|\b)%s\s*->|\([^()]*\b%s\b[^()]*\)\s*->" % (v, v), body):
            return "closure (lambda) parameter", None
        t = r"([A-Z][\w.]*(?:<[^;=()]*>)?(?:\[\])*|int|long|char|byte|boolean|double|float|short)\s*(?:\.\.\.)?\s+%s\b" % v
        m = re.search(t, header)
        if m:
            return "parameter with type", m[1]
        if re.search(r"\bvar\s+%s\b" % v, body):
            return "local, no type (var)", None
        m = re.findall(t, body)
        if m:
            return "local with declared type", m[-1]
    return None, None


def type_kind(g, t):
    t = re.sub(r"^\s*(&\s*)?('\w+\s+)?(mut\s+)?", "", t).strip()
    if re.match(r"(impl|dyn)\b", t) or re.fullmatch(r"[A-Z]\d?", t):
        return "generic bound or trait object"
    base = re.split(r"[<\[\s]", t)[0]
    base = re.split(r"::|\.", base)[-1]
    if base in repo_types(g) or base == "Self":
        return None
    return "external or wrapper type"


def overloads(g, c):
    same = sum(1 for n in g.node.values() if n.get("path") == c["dsts"][0][0]
               and n.get("kind") in ("function", "method") and re.split(r"\.|::", n["name"])[-1] == c["name"])
    return ", name defined 2+ times in target file" if same > 1 else ""


def reason(repo, lang, c, g, lines):
    if lang == "java" and c["shape"] in ("this", "super") and c["name"][:1].isupper():
        return "this(...) or super(...) constructor call", False
    ls = lines(repo, c["src"])
    name, ln = c["name"], c["line"]
    line = ls[ln - 1] if 0 < ln <= len(ls) else ""
    in_macro = c["shape"] == "macro_arg"
    m = re.search(r"(?<![\w])(new\s+)?(?:[\w.]+\.)?%s\s*(?:::)?\s*[(<{]" % re.escape(name), line) if lang == "java" else None
    if lang == "java" and c["shape"] == "new":
        cls = "constructor (new)"
        if len({d[1] for d in c["dsts"]}) and c["dsts"][0][0] != c["src"]:
            cls += ", class in another file"
        return cls, False
    m = re.search(r"(?<![\w])%s(?![\w])\s*(?:::\s*<[^()]*>)?\s*[(<]" % re.escape(name), line) \
        or re.search(r"(?<![\w])%s(?![\w])" % re.escape(name), line)
    if not m:
        return "name not on the line (alias or implicit call)", in_macro
    before = "\n".join(ls[max(0, ln - 9):ln - 1] + [line[:m.start()]]).rstrip()
    node = g.node.get(c["caller"])
    sp = re.fullmatch(r"L(\d+)-L(\d+)", (node or {}).get("span") or "")
    start = int(sp[1]) if sp else max(1, ln - 40)
    body = "\n".join(ls[start - 1:ln])
    header = body.split("{", 1)[0]
    cross = c["dsts"][0][0].split("/")[:2] != c["src"].split("/")[:2] and lang == "rust"

    if before.endswith("."):
        r = receiver(before[:-1].rstrip()).rstrip("?")
        r = re.sub(r"\s+", "", r)
        if not r:
            return "receiver not read", in_macro
        if r.endswith(")"):
            return "chain on a call result", in_macro
        if r.endswith("]"):
            return "index expression", in_macro
        if r.startswith('"') or r.endswith('"'):
            return "literal receiver", in_macro
        if r in ("self", "this", "super"):
            return "self/this/super receiver (inherited, overload or trait)", in_macro
        if re.fullmatch(r"(self|this)(\.\w+)+", r):
            return "receiver is self.field", in_macro
        if "::" in r:
            return "path value (const or static)", in_macro
        if "." in r:
            if lang == "java" and re.match(r"([a-z]\w*\.)*[A-Z]", r) and r.split(".")[0][:1].isupper():
                return "static field or nested type", in_macro
            return "field of a local or parameter", in_macro
        if lang == "java" and r[:1].isupper():
            where = "class in same file" if c["dsts"][0][0] == c["src"] else "class in another file"
            return "static call via class name, " + where + overloads(g, c), in_macro
        kind, t = declared(lang, r, body, header)
        if kind:
            if t:
                k = type_kind(g, t)
                if k:
                    return kind + ": " + k, in_macro
            if in_macro and kind == "parameter with type":
                return "inside macro argument, receiver is a typed parameter", in_macro
            return kind, in_macro
        if lang == "java":
            text = "\n".join(ls)
            fm = re.search(r"^\s*(?:(?:private|protected|public|static|final|volatile|transient)\s+|@\w+\s+)*([A-Z][\w.]*(?:<[^;=()]*>)?(?:\[\])*)\s+%s\s*[;=]" % re.escape(r), text, re.M)
            if fm:
                k = type_kind(g, fm[1])
                return "receiver is a field (no this.)" + (": " + k if k else ""), in_macro
            return "receiver declared elsewhere (inherited field)", in_macro
        return "receiver binding not found", in_macro

    over = overloads(g, c)
    if lang == "rust" and before.endswith("::"):
        q = re.search(r"([\w]+)(?:::<[^<>]*>)?::$", before)
        q = q[1] if q else "<T>"
        if q == "Self":
            return "Self::f path" + over, in_macro
        if re.fullmatch(r"[A-Z]\d?", q):
            return "generic bound (T::f)", in_macro
        if q[:1].isupper() or q == "<T>":
            return "Type::f path, " + ("other crate" if cross else "same crate") + over, in_macro
        return "module path, " + ("other crate" if cross else "same crate") + over, in_macro
    where = "same file" if c["dsts"][0][0] == c["src"] else ("other crate" if cross else "other file")
    return "bare call, target in " + where + over, in_macro
