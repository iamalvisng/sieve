//! A file that nests thousands of levels deep must not stop the build. Each
//! test runs on a thread with a 2 MB stack, as an MCP server thread does.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use sieve_core::Kind;
use sieve_parse::{build_graph_cached, BuildReport};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A temp dir that removes itself on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("sieve-deep-{}-{n}", std::process::id()));
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir(path)
    }

    fn build(&self) -> BuildReport {
        build_graph_cached(&self.0, &self.0.join("sieve")).expect("build succeeds")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn on_a_small_stack(work: fn()) {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(work)
        .expect("spawn")
        .join()
        .expect("the work passes");
}

fn wrap(before: &str, open: &str, mid: &str, close: &str, after: &str, n: usize) -> String {
    format!(
        "{before}{}{mid}{}{after}\n",
        open.repeat(n),
        close.repeat(n)
    )
}

/// One deep file per language. The R grammar has its own limit.
fn shapes(n: usize) -> Vec<(&'static str, String)> {
    vec![
        (
            "a.ts",
            wrap("export function f() { return ", "g(", "1", ")", "; }", n),
        ),
        (
            "b.js",
            wrap("function f() { return a", "", "", ".b()", "; }", n),
        ),
        ("c.tsx", wrap("const X = () => ", "<D>", "", "</D>", ";", n)),
        ("d.py", wrap("def f():\n    return ", "g(", "1", ")", "", n)),
        (
            "e.go",
            wrap("package p\nfunc f() { ", "g(", "1", ")", " }", n),
        ),
        (
            "F.java",
            wrap("class F { void f() { ", "g(", "1", ")", "; } }", n),
        ),
        ("g.kt", wrap("fun f() { ", "g(", "1", ")", " }", n)),
        (
            "h.cs",
            wrap("class H { void F() { ", "G(", "1", ")", "; } }", n),
        ),
        (
            "i.php",
            wrap("<?php\nfunction f() { ", "g(", "1", ")", "; }", n),
        ),
        ("j.swift", wrap("func f() { ", "g(", "1", ")", " }", n)),
        ("k.rs", wrap("fn f() { ", "g(", "1", ")", "; }", n)),
        ("m.c", wrap("void f() { ", "g(", "1", ")", "; }", n)),
        ("o.dart", wrap("void f() { ", "g(", "1", ")", "; }", n)),
        ("p.rb", wrap("def f; ", "g(", "1", ")", "; end", n)),
        ("n.cpp", wrap("void f() { ", "g(", "1", ")", "; }", n)),
    ]
}

#[test]
fn a_file_past_the_limit_costs_only_its_own_symbols() {
    on_a_small_stack(|| {
        let dir = TempDir::new();
        fs::write(dir.0.join("ok.ts"), "export function ok() {}\n").expect("write");
        for (name, text) in shapes(6_000) {
            fs::write(dir.0.join(name), text).expect("write");
        }
        let cold = dir.build();
        let has = |name: &str| cold.graph.nodes.iter().any(|n| n.name == name);
        assert!(has("ok"), "the other files keep their symbols");
        for (name, _) in shapes(1) {
            let told = cold
                .errors
                .iter()
                .any(|e| e.starts_with(&format!("{name}: ")));
            assert!(told, "{name}: {:?}", cold.errors);
            let node = cold
                .graph
                .nodes
                .iter()
                .any(|n| n.path == name && n.kind == Kind::File);
            assert!(node, "{name} stays in the index");
        }
        // The next build reads no file again, and says the same.
        let warm = dir.build();
        assert_eq!(warm.parsed, 0);
        assert_eq!(warm.errors, cold.errors);
    });
}

#[test]
fn a_file_below_the_limit_keeps_its_symbols() {
    on_a_small_stack(|| {
        let dir = TempDir::new();
        for (name, text) in shapes(400) {
            fs::write(dir.0.join(name), text).expect("write");
        }
        let report = dir.build();
        assert_eq!(report.errors, Vec::<String>::new());
        for (name, _) in shapes(1) {
            let symbol = report
                .graph
                .nodes
                .iter()
                .any(|n| n.path == name && n.kind != Kind::File);
            assert!(symbol, "{name} has its symbol");
        }
    });
}
