#!/usr/bin/env python3
"""Compare Sieve's Rust call links with what random programs really run.

Usage: python3 -I rs-fuzz.py <rust_sites binary> <empty work dir> [seed] [modules]

Each method of a random program gives its own line number. The script compiles
the program, drops each call that rustc refuses, and runs the rest. So the run
says which function each call reached. Then it reads the links of Sieve
(`cargo build --release -p sieve-parse --example rust_sites`).
It reads them five times: with the other crates inside the repo, without
them, with them in a registry folder, as Cargo keeps a dependency, with no
Cargo.toml, and with no Cargo.toml and some `impl` blocks out of sight, as if
they stand in another file.
Prints: the calls that ran, the exact links (right, wrong), the guesses, and
the first wrong cases. Exit 1 on a wrong exact link.

The program covers the method lookup of the compiler: receiver forms, `&`,
`&mut`, `Box`, `Rc` and `Vec` steps, trait and external trait methods, blanket
impls, bounds, `cfg`, private methods, globs, shadowed names and macros.
"""
import collections, json, os, random, re, shutil, subprocess, sys

FORMS = ["self", "&self", "&mut self"]
EXT = """
pub trait ExtAll { fn f(self) -> u32 where Self: Sized { 900001 } }
impl<T> ExtAll for T {}
pub trait ExtRef { fn g(&self) -> u32 { 900002 } }
impl<T: ?Sized> ExtRef for T {}
pub trait ExtBox { fn f(&self) -> u32 { 900003 } }
impl<T> ExtBox for Box<T> {}
pub trait ExtNone { fn f(&self) -> u32; }
pub trait ExtMine { fn z(&self) -> u32; fn g(self) -> u32 where Self: Sized { 900004 } }
impl<T> ExtMine for std::rc::Rc<T> { fn z(&self) -> u32 { 900005 } }
#[derive(Clone, Copy)] pub struct Node;
#[macro_export] macro_rules! run { ($e:expr) => {{ #[allow(unused_imports)] use $crate::ExtAll as _; $e }} }
"""

NAMES = [f"X{i}" for i in range(9)]


def outside(rng):
    """Two crates that give the names X0 to X8 in the ways that a real crate
    uses. Most of them are traits with a blanket impl."""
    text = {"ext": [EXT], "deep": []}
    number = [910000]

    def trait(name):
        body = ""
        for n in rng.sample(["f", "g"], rng.choice([1, 1, 2])):
            number[0] += 1
            form = rng.choice(FORMS)
            sized = " where Self: Sized" if form == "self" else ""
            body += f" fn {n}({form}) -> u32{sized} {{ {number[0]} }}"
        size = "" if " self)" in body or "(self)" in body else ": ?Sized"
        return f"pub trait {name} {{{body} }} impl<T{size}> {name} for T {{}}"

    def other(name):
        return rng.choice([f"pub struct {name};", f"pub enum {name} {{ A }}", f"pub type {name} = u8;",
                           f"#[allow(non_snake_case)] pub fn {name}() {{}}", f"#[macro_export] macro_rules! {name} {{ () => {{}} }}"])

    for i, name in enumerate(NAMES):
        out = text["ext"]
        item = trait(name) if rng.random() < 0.65 else other(name)
        macro = "macro_rules" in item
        way = rng.randrange(1 if macro else 12)
        if way <= 1:
            out.append(item)
        elif way == 2:
            out.append(f"mod a{i} {{ {item} }} pub use a{i}::{name};")
        elif way == 3:
            out.append(f"mod a{i} {{ {item} }} pub use a{i}::*;")
        elif way == 4:
            out.append(f"mod a{i} {{ {item.replace(name, 'Inner')} }} pub use crate::a{i}::Inner as {name};")
        elif way == 5:
            out.append(f"macro_rules! make{i} {{ () => {{ {item} }} }} make{i}!();")
        elif way == 6:
            made = item.replace(name, "$n")
            out.append(f"macro_rules! make{i} {{ ($n:ident) => {{ {made} }} }} make{i}!({name});")
        elif way == 7:
            out.append(f"macro_rules! keep{i} {{ (#![$m:meta] $($i:item)*) => {{ $(#[cfg($m)] $i)* }} }} keep{i}! {{ #![all()] {item} }}")
        elif way == 8:
            two = [f"#[cfg(all())] mod a{i} {{ {item} }}", f"#[cfg(any())] mod a{i} {{ {rng.choice([trait, other])(name)} }}"]
            if "macro_rules" in two[1]:
                two.pop()
            rng.shuffle(two)
            out.append(" ".join(two) + f" pub use a{i}::{rng.choice(['*', name])};")
        elif way == 9:
            text["deep"].append(item)
            out.append(f"pub use deep::{name};")
        elif way == 10:
            text["deep"].append(f"pub mod b{i} {{ {item} }}")
            out.append(f"pub use deep::b{i}::*;")
        else:
            out.append(f"pub mod a{i} {{ pub use super::*; {item} }} pub use self::a{i}::{name};")
    text["ext"].append("pub mod prelude { pub use crate::{%s}; }" % ", ".join(rng.sample([f"{n} as _" for n in NAMES if f"pub trait {n} " in " ".join(text["ext"] + text["deep"])] or ["X0"], 1)))
    return {k: "\n".join(v) + "\n" for k, v in text.items()}


class Gen:
    def __init__(self, rng):
        self.r, self.out, self.calls, self.spans = rng, [], [], []

    def w(self, s):
        self.out.append(s)
        return len(self.out)

    def pick(self, *a):
        return self.r.choice(a)

    def p(self, x):
        return self.r.random() < x

    def cfg(self):
        return self.pick("#[cfg(any())] ", "#[cfg(all())] ") if self.p(0.08) else ""

    def method(self, name, vis, ind="        "):
        form = self.pick(*FORMS)
        extra = ", _t: X" if self.p(0.1) else ""
        gen = "<X: Copy>" if extra else ""
        self.w(f"{ind}{self.cfg()}{vis}fn {name}{gen}({form}{extra}) -> u32 {{ line!() }}")

    def trait_impl(self, head, tr):
        self.w(f"    {self.cfg()}{head} {{")
        for n, form in self.traits[tr]:
            if self.p(0.8) or tr == "T1":
                self.w(f"        fn {n}({form}) -> u32 {{ line!() }}")
        self.w("    }")

    def module(self, m):
        start = self.w(f"mod m{m} {{")
        self.w("    #![allow(unused)]")
        copy = "#[derive(Clone, Copy)] " if self.p(0.6) else self.pick("", "#[derive(Clone)] ")
        self.copy = bool(copy)
        # The traits: T1 has no bodies, T2 has.
        self.traits = {t: [(n, self.pick(*FORMS)) for n in self.r.sample(["f", "g"], self.pick(1, 2))]
                       for t in ("T1", "T2")}
        self.w("    pub mod tr {")
        self.w("        pub trait T1 { " + " ".join(f"fn {n}({f}) -> u32;" for n, f in self.traits["T1"]) + " }")
        self.w("        pub trait T2 {")
        for n, f in self.traits["T2"]:
            where = " where Self: Sized" if f == "self" else ""
            self.w(f"            fn {n}({f}) -> u32{where} {{ line!() }}")
        self.w("        }")
        self.w("    }")
        self.w("    pub mod ty {")
        self.w(f"        {copy}pub struct A;")
        self.w(f"        {copy}pub struct B<T>(pub T);")
        self.w("        pub struct D(pub A);")
        self.w("        pub struct P { pub a: A, pub b: Box<A>, pub f: u8 }")
        self.w("        impl A { pub fn new() -> A { A } pub fn me(&self) -> &A { self } pub fn mb(&self) -> Box<A> { Box::new(A) } }")
        for _ in range(self.pick(1, 1, 2)):
            self.w(f"        {self.cfg()}impl A {{")
            for n in self.r.sample(["f", "g"], self.pick(1, 2)):
                self.method(n, self.pick("pub ", "pub ", "pub ", "", "pub(super) "), "            ")
            self.w("        }")
        heads = ["impl<T> B<T>", "impl<T: Copy> B<T>", "impl B<u8>", "impl B<u16>", "impl B<String>", "impl<T> B<Vec<T>>",
                 "impl<T> B<T> where T: Copy"]
        for h in self.r.sample(heads, self.pick(1, 2, 2)):
            self.w(f"        {self.cfg()}{h} {{")
            for n in self.r.sample(["f", "g"], self.pick(1, 2)):
                self.method(n, "pub ", "            ")
            self.w("        }")
        self.w("    }")
        if self.p(0.3):
            self.w("    impl std::ops::Deref for ty::D { type Target = ty::A; fn deref(&self) -> &ty::A { &self.0 } }")
            if self.p(0.4):
                self.w(f"    impl ty::D {{ pub fn f({self.pick(*FORMS)}) -> u32 {{ line!() }} }}")
        heads = [("T1", "impl tr::T1 for ty::A"), ("T1", "impl tr::T1 for &ty::A"), ("T1", "impl tr::T1 for &mut ty::A"),
                 ("T1", "impl tr::T1 for Box<ty::A>"), ("T1", "impl<T> tr::T1 for ty::B<T>"), ("T1", "impl tr::T1 for ty::B<u8>"),
                 ("T2", "impl tr::T2 for ty::A"), ("T2", "impl<T: Copy> tr::T2 for ty::B<T>"), ("T2", "impl<T> tr::T2 for T"),
                 ("T2", "impl<T> tr::T2 for Vec<T>"), ("T2", "impl tr::T2 for Box<ty::A>"), ("T2", "impl tr::T2 for ty::D")]
        for t, h in self.r.sample(heads, self.pick(0, 1, 2, 3)):
            self.trait_impl(h, t)
        if self.p(0.25):
            self.w("    impl ext::ExtNone for ty::A { fn f(&self) -> u32 { line!() } }")
        if self.p(0.25):
            self.w("    impl ext::ExtMine for ty::A { fn z(&self) -> u32 { line!() } }")
        self.w("    macro_rules! keep { ($e:expr) => { $e } }")
        self.w("    macro_rules! brings { ($e:expr) => {{ use super::tr::T1 as _; use super::tr::T2 as _; $e }} }")
        self.w("    macro_rules! toks { ($($t:tt)*) => { $($t)* } }")
        for k in range(3):
            self.site_module(m, k)
        self.w("}")
        self.spans.append((start, len(self.out)))

    def site_module(self, m, k):
        self.w(f"    pub mod s{k} {{")
        self.w("        " + self.pick("use super::ty::*;", "use super::ty::{A, B, D, P};", "use super::super::m%d::ty::*;" % m))
        for u in ["use super::tr::T1;", "use super::tr::T2;", "use super::tr::*;", "use super::tr::T1 as _;",
                  "use ext::ExtAll;", "use ext::ExtRef;", "use ext::ExtBox as _;", "use ext::ExtNone;", "use ext::Node;",
                  "use ext::ExtMine;", "use std::io::Write;", "use std::fmt::*;"]:
            if self.p(0.13):
                self.w("        " + self.cfg() + u)
        for n in NAMES:
            if self.p(0.12):
                self.w(f"        {self.cfg()}use ext::{n};")
        if self.p(0.04):
            self.w("        " + self.pick("use ext::*;", "use ext::prelude::*;"))
        if self.p(0.15):
            self.w("        fn node(n: Node) -> Node { n }")
        for c in range(6):
            self.call(m, k, c)
        self.w("    }")

    def recv(self):
        """Gives the statements before the call and the receiver expression."""
        r = self.r
        base, tys = r.choice([
            ("A", "A"), ("A", "A"), ("A", "A"), ("B(1u8)", "B<u8>"), ("B(1u16)", "B<u16>"), ("B(String::new())", "B<String>"),
            ("B(vec![1u8])", "B<Vec<u8>>"), ("D(A)", "D"), ("B(1)", None), ("B(A)", "B<A>")])
        wraps = r.choice([[], [], [], ["&"], ["&mut "], ["Box"], ["Rc"], ["&", "Box"], ["&", "&"], ["Box", "Box"], ["&mut ", "Box"], ["Rc", "&"]])
        e, t = base, tys
        for x in reversed(wraps):
            if x in ("Box", "Rc"):
                p = {"Box": "Box", "Rc": "std::rc::Rc"}[x]
                e, t = f"{p}::new({e})", t and f"{p}<{t}>"
            else:
                e, t = f"{x}{e}", t and f"{x}{t}"
        ann = f": {t}" if t and self.p(0.4) else ""
        pre = [f"let mut x{ann} = {e};"]
        x = "x"
        k = r.randrange(16)
        if k == 0:
            pre = [f"let mut v = vec![{e}];"]; x = self.pick("v[0]", "v.pop().unwrap()", "v.iter().next().unwrap()", "v.first().unwrap()")
        elif k == 1:
            pre = [f"let mut o = Some({e});"]; x = self.pick("o.unwrap()", "o.as_ref().unwrap()", "o.as_mut().unwrap()", "o.take().unwrap()")
        elif k == 2:
            pre.append(self.pick("let y = &x;", "let y = &mut x;", "let y = x;", "let (y, _z) = (x, 1);", "let ref y = x;", "let y = { let q = x; q };")); x = "y"
        elif k == 3:
            pre = ["let p = P { a: A, b: Box::new(A), f: 1 };"]
            pre += r.choice([["let mut x = p;"], ["let x = &p;"]]); x = self.pick("x.a", "x.b")
        elif k == 4:
            pre = ["let p = P { a: A, b: Box::new(A), f: 1 };", self.pick("let P { a: x, .. } = &p;", "let P { b: x, .. } = p;", "let P { ref b, .. } = p; let x = b;", "let P { f: x, a, .. } = p; let x = a;")]
        elif k == 5:
            x = self.pick("x.me()", "x.mb()", "A::new()", "A::new().me().mb()")
        elif k == 6:
            pre.append("{ let x = 1u8; let _ = x; }")
        elif k == 7:
            pre.append("let g = move || x;"); x = "g()"
        elif k == 8:
            pre.append("let mut x = if true { x } else { panic!() };")
        elif k == 9:
            pre.append("fn id<T>(t: T) -> T { t }"); x = "id(x)"
        elif k == 10:
            x = self.pick("(&x)", "(*x)", "(&mut x)", "(*&x)", "(&*x)")
        elif k == 11:
            pre.append(self.pick("let x = x.clone();", "let x = (&x).clone();"))
        elif k == 12:
            pre.append("struct A; impl A { fn f(&self) -> u32 { line!() } fn g(self) -> u32 { line!() } } let x = A;")
        elif k == 13:
            pre.append(self.pick("use super::tr::T1 as _;", "use ext::ExtAll as _;", "use super::tr::*;"))
        return pre, x

    def call(self, m, k, c):
        name = self.pick("f", "f", "g")
        pre, x = self.recv()
        arg = "1u8" if self.p(0.1) else ""
        e = f"{x}.{name}({arg})"
        r = self.r.random()
        if r < 0.06:
            e = f"keep!({e})"
        elif r < 0.10:
            e = f"brings!({e})"
        elif r < 0.13:
            e = f"toks!({e})"
        elif r < 0.16:
            e = f"ext::run!({e})"
        elif r < 0.26:
            sep = "," if arg else ""
            e = f"{self.pick('A', 'B', 'D', 'Self_', 'B::<u8>', 'B::<String>')}::{name}({x}{sep}{arg})"
        elif r < 0.30:
            e = f"*Some(&{e}).unwrap()"
        elif r < 0.52:
            q = f"q.{name}({arg})"
            e = self.pick(
                f"Some({x}).map(|mut q| {q}).unwrap()", f"Some({x}).as_ref().map(|q| {q}).unwrap()",
                f"Some({x}).iter().map(|q| {q}).next().unwrap()", f"Some({x}).and_then(|mut q| Some({q})).unwrap()",
                f"vec![{x}].iter().map(|q| {q}).next().unwrap()", f"vec![{x}].iter_mut().map(|q| {q}).next().unwrap()",
                f"vec![{x}].into_iter().map(|mut q| {q}).next().unwrap()", f"(&vec![{x}]).into_iter().map(|q| {q}).last().unwrap()",
                f"vec![{x}].iter().enumerate().map(|(_, q)| {q}).max().unwrap()", f"vec![(1, {x})].iter().find_map(|(_, q)| Some({q})).unwrap()",
                f"Ok::<_, ()>({x}).map_err(|_| 1).map(|mut q| {q}).unwrap()", f"Err::<(), _>({x}).map_err(|mut q| {q}).unwrap_err()",
                f"{{ let mut n = 0; vec![{x}].iter().filter(|q| {{ n = {q}; true }}).count(); n }}",
                f"{{ let c: Vec<_> = vec![{x}].into_iter().collect(); c[0].{name}({arg}) }}",
                f"{{ let c: std::collections::HashMap<_, _> = vec![(1, {x})].into_iter().collect(); c.values().map(|q| {q}).sum() }}",
                f"{{ let mut c = std::collections::BTreeMap::<u8, _>::new(); c.insert(1, {x}); c[&1].{name}({arg}) }}",
                f"vec![{x}].iter().fold(0, |n, q| n + {q})", f"vec![{x}].drain(..).map(|mut q| {q}).next().unwrap()")
        line = len(self.out) + 1
        self.w(f"        pub fn c{c}() -> u32 {{ {' '.join(pre)} {e} }}")
        self.calls.append((line, name, f"m{m}::s{k}::c{c}"))


def check(work):
    r = subprocess.run(["cargo", "check", "--offline", "--message-format=json", "--quiet"], cwd=work, capture_output=True, text=True)
    bad = set()
    for l in r.stdout.splitlines():
        d = json.loads(l)
        msg = d.get("message") or {}
        if d.get("reason") == "compiler-message" and msg.get("level") == "error":
            for s in msg["spans"]:
                if s["is_primary"]:
                    at = s
                    while at.get("expansion") and at["file_name"] != "src/main.rs":
                        at = at["expansion"]["span"]
                    # An error in a macro body belongs to the call.
                    lines = {at["line_start"]}
                    x = at.get("expansion")
                    while x:
                        lines.add(x["span"]["line_start"]); x = x["span"].get("expansion")
                    bad |= lines
    return r.returncode == 0, bad


def hide(src, rng):
    """Takes out some `impl` blocks that can stand in another file: each one
    with no private method."""
    out, i = src[:], 0
    while i < len(src):
        m = re.match(r"( {4}| {8})(#\[cfg\([^\]]*\] )?impl\b(.*)", src[i])
        end = i
        if m and not src[i].rstrip().endswith("}"):
            while src[end] != m[1] + "}":
                end += 1
        if m:
            block = "\n".join(src[i:end + 1])
            private = " for " not in m[3].split("{")[0] and re.search(r"(?<!pub )\bfn ", block)
            if not private and rng.random() < 0.4:
                out[i:end + 1] = [""] * (end + 1 - i)
        i = end + 1
    return out


def main():
    tool, work = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
    seed = int(sys.argv[3]) if len(sys.argv) > 3 else 1
    count = int(sys.argv[4]) if len(sys.argv) > 4 else 150
    g = Gen(random.Random(seed))
    g.w("#![allow(warnings)]")
    for m in range(count):
        g.module(m)
    app = os.path.join(work, "app")
    far = outside(random.Random(seed * 7919))
    for name in ("app", "ext", "deep"):
        os.makedirs(os.path.join(work, name, "src"), exist_ok=True)
    package = '[package]\nname = "{}"\nversion = "0.1.0"\nedition = "2021"\n'
    dep = '\n[dependencies]\n{0} = {{ path = "../{0}" }}\n'
    manifest = {"deep": package.format("deep"), "ext": package.format("ext") + dep.format("deep"),
                "app": package.format("app") + dep.format("ext") + "\n[profile.dev]\ndebug = 0\n"}
    for name, text in manifest.items():
        open(os.path.join(work, name, "Cargo.toml"), "w").write(text)
    for name, text in far.items():
        open(os.path.join(work, name, "src", "lib.rs"), "w").write(text)
    src, live = g.out[:], {c[0]: c for c in g.calls}

    def write():
        mainfn = "fn main() {\n" + "\n".join(f'    println!("{ln} {{}}", {c[2]}());' for ln, c in sorted(live.items())) + "\n}"
        open(os.path.join(app, "src", "main.rs"), "w").write("\n".join(src) + "\n" + mainfn + "\n")

    for turn in range(25):
        write()
        done, bad = check(app)
        if done:
            break
        for b in sorted(bad):
            if b in live:
                src[b - 1] = ""
                del live[b]
            elif b <= len(src) and re.search(r"\bfn (f|g|node)\b.*}$", src[b - 1]):
                src[b - 1] = ""
            elif b <= len(src) and src[b - 1]:
                # A declaration that does not compile takes its module along.
                for lo, hi in g.spans:
                    if lo <= b <= hi:
                        if os.environ.get("RS_FUZZ_SHOW"):
                            print("dropped for", src[b - 1].strip())
                        for i in range(lo - 1, hi):
                            src[i] = ""
                        live = {k: v for k, v in live.items() if not lo <= k <= hi}
    else:
        sys.exit("the program never compiled")
    r = subprocess.run(["cargo", "run", "--offline", "--quiet"], cwd=app, capture_output=True, text=True)
    if r.returncode:
        sys.exit("the program failed: " + r.stderr[-800:])
    ran = {int(a): int(b) for a, b in (l.split() for l in r.stdout.splitlines())}
    failed, before = False, set()
    # First both crates in one repo. Then the app alone, so `ext` is unknown
    # code. The app gets its own repo last, because that hides it in the first.
    # Last the app with a registry folder that holds `ext` and `deep`.
    # Then the source of the app with no manifest.
    alone, split = os.path.join(work, "alone"), os.path.join(work, "split")
    main_rs = open(os.path.join(app, "src", "main.rs")).read().split("\n")
    for root, text in ((alone, main_rs), (split, hide(main_rs, random.Random(seed)))):
        os.makedirs(os.path.join(root, "src"), exist_ok=True)
        open(os.path.join(root, "src", "main.rs"), "w").write("\n".join(text))
    for mode, root, prefix in (("both", work, "app/"), ("app", app, ""), ("registry", app, ""), ("alone", alone, ""), ("split", split, "")):
        subprocess.run(["git", "init", "-q", root])
        crates = ["app/", "ext/", "deep/"] if mode == "both" else [""]
        names = ("src",) if mode in ("alone", "split") else ("src", "Cargo.toml")
        subprocess.run(["git", "-C", root, "add"] + [c + f for c in crates for f in names])
        env = dict(os.environ, CARGO_HOME=os.path.join(work, "home"))
        if mode == "registry":
            crates_io = 'source = "registry+https://github.com/rust-lang/crates.io-index"'
            lock = [f'[[package]]\nname = "app"\nversion = "0.1.0"\ndependencies = [\n "ext",\n]\n']
            for name, deps in (("ext", 'dependencies = [\n "deep",\n]\n'), ("deep", "")):
                lock.append(f'[[package]]\nname = "{name}"\nversion = "0.1.0"\n{crates_io}\n{deps}')
                to = os.path.join(work, "home", "registry", "src", "index.crates.io-1", name + "-0.1.0")
                shutil.copytree(os.path.join(work, name), to, dirs_exist_ok=True)
            open(os.path.join(app, "Cargo.lock"), "w").write("\n".join(lock))
            open(os.path.join(app, "Cargo.toml"), "w").write(package.format("app") + '\n[dependencies]\next = "0.1"\n')
            subprocess.run(["git", "-C", root, "add", "Cargo.lock"])
        out = subprocess.run([tool, root], capture_output=True, text=True, env=env).stdout
        tally, wrong, exact = collections.Counter(), [], set()
        for l in out.splitlines():
            loc, name, kind, mark, end, _, span = l.split("\t")[:7]
            path, line = loc.rsplit(":", 1)
            line = int(line)
            if path != prefix + "src/main.rs" or line not in ran or name != live[line][1] or mark == "no":
                continue
            want = ran[line]
            lo, hi = map(int, re.fullmatch(r"L(\d+)-L(\d+)", span).groups())
            crate = end.split("/")[0]
            if crate in far:
                ok = want >= 900000 and str(want) in " ".join(far[crate].split("\n")[lo - 1:hi])
            else:
                ok = lo <= want <= hi
            tally[mark, ok] += 1
            if mark == "ok":
                exact.add(line)
            if not ok and mark == "ok":
                wrong.append((line, want, end))
        print(f"seed {seed} {mode}: ran {len(ran)}, in the app {sum(v < 900000 for v in ran.values())}, exact right {tally['ok', True]}, "
              f"exact WRONG {tally['ok', False]}, guess right {tally['guess', True]}, guess wrong {tally['guess', False]}")
        for line, want, got in wrong[:8]:
            print(f"  line {line}: {src[line - 1].strip()}\n    ran {want}: {src[want - 1].strip() if want < 900000 else 'external'}\n    link {got}")
        # To know more must never cost an exact link.
        lost = before - exact if mode == "registry" else set()
        for line in sorted(lost)[:8]:
            print(f"  lost with the registry: line {line}: {src[line - 1].strip()}")
        before = exact
        failed |= bool(wrong or lost)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
