use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;
use sieve_core::{Graph, Kind, Node};

use crate::callers::{is_pure_word, parse_span, word_re, Direction, Hit};
use crate::grep::decode_file_bytes;
use crate::relations::WALK_RELATIONS;

pub const UNLINKED_READ_CAP: u64 = 4 * 1024 * 1024;
pub const UNLINKED_PARSE_CAP: u64 = 1024 * 1024;
pub const UNLINKED_TEXT_ROWS: usize = 5;
pub const UNLINKED_JSON_ROWS: usize = 200;
pub const UNLINKED_TEXT_WIDTH: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnlinkedUse {
    pub path: String,
    pub line: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unlinked {
    pub name: String,
    pub definitions: usize,
    pub count: usize,
    pub files: usize,
    pub files_not_checked: usize,
    pub uses: Vec<UnlinkedUse>,
}

pub type CodeUses<'f> = dyn Fn(&str, &str, &str, &[u32]) -> Option<Vec<u32>> + 'f;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Script,
    Python,
    Rust,
}

fn family_of(path: &str) -> Option<Family> {
    if let Some(lang) = sieve_core::lang::lang_for_path(Path::new(path)) {
        return match lang.grammar {
            "typescript" | "tsx" => Some(Family::Script),
            "python" => Some(Family::Python),
            _ => None,
        };
    }
    match sieve_core::lang::generic_lang_of(path) {
        Some(lang) if lang.name == "rust" => Some(Family::Rust),
        _ => None,
    }
}

pub fn unlinked_word<'a>(
    query: &'a str,
    matches: &'a [(&'a Node, Vec<Hit<'a>>)],
    direction: Direction,
) -> Option<&'a str> {
    if direction == Direction::Out {
        return None;
    }
    let first = matches.first()?.0;
    let word: &str = if matches.iter().any(|(n, _)| n.name == query) {
        query
    } else if matches.iter().all(|(n, _)| n.name == first.name) {
        first.name.as_str()
    } else {
        return None;
    };
    if !is_pure_word(word) {
        return None;
    }
    if matches
        .iter()
        .any(|(n, _)| n.name == word && n.kind == Kind::File)
    {
        return None;
    }
    Some(word)
}

type Cover<'g> = HashMap<&'g str, Vec<(u32, u32)>>;

const WHOLE_FILE: (u32, u32) = (0, u32::MAX);

fn cover_node<'g>(cover: &mut Cover<'g>, node: &'g Node) {
    let span = if node.kind == Kind::File {
        Some(WHOLE_FILE)
    } else {
        parse_span(&node.span)
    };
    if let Some(span) = span {
        cover.entry(node.path.as_str()).or_default().push(span);
    }
}

fn is_covered(spans: Option<&Vec<(u32, u32)>>, line: u32) -> bool {
    spans.is_some_and(|s| s.iter().any(|&(a, b)| a <= line && line <= b))
}

fn compiled(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn is_plain_text(family: Family, line: &str) -> bool {
    let trimmed = line.trim();
    let comment = match family {
        Family::Python => "#",
        Family::Script | Family::Rust => "//",
    };
    if trimmed.starts_with(comment) && !trimmed.contains(['{', '$']) {
        return true;
    }
    static SCRIPT: OnceLock<Option<Regex>> = OnceLock::new();
    static RUST: OnceLock<Option<Regex>> = OnceLock::new();
    static PYTHON: OnceLock<Option<Regex>> = OnceLock::new();
    let import = match family {
        Family::Script => compiled(
            &SCRIPT,
            r#"^\s*(?:import|export)\s+[A-Za-z0-9_\s{},*]+\s+from\s+(?:'[^']*'|"[^"]*");?\s*$"#,
        ),
        Family::Rust => compiled(
            &RUST,
            r"^\s*(?:pub(?:\s*\([^)]*\))?\s+)?use\s+[A-Za-z0-9_:{}*,\s]+;\s*$",
        ),
        Family::Python => compiled(
            &PYTHON,
            r"^\s*(?:from\s+[A-Za-z0-9_.]+\s+import\s+[A-Za-z0-9_.,*()\s]+|import\s+[A-Za-z0-9_.,\s]+)$",
        ),
    };
    import.is_some_and(|re| re.is_match(line))
}

fn cut_to_width(text: &str) -> &str {
    match text.char_indices().nth(UNLINKED_TEXT_WIDTH) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

pub fn unlinked_uses(
    graph: &Graph,
    root: &Path,
    word: &str,
    matches: &[(&Node, Vec<Hit>)],
    word_files: &[String],
    code_uses: &CodeUses,
) -> Option<Unlinked> {
    let definitions: Vec<&Node> = graph
        .nodes
        .iter()
        .filter(|n| n.name == word && n.kind != Kind::File)
        .collect();
    let mut families: Vec<Family> = Vec::with_capacity(3);
    for node in &definitions {
        if let Some(family) = family_of(&node.path) {
            if !families.contains(&family) {
                families.push(family);
            }
        }
    }
    if families.is_empty() {
        return None;
    }
    let matched: Vec<&(&Node, Vec<Hit>)> = matches
        .iter()
        .filter(|(n, _)| n.name == word && n.kind != Kind::File)
        .collect();
    if matched.len() < definitions.len() && matched.iter().any(|(_, hits)| !hits.is_empty()) {
        return None;
    }
    let mut files: Vec<(&str, Family)> = Vec::with_capacity(word_files.len());
    for path in word_files {
        if let Some(family) = family_of(path).filter(|f| families.contains(f)) {
            files.push((path.as_str(), family));
        }
    }
    if files.is_empty() {
        return None;
    }
    let re = word_re(word)?;

    let mut cover: Cover = HashMap::new();
    for node in &definitions {
        cover_node(&mut cover, node);
    }
    for (_, hits) in &matched {
        for hit in hits {
            if let (Some(node), true) = (hit.node, hit.depth <= 1) {
                cover_node(&mut cover, node);
            }
        }
    }
    let matched_ids: HashSet<&str> = matched.iter().map(|(n, _)| n.id.as_str()).collect();
    let others: HashSet<&str> = definitions
        .iter()
        .map(|n| n.id.as_str())
        .filter(|id| !matched_ids.contains(id))
        .collect();
    if !others.is_empty() {
        let callers: HashSet<&str> = graph
            .edges
            .iter()
            .filter(|e| WALK_RELATIONS.contains(&e.relation) && others.contains(e.target.as_str()))
            .map(|e| e.source.as_str())
            .collect();
        if !callers.is_empty() {
            for node in graph
                .nodes
                .iter()
                .filter(|n| callers.contains(n.id.as_str()))
            {
                cover_node(&mut cover, node);
            }
        }
    }

    let mut read_bytes = 0u64;
    let mut parse_bytes = 0u64;
    let mut files_not_checked = 0usize;
    let mut count = 0usize;
    let mut files_with_use = 0usize;
    let mut uses: Vec<UnlinkedUse> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    for (path, family) in files {
        let full = root.join(path);
        let Ok(meta) = std::fs::metadata(&full) else {
            continue;
        };
        let size = meta.len();
        if read_bytes + size > UNLINKED_READ_CAP {
            files_not_checked += 1;
            continue;
        }
        buf.clear();
        let read = std::fs::File::open(&full)
            .and_then(|mut f| std::io::Read::read_to_end(&mut f, &mut buf));
        if read.is_err() {
            continue;
        }
        read_bytes += size;
        let Some(text) = decode_file_bytes(&buf) else {
            continue;
        };
        let spans = cover.get(path);
        let mut candidates: Vec<(u32, &str)> = Vec::new();
        for (i, line) in text.split('\n').enumerate() {
            let number = i as u32 + 1;
            if !re.is_match(line) || is_covered(spans, number) || is_plain_text(family, line) {
                continue;
            }
            candidates.push((number, line));
        }
        if candidates.is_empty() {
            continue;
        }
        if parse_bytes + size > UNLINKED_PARSE_CAP {
            files_not_checked += 1;
            continue;
        }
        parse_bytes += size;
        let numbers: Vec<u32> = candidates.iter().map(|(n, _)| *n).collect();
        let Some(mut kept) = code_uses(path, &text, word, &numbers) else {
            continue;
        };
        kept.sort_unstable();
        kept.dedup();
        let mut here = 0usize;
        for (number, line) in &candidates {
            if kept.binary_search(number).is_err() {
                continue;
            }
            here += 1;
            if uses.len() < UNLINKED_JSON_ROWS {
                uses.push(UnlinkedUse {
                    path: path.to_string(),
                    line: *number,
                    text: cut_to_width(line.trim()).to_string(),
                });
            }
        }
        if here > 0 {
            count += here;
            files_with_use += 1;
        }
    }
    if count == 0 {
        return None;
    }
    Some(Unlinked {
        name: word.to_string(),
        definitions: definitions.len(),
        count,
        files: files_with_use,
        files_not_checked,
        uses,
    })
}

fn lead(unlinked: &Unlinked) -> &'static str {
    if unlinked.files_not_checked > 0 {
        "at least "
    } else {
        ""
    }
}

fn count_phrase(count: usize) -> String {
    if count == 1 {
        "1 use not linked".to_string()
    } else {
        format!("{count} uses not linked")
    }
}

pub fn unlinked_note(unlinked: &Unlinked) -> String {
    let lead = lead(unlinked);
    let name = &unlinked.name;
    let product = sieve_core::product().name;
    let mut lines: Vec<String> = Vec::with_capacity(UNLINKED_TEXT_ROWS + 4);
    if unlinked.count == 1 {
        lines.push(format!(
            "{lead}1 use of {name} is not linked — the index cannot prove its target, so this answer can be incomplete"
        ));
    } else {
        let files = if unlinked.files == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", unlinked.files)
        };
        lines.push(format!(
            "{lead}{} uses of {name} in {files} are not linked — the index cannot prove their target, so this answer can be incomplete",
            unlinked.count
        ));
    }
    if unlinked.definitions >= 2 {
        lines.push(format!(
            "{} symbols share the name {name} — each use can belong to any of them",
            unlinked.definitions
        ));
    }
    let shown = unlinked.uses.len().min(UNLINKED_TEXT_ROWS);
    for u in &unlinked.uses[..shown] {
        lines.push(format!("  {}:{}  {}", u.path, u.line, u.text));
    }
    let rest = unlinked.count.saturating_sub(shown);
    if rest > 0 {
        lines.push(format!("  … {rest} more — run {product} find {name}"));
    }
    if unlinked.files_not_checked > 0 {
        lines.push(format!(
            "  {} more files hold the word and have no check — run {product} find {name}",
            unlinked.files_not_checked
        ));
    }
    lines.join("\n")
}

/// The answer line when a use has no link. `callers` is the caller count, or
/// `None` when the answer has no caller.
pub fn unlinked_label(callers: Option<&str>, unlinked: &Unlinked) -> String {
    let phrase = count_phrase(unlinked.count);
    let lead = lead(unlinked);
    match callers {
        None => format!("{lead}{phrase}"),
        Some(callers) => format!("{callers} \u{b7} {lead}{phrase}"),
    }
}

pub fn with_unlinked_note(body: &str, unlinked: Option<&Unlinked>) -> String {
    let Some(unlinked) = unlinked else {
        return body.to_string();
    };
    let note = unlinked_note(unlinked);
    let (core, newline) = match body.strip_suffix('\n') {
        Some(core) => (core, "\n"),
        None => (body, ""),
    };
    format!("{core}\n\n{note}{newline}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use sieve_core::{Confidence, Edge, Meta, Origin, Relation, SummaryState};
    use std::cell::{Cell, RefCell};

    fn node(id: &str, name: &str, kind: Kind, path: &str, span: &str) -> Node {
        Node {
            id: id.to_string(),
            name: name.to_string(),
            kind,
            owner: None,
            path: path.to_string(),
            span: span.to_string(),
            signature: None,
            exported: true,
            origin: Origin::Ast,
            body_hash: "0".repeat(64),
            chars: None,
            body_text: None,
            arity: None,
            variadic: None,
            summary_state: SummaryState::Pending,
            summary: None,
            crux: None,
        }
    }

    fn def(id: &str, name: &str, path: &str, span: &str) -> Node {
        node(id, name, Kind::Function, path, span)
    }

    fn calls(source: &str, target: &str) -> Edge {
        Edge {
            source: source.to_string(),
            target: target.to_string(),
            relation: Relation::Calls,
            confidence: Confidence::Extracted,
        }
    }

    fn graph(nodes: Vec<Node>, edges: Vec<Edge>) -> Graph {
        Graph {
            meta: Meta {
                version: 1,
                node_count: nodes.len(),
                edge_count: edges.len(),
                languages: Vec::new(),
                scopes: Vec::new(),
            },
            nodes,
            edges,
        }
    }

    fn hit_on(node: &Node, depth: u32) -> Hit<'_> {
        Hit {
            id: node.id.clone(),
            relation: Relation::Calls,
            depth,
            node: Some(node),
            parent: None,
            exact: true,
        }
    }

    fn write(dir: &Path, name: &str, text: &str) -> String {
        let at = dir.join(name);
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent).expect("dir");
        }
        std::fs::write(at, text).expect("write");
        name.to_string()
    }

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| (*p).to_string()).collect()
    }

    fn all_lines(_: &str, _: &str, _: &str, lines: &[u32]) -> Option<Vec<u32>> {
        Some(lines.to_vec())
    }

    fn place(u: &Unlinked) -> Vec<(String, u32)> {
        u.uses.iter().map(|x| (x.path.clone(), x.line)).collect()
    }

    fn sample(count: usize, files: usize, definitions: usize) -> Unlinked {
        Unlinked {
            name: "run".to_string(),
            definitions,
            count,
            files,
            files_not_checked: 0,
            uses: (1..=count.min(UNLINKED_JSON_ROWS))
                .map(|i| UnlinkedUse {
                    path: "a.ts".to_string(),
                    line: i as u32,
                    text: format!("run({i});"),
                })
                .collect(),
        }
    }

    #[test]
    fn the_word_is_the_query_when_a_matched_symbol_has_that_name() {
        let upper = def("1", "Bar", "a.ts", "L1-L2");
        let lower = def("2", "bar", "a.ts", "L3-L4");
        let both = [(&upper, Vec::new()), (&lower, Vec::new())];
        assert_eq!(unlinked_word("Bar", &both, Direction::In), Some("Bar"));
        assert_eq!(unlinked_word("BAR", &both, Direction::In), None);
        let one = [(&lower, Vec::new())];
        assert_eq!(unlinked_word("Bar", &one, Direction::In), Some("bar"));
    }

    #[test]
    fn the_word_of_a_dotted_query_is_the_shared_name() {
        let a = def("1", "run", "a.ts", "L1-L2");
        let b = def("2", "run", "b.ts", "L1-L2");
        let matches = [(&a, Vec::new()), (&b, Vec::new())];
        assert_eq!(unlinked_word("A.run", &matches, Direction::In), Some("run"));
    }

    #[test]
    fn no_word_for_out_empty_mixed_file_or_impure_names() {
        let a = def("1", "run", "a.ts", "L1-L2");
        let b = def("2", "walk", "b.ts", "L1-L2");
        let file = node("3", "run", Kind::File, "run", "L1-L1");
        let odd = def("4", "run-it", "a.ts", "L1-L2");
        let mixed = [(&a, Vec::new()), (&b, Vec::new())];
        assert_eq!(unlinked_word("x.y", &mixed, Direction::In), None);
        let one = [(&a, Vec::new())];
        assert_eq!(unlinked_word("run", &one, Direction::Out), None);
        assert_eq!(unlinked_word("run", &[], Direction::In), None);
        let with_file = [(&a, Vec::new()), (&file, Vec::new())];
        assert_eq!(unlinked_word("run", &with_file, Direction::In), None);
        let impure = [(&odd, Vec::new())];
        assert_eq!(unlinked_word("run-it", &impure, Direction::In), None);
    }

    fn narrow_fixture(dir: &Path) -> Graph {
        write(dir, "pkg/a.ts", "function run() {}\nrun();\n");
        write(dir, "lib/b.ts", "function run() {}\n");
        write(dir, "lib/c.ts", "function go() {\n  b.run();\n}\n");
        write(dir, "app/d.ts", "x.run();\n");
        graph(
            vec![
                def("A", "run", "pkg/a.ts", "L1-L1"),
                def("B", "run", "lib/b.ts", "L1-L1"),
                def("callB", "go", "lib/c.ts", "L1-L3"),
            ],
            vec![calls("callB", "B")],
        )
    }

    const NARROW_FILES: [&str; 4] = ["app/d.ts", "lib/b.ts", "lib/c.ts", "pkg/a.ts"];

    #[test]
    fn a_narrowed_query_skips_a_call_linked_to_the_other_definition() {
        let dir = TempDir::new("unlinked-narrow");
        let g = narrow_fixture(&dir);
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&NARROW_FILES);
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).expect("note");
        assert_eq!(
            place(&got),
            vec![("app/d.ts".to_string(), 1), ("pkg/a.ts".to_string(), 2)]
        );
        assert_eq!(got.definitions, 2);
        assert_eq!(got.files, 2);
    }

    #[test]
    fn a_narrowed_query_with_a_caller_gives_no_note() {
        let dir = TempDir::new("unlinked-narrow-hit");
        let g = narrow_fixture(&dir);
        let caller = &g.nodes[2];
        let matches = [(&g.nodes[0], vec![hit_on(caller, 1)])];
        let files = strings(&NARROW_FILES);
        assert_eq!(
            unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines),
            None
        );
    }

    #[test]
    fn a_definition_with_no_family_reads_no_file() {
        let dir = TempDir::new("unlinked-go");
        write(&dir, "a.ts", "run();\n");
        let g = graph(vec![def("A", "run", "main.go", "L1-L2")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let called = Cell::new(false);
        let probe = |_: &str, _: &str, _: &str, lines: &[u32]| {
            called.set(true);
            Some(lines.to_vec())
        };
        let files = strings(&["a.ts", "main.go"]);
        assert_eq!(
            unlinked_uses(&g, &dir, "run", &matches, &files, &probe),
            None
        );
        assert!(!called.get());
    }

    #[test]
    fn only_files_of_a_definition_family_count() {
        let dir = TempDir::new("unlinked-family");
        for name in ["a.ts", "b.tsx", "c.js", "d.py", "e.rs", "f.go"] {
            write(&dir, name, "run();\n");
        }
        let files = strings(&["a.ts", "b.tsx", "c.js", "d.py", "e.rs", "f.go"]);
        let check = |def_path: &str| {
            let g = graph(vec![def("A", "run", def_path, "L9-L9")], Vec::new());
            let matches = [(&g.nodes[0], Vec::new())];
            let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines);
            got.map(|u| u.uses.into_iter().map(|x| x.path).collect::<Vec<_>>())
        };
        assert_eq!(check("x.ts"), Some(strings(&["a.ts", "b.tsx", "c.js"])));
        assert_eq!(check("x.tsx"), Some(strings(&["a.ts", "b.tsx", "c.js"])));
        assert_eq!(check("x.py"), Some(strings(&["d.py"])));
        assert_eq!(check("x.rs"), Some(strings(&["e.rs"])));
        assert_eq!(check("x.go"), None);
    }

    fn lines_sent(dir: &Path, def_path: &str, file: &str, text: &str) -> Vec<u32> {
        write(dir, file, text);
        let g = graph(vec![def("A", "run", def_path, "L90-L90")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let seen = RefCell::new(Vec::new());
        let probe = |_: &str, _: &str, _: &str, lines: &[u32]| {
            seen.borrow_mut().extend_from_slice(lines);
            Some(Vec::new())
        };
        let files = vec![file.to_string()];
        let _ = unlinked_uses(&g, dir, "run", &matches, &files, &probe);
        seen.into_inner()
    }

    #[test]
    fn the_text_rule_drops_comments_and_imports_in_typescript() {
        let dir = TempDir::new("unlinked-text-ts");
        let text = [
            "// run()",
            "  // run { a }",
            "// ${run}",
            "import { run } from \"x\";",
            "import run, * as all from 'y'",
            "export { run } from \"z\";",
            "import { run } from \"x\"; run();",
            "const a = run(); // run",
            "run();",
            "import(\"run\")",
            "",
        ]
        .join("\n");
        assert_eq!(
            lines_sent(&dir, "x.ts", "a.ts", &text),
            vec![2, 3, 7, 8, 9, 10]
        );
    }

    #[test]
    fn the_text_rule_drops_comments_and_imports_in_rust() {
        let dir = TempDir::new("unlinked-text-rs");
        let text = [
            "// run",
            "use a::run;",
            "pub use a::{run, b};",
            "pub(crate) use a::run;",
            "use a::run as r; run();",
            "// run {}",
            "let x = run();",
            "use a::run",
            "",
        ]
        .join("\n");
        assert_eq!(lines_sent(&dir, "x.rs", "a.rs", &text), vec![5, 6, 7, 8]);
    }

    #[test]
    fn the_text_rule_drops_comments_and_imports_in_python() {
        let dir = TempDir::new("unlinked-text-py");
        let text = [
            "# run",
            "from m import run",
            "from m.n import (a, run)",
            "import run",
            "import a.run, b",
            "# run {x}",
            "run()",
            "x = run # note",
            "",
        ]
        .join("\n");
        assert_eq!(lines_sent(&dir, "x.py", "a.py", &text), vec![6, 7, 8]);
    }

    #[test]
    fn a_whole_word_has_ascii_boundaries() {
        let dir = TempDir::new("unlinked-boundary");
        let text = "runner();\nrun_it();\nx.run();\n_run;\n\u{e9}run();\nrun2;\n(run)\n";
        assert_eq!(lines_sent(&dir, "x.ts", "a.ts", text), vec![3, 5, 7]);
    }

    #[test]
    fn lines_inside_definitions_and_caller_spans_are_not_reported() {
        let dir = TempDir::new("unlinked-cover");
        write(&dir, "a.ts", "function run() {\n  run();\n}\nrun();\n");
        write(&dir, "b.ts", "go();\nrun();\nrun();\n");
        let g = graph(
            vec![
                def("A", "run", "a.ts", "L1-L3"),
                def("go", "go", "b.ts", "L1-L2"),
            ],
            Vec::new(),
        );
        let matches = [(&g.nodes[0], vec![hit_on(&g.nodes[1], 1)])];
        let files = strings(&["a.ts", "b.ts"]);
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).expect("note");
        assert_eq!(
            place(&got),
            vec![("a.ts".to_string(), 4), ("b.ts".to_string(), 3)]
        );
    }

    #[test]
    fn a_deeper_hit_covers_no_line() {
        let dir = TempDir::new("unlinked-deep");
        write(&dir, "b.ts", "run();\n");
        let g = graph(
            vec![
                def("A", "run", "a.ts", "L1-L1"),
                def("go", "go", "b.ts", "L1-L1"),
            ],
            Vec::new(),
        );
        let matches = [(&g.nodes[0], vec![hit_on(&g.nodes[1], 2)])];
        let files = strings(&["b.ts"]);
        assert!(unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).is_some());
    }

    #[test]
    fn a_hit_with_a_file_node_covers_the_whole_file() {
        let dir = TempDir::new("unlinked-file-hit");
        write(&dir, "b.ts", "x();\n\n\nrun();\n");
        write(&dir, "c.ts", "run();\n");
        let g = graph(
            vec![
                def("A", "run", "a.ts", "L1-L1"),
                node("f", "b.ts", Kind::File, "b.ts", "L1-L1"),
            ],
            Vec::new(),
        );
        let matches = [(&g.nodes[0], vec![hit_on(&g.nodes[1], 1)])];
        let files = strings(&["b.ts", "c.ts"]);
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).expect("note");
        assert_eq!(place(&got), vec![("c.ts".to_string(), 1)]);
    }

    #[test]
    fn a_file_that_cannot_be_read_does_not_count() {
        let dir = TempDir::new("unlinked-missing");
        write(&dir, "b.ts", "run();\n");
        let g = graph(vec![def("A", "run", "a.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["gone.ts", "b.ts"]);
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).expect("note");
        assert_eq!((got.count, got.files, got.files_not_checked), (1, 1, 0));
    }

    #[test]
    fn the_code_check_decides_which_lines_stay() {
        let dir = TempDir::new("unlinked-code-check");
        write(&dir, "b.ts", "run();\n\"run\";\nrun();\n");
        write(&dir, "c.ts", "\"run\";\n");
        let g = graph(vec![def("A", "run", "a.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["b.ts", "c.ts", "d.ts"]);
        let probe = |path: &str, text: &str, word: &str, lines: &[u32]| {
            assert_eq!(word, "run");
            assert!(text.contains("run"));
            (path != "c.ts").then(|| lines.iter().copied().filter(|l| l % 2 == 1).collect())
        };
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &probe).expect("note");
        assert_eq!(
            place(&got),
            vec![("b.ts".to_string(), 1), ("b.ts".to_string(), 3)]
        );
        assert_eq!(got.files, 1);
    }

    fn big(line_count: usize) -> String {
        format!("run();\n{}", "x".repeat(line_count))
    }

    fn quiet(size: usize) -> String {
        format!("// run\n{}", "x".repeat(size))
    }

    #[test]
    fn the_read_cap_counts_the_files_it_skips() {
        let dir = TempDir::new("unlinked-read-cap");
        write(&dir, "a.ts", &quiet(3 * 1024 * 1024));
        write(&dir, "b.ts", &quiet(2 * 1024 * 1024));
        write(&dir, "c.ts", "run();\n");
        let g = graph(vec![def("A", "run", "z.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["a.ts", "b.ts", "c.ts"]);
        let wide = |_: &str, _: &str, _: &str, lines: &[u32]| Some(lines.to_vec());
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &wide).expect("note");
        assert_eq!((got.count, got.files_not_checked), (1, 1));
        let note = unlinked_note(&got);
        assert!(note.starts_with("at least 1 use of run is not linked"));
        assert!(
            note.ends_with("  1 more files hold the word and have no check — run sieve find run")
        );
    }

    #[test]
    fn the_parse_cap_counts_the_files_it_skips() {
        let dir = TempDir::new("unlinked-parse-cap");
        write(&dir, "a.ts", &big(600 * 1024));
        write(&dir, "b.ts", &big(600 * 1024));
        write(&dir, "c.ts", "run();\n");
        let g = graph(vec![def("A", "run", "z.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["a.ts", "b.ts", "c.ts"]);
        let sent = RefCell::new(Vec::new());
        let probe = |path: &str, _: &str, _: &str, lines: &[u32]| {
            sent.borrow_mut().push(path.to_string());
            Some(lines.to_vec())
        };
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &probe).expect("note");
        assert_eq!(sent.into_inner(), strings(&["a.ts", "c.ts"]));
        assert_eq!((got.count, got.files_not_checked), (2, 1));
    }

    #[test]
    fn no_use_and_an_unchecked_file_gives_none() {
        let dir = TempDir::new("unlinked-none");
        write(&dir, "a.ts", &big(1024 * 1024));
        write(&dir, "b.ts", &big(1024 * 1024));
        let g = graph(vec![def("A", "run", "z.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["a.ts", "b.ts"]);
        let none = |_: &str, _: &str, _: &str, _: &[u32]| Some(Vec::new());
        assert_eq!(
            unlinked_uses(&g, &dir, "run", &matches, &files, &none),
            None
        );
    }

    #[test]
    fn the_json_list_stops_at_its_cap_and_count_does_not() {
        let dir = TempDir::new("unlinked-json-cap");
        write(&dir, "a.ts", &"run();\n".repeat(250));
        let g = graph(vec![def("A", "run", "z.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["a.ts"]);
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).expect("note");
        assert_eq!((got.count, got.uses.len()), (250, UNLINKED_JSON_ROWS));
        assert_eq!(got.uses[199].line, 200);
    }

    #[test]
    fn a_long_line_is_cut_on_a_character_boundary() {
        let dir = TempDir::new("unlinked-cut");
        let line = format!("  run(\"{}\");  ", "\u{e9}".repeat(200));
        write(&dir, "a.ts", &line);
        let g = graph(vec![def("A", "run", "z.ts", "L1-L1")], Vec::new());
        let matches = [(&g.nodes[0], Vec::new())];
        let files = strings(&["a.ts"]);
        let got = unlinked_uses(&g, &dir, "run", &matches, &files, &all_lines).expect("note");
        let text = &got.uses[0].text;
        assert_eq!(text.chars().count(), UNLINKED_TEXT_WIDTH);
        assert!(text.starts_with("run(\"\u{e9}"));
        assert!(!text.starts_with(' '));
    }

    #[test]
    fn the_note_for_one_use_names_no_file_count() {
        let note = unlinked_note(&sample(1, 1, 1));
        assert_eq!(
            note,
            "1 use of run is not linked — the index cannot prove its target, so this answer can be incomplete\n  a.ts:1  run(1);"
        );
    }

    #[test]
    fn the_note_for_many_uses_shows_5_rows_and_the_rest() {
        let note = unlinked_note(&sample(7, 2, 3));
        let lines: Vec<&str> = note.lines().collect();
        assert_eq!(
            lines[0],
            "7 uses of run in 2 files are not linked — the index cannot prove their target, so this answer can be incomplete"
        );
        assert_eq!(
            lines[1],
            "3 symbols share the name run — each use can belong to any of them"
        );
        assert_eq!(lines[2], "  a.ts:1  run(1);");
        assert_eq!(lines[6], "  a.ts:5  run(5);");
        assert_eq!(lines[7], "  … 2 more — run sieve find run");
        assert_eq!(lines.len(), 8);
        assert!(!note.ends_with('\n'));
        assert!(unlinked_note(&sample(6, 1, 1)).contains("in 1 file are not linked"));
    }

    #[test]
    fn the_label_has_one_form_with_hits_and_one_without() {
        let mut u = sample(3, 1, 1);
        assert_eq!(unlinked_label(None, &u), "3 uses not linked");
        assert_eq!(
            unlinked_label(Some("2 exact callers"), &u),
            "2 exact callers · 3 uses not linked"
        );
        u.files_not_checked = 1;
        assert_eq!(unlinked_label(None, &u), "at least 3 uses not linked");
        assert_eq!(
            unlinked_label(Some("4 exact callers"), &sample(1, 1, 1)),
            "4 exact callers · 1 use not linked"
        );
    }

    #[test]
    fn the_note_goes_after_the_body_with_one_blank_line() {
        let u = sample(1, 1, 1);
        let note = unlinked_note(&u);
        assert_eq!(with_unlinked_note("body\n", None), "body\n");
        assert_eq!(with_unlinked_note("body", None), "body");
        assert_eq!(
            with_unlinked_note("body\n", Some(&u)),
            format!("body\n\n{note}\n")
        );
        assert_eq!(
            with_unlinked_note("body", Some(&u)),
            format!("body\n\n{note}")
        );
    }

    #[test]
    fn the_json_keys_are_camel_case() {
        let value = serde_json::to_value(sample(1, 1, 1)).expect("json");
        assert_eq!(value["filesNotChecked"], 0);
        assert_eq!(value["uses"][0]["path"], "a.ts");
        assert_eq!(value["uses"][0]["line"], 1);
    }
}
