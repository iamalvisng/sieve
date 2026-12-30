//! Edge resolution: turns raw edges into real graph edges. Each rule
//! follows the TypeScript and Python edge rules.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use sieve_core::lang::lang_for_path;
use sieve_core::{Confidence, Edge, Kind, Node, Relation};

use crate::cs_index::CsIndex;
use crate::extract::{CsRec, CsShape, GoRec, JavaRec, KtRec, PyRec, RawEdge, ReExport, RustRec};
use crate::generic::generic_lang_of;
use crate::go_index::GoIndex;
use crate::java_index::JavaIndex;
use crate::kt_index::KtIndex;
use crate::py_tree::{Outcome as PyOutcome, PyIndex};
use crate::rust_crates::CrateSource;
use crate::rust_link::{Found, RustCalls};
use crate::rust_tree::RustPackage;
use crate::ts_modules::TsModules;

/// Known source extensions `resolveImport` probes, in probe order.
const EXTS: [&str; 9] = [
    ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".py",
];

/// One name-indexed node, kept by reference into `nodes` so the indexes
/// below never copy a `Node`.
type NodeRef<'a> = &'a Node;

/// A Go module discovered in the repo: its `module` path from `go.mod`,
/// and the repo directory (posix, `""` for the repo root) that `go.mod`
/// lives in.
#[derive(Debug, Clone)]
pub struct GoModule {
    pub module: String,
    pub dir: String,
    /// The other modules this one may import from the repo: a pair of
    /// module path (`""` for a `go.work` entry) and repo dir, from
    /// `replace => ./path` and from `go.work use`.
    pub links: Vec<(String, String)>,
}

/// The per-node-name indexes `resolve_edges` builds once and every
/// relation's resolution reads from.
struct Indexes<'a> {
    node_ids: HashSet<&'a str>,
    /// Ids of the function and method nodes.
    callable_ids: HashSet<&'a str>,
    global_name: HashMap<&'a str, Vec<NodeRef<'a>>>,
    per_file_name: HashMap<&'a str, HashMap<&'a str, Vec<NodeRef<'a>>>>,
    owner_method: HashMap<String, Vec<NodeRef<'a>>>,
    class_parents: HashMap<String, Vec<String>>,
    /// A PHP class name to the trait names it pulls in with `use`, built
    /// only from `implements` raw edges in `.php` files.
    class_traits: HashMap<String, Vec<String>>,
    /// A `.go` file's directory (posix) to the ids of every `.go` file
    /// node in it, for `resolveGoImport`.
    go_files_by_dir: HashMap<String, Vec<String>>,
    /// Every directory-boundary path suffix of a `.java` file
    /// (`com/acme/Foo.java`, `acme/Foo.java`, ...) to its file node ids,
    /// for `resolveJavaImport`.
    java_files_by_suffix: HashMap<String, Vec<String>>,
    /// The same suffix index, for C/C++ header/source files, for
    /// `resolveCInclude`.
    c_files_by_suffix: HashMap<String, Vec<String>>,
    /// The same suffix index, for `.php` files, for `resolvePhpUse`.
    php_files_by_suffix: HashMap<String, Vec<String>>,
    /// Every directory (posix, `""` for the repo root) holding a `lib.rs`
    /// or `main.rs`, for `resolveRustUse`.
    rust_crate_roots: Vec<String>,
    /// The Rust module tree and items, for exact Rust call links.
    rust: RustCalls,
    /// The Python module map, for exact Python call links.
    py: PyIndex,
    /// The Go package index, for exact Go call links.
    go: GoIndex,
    /// The Java type index, for exact Java call links.
    java: JavaIndex,
    /// The C# type index, for exact C# call links.
    cs: CsIndex,
    /// The Kotlin file index, for exact Kotlin call links.
    kt: KtIndex,
    /// Ids of the definitions a `contains` raw edge marks as a direct
    /// named export (TS and JS).
    direct_exports: HashSet<&'a str>,
    /// Ids of the definitions a `contains` raw edge marks as their file's
    /// default export (TS and JS).
    default_exports: HashSet<&'a str>,
    /// A TS or JS file to its re-export records (`Named`, `Star`,
    /// `StarAs`), each with the repo file id its specifier resolves to, or
    /// `None` when the specifier is not relative or names no repo file.
    reexports: HashMap<&'a str, Vec<(&'a ReExport, Option<String>)>>,
    /// A TS or JS file to the export names that mint no function node
    /// (`Local` records).
    local_exports: HashMap<&'a str, HashMap<&'a str, LocalExport<'a>>>,
    /// The module facts for an import that is not relative.
    ts: Option<&'a TsModules>,
    /// Ids of TS and JS getters and setters. A value reference to one reads
    /// a property and never passes a function.
    accessors: HashSet<&'a str>,
    /// Ids of the components that a wrapper or another name gives.
    wrapped: HashSet<&'a str>,
    /// The result of each walk that [`find_export`] made.
    walks: RefCell<HashMap<(String, String, bool), Lookup>>,
    /// The result of each search that [`import_file`] made.
    modules: RefCell<HashMap<(String, String), Option<String>>>,
}

/// Resolves every raw edge into a real graph edge. Drops a raw edge that resolution cannot place. Equivalent
/// to [`resolve_edges_with_go_modules`] with no discovered Go modules, so
/// a `.go` file's import stays an external package string.
pub fn resolve_edges(nodes: &[Node], raw: &[RawEdge]) -> Vec<Edge> {
    resolve_edges_with_go_modules(nodes, raw, &[])
}

/// Resolves every raw edge into a real graph edge, with `go_modules` enabling Go module imports for `.go`
/// files. A TS or JS call to a named import resolves through its
/// specifier, and a call bound to a Node built-in module loses its
/// name-matched edge. Drops a raw edge that resolution cannot place.
pub fn resolve_edges_with_go_modules(
    nodes: &[Node],
    raw: &[RawEdge],
    go_modules: &[GoModule],
) -> Vec<Edge> {
    let ts = TsModules::default();
    resolve_edges_with_context(nodes, raw, go_modules, &[], None, &ts)
}

/// Resolves every raw edge like [`resolve_edges_with_go_modules`], and also
/// follows the module tree of `rust_packages` for exact Rust call links.
/// `crates` gives the sources of the crates that are not in the repo. `ts`
/// gives the repo file of a TS or JS import that is not relative.
pub fn resolve_edges_with_context(
    nodes: &[Node],
    raw: &[RawEdge],
    go_modules: &[GoModule],
    rust_packages: &[RustPackage],
    crates: Option<&CrateSource>,
    ts: &TsModules,
) -> Vec<Edge> {
    crate::deep::with_stack(|| link(nodes, raw, go_modules, rust_packages, crates, ts))
}

fn link(
    nodes: &[Node],
    raw: &[RawEdge],
    go_modules: &[GoModule],
    rust_packages: &[RustPackage],
    crates: Option<&CrateSource>,
    ts: &TsModules,
) -> Vec<Edge> {
    let mut idx = build_indexes(nodes, raw, Some(ts));
    idx.rust = RustCalls::build(raw, rust_packages, crates);
    idx.py = PyIndex::build(nodes, raw);
    idx.go = GoIndex::build(raw, go_modules);
    idx.java = JavaIndex::build(raw);
    idx.cs = CsIndex::build(raw);
    idx.kt = KtIndex::build(raw);

    let all: Vec<Edge> = raw
        .iter()
        .filter_map(|raw_edge| resolve_one(raw_edge, &idx, go_modules))
        .collect();
    // The map borrows the edge text, so no key clones a string. The first
    // edge of each (source, relation, target) stays, in resolve order. In a
    // TS or JS file, one exact edge makes it exact.
    let mut first: HashMap<(&str, &'static str, &str), usize> = HashMap::with_capacity(all.len());
    let mut keep: Vec<Option<Confidence>> = Vec::with_capacity(all.len());
    for (at, e) in all.iter().enumerate() {
        let key = (e.source.as_str(), e.relation.as_str(), e.target.as_str());
        let kept = *first.entry(key).or_insert(at);
        keep.push((kept == at).then_some(e.confidence));
        let better = keep[kept] != Some(e.confidence) && e.confidence == Confidence::Extracted;
        if kept != at && better && is_ts_file(e.source.split('#').next().unwrap_or("")) {
            keep[kept] = Some(e.confidence);
        }
    }
    let mut out: Vec<Edge> = all
        .into_iter()
        .zip(keep)
        .filter_map(|(edge, kept)| kept.map(|confidence| Edge { confidence, ..edge }))
        .collect();
    idx.rust.add_links(&mut out);
    out
}

/// Builds the three name indexes and the `classParents` map.
fn build_indexes<'a>(
    nodes: &'a [Node],
    raw: &'a [RawEdge],
    ts: Option<&'a TsModules>,
) -> Indexes<'a> {
    let node_ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let callable_ids: HashSet<&str> = nodes
        .iter()
        .filter(|n| matches!(n.kind, Kind::Function | Kind::Method))
        .map(|n| n.id.as_str())
        .collect();

    let mut global_name: HashMap<&str, Vec<NodeRef<'a>>> = HashMap::new();
    let mut per_file_name: HashMap<&str, HashMap<&str, Vec<NodeRef<'a>>>> = HashMap::new();
    let mut owner_method: HashMap<String, Vec<NodeRef<'a>>> = HashMap::new();
    let mut id_to_name: HashMap<&str, &str> = HashMap::new();
    let mut go_files_by_dir: HashMap<String, Vec<String>> = HashMap::new();
    let mut java_files_by_suffix: HashMap<String, Vec<String>> = HashMap::new();
    let mut c_files_by_suffix: HashMap<String, Vec<String>> = HashMap::new();
    let mut php_files_by_suffix: HashMap<String, Vec<String>> = HashMap::new();
    let mut rust_crate_roots: Vec<String> = Vec::new();

    for node in nodes {
        if node.kind == Kind::File {
            if node.path.ends_with(".go") {
                let dir = parent_dir(&node.path);
                go_files_by_dir
                    .entry(dir)
                    .or_default()
                    .push(node.id.clone());
            }
            if node.path.ends_with(".java") {
                for suffix in path_suffixes(&node.path) {
                    java_files_by_suffix
                        .entry(suffix)
                        .or_default()
                        .push(node.id.clone());
                }
            }
            if is_c_ext(&node.path) {
                for suffix in path_suffixes(&node.path) {
                    c_files_by_suffix
                        .entry(suffix)
                        .or_default()
                        .push(node.id.clone());
                }
            }
            if node.path.ends_with(".php") {
                for suffix in path_suffixes(&node.path) {
                    php_files_by_suffix
                        .entry(suffix)
                        .or_default()
                        .push(node.id.clone());
                }
            }
            if node.path == "lib.rs" || node.path == "main.rs" {
                rust_crate_roots.push(String::new());
            } else if node.path.ends_with("/lib.rs") || node.path.ends_with("/main.rs") {
                rust_crate_roots.push(parent_dir(&node.path));
            }
            continue;
        }
        id_to_name.insert(node.id.as_str(), node.name.as_str());
        global_name
            .entry(node.name.as_str())
            .or_default()
            .push(node);
        per_file_name
            .entry(node.path.as_str())
            .or_default()
            .entry(node.name.as_str())
            .or_default()
            .push(node);
        // The `ownerMethod` index covers method nodes only. A class, a
        // function, or any other kind never sits in this index, even when it
        // carries an `owner`-shaped id segment.
        if node.kind == Kind::Method {
            if let Some(owner) = owner_of(node) {
                owner_method
                    .entry(format!("{owner}.{}", node.name))
                    .or_default()
                    .push(node);
            }
        }
    }

    let mut class_parents: HashMap<String, Vec<String>> = HashMap::new();
    for edge in raw.iter().filter(|e| e.relation == Relation::Extends) {
        let (Some(class_name), Some(parent_name)) =
            (id_to_name.get(edge.source.as_str()), edge.name.as_deref())
        else {
            continue;
        };
        class_parents
            .entry((*class_name).to_string())
            .or_default()
            .push(parent_name.to_string());
    }

    let trait_names: HashSet<&str> = nodes
        .iter()
        .filter(|n| n.kind == Kind::Trait)
        .map(|n| n.name.as_str())
        .collect();
    let mut class_traits: HashMap<String, Vec<String>> = HashMap::new();
    for edge in raw.iter().filter(|e| e.relation == Relation::Implements) {
        let (Some(class_name), Some(trait_name)) =
            (id_to_name.get(edge.source.as_str()), edge.name.as_deref())
        else {
            continue;
        };
        if !is_php_file(&edge.file) || !trait_names.contains(trait_name) {
            continue;
        }
        class_traits
            .entry((*class_name).to_string())
            .or_default()
            .push(trait_name.to_string());
    }

    let direct_exports: HashSet<&str> = raw
        .iter()
        .filter(|e| e.relation == Relation::Contains && e.direct_export)
        .filter_map(|e| e.target_id.as_deref())
        .collect();

    let default_exports: HashSet<&str> = raw
        .iter()
        .filter(|e| e.relation == Relation::Contains && e.default_export)
        .filter_map(|e| e.target_id.as_deref())
        .collect();

    let mut reexports: HashMap<&str, Vec<(&ReExport, Option<String>)>> = HashMap::new();
    let mut local_exports: HashMap<&str, HashMap<&str, LocalExport>> = HashMap::new();
    for edge in raw.iter().filter(|e| e.relation == Relation::Imports) {
        match &edge.reexport {
            Some(ReExport::Local {
                export,
                local,
                imported,
            }) => {
                let from = edge.specifier.as_deref();
                // The rename plan has no module facts. It takes each such
                // export as unknown, so its rules do not change.
                let found = match (local, imported) {
                    _ if ts.is_none() => LocalExport::Unknown,
                    (Some(name), _) => LocalExport::Name(name),
                    (None, Some(imported)) => LocalExport::Import(
                        from.and_then(|spec| module_file(&node_ids, ts, &edge.file, spec)),
                        imported,
                    ),
                    _ => LocalExport::Unknown,
                };
                local_exports
                    .entry(edge.file.as_str())
                    .or_default()
                    .insert(export.as_str(), found);
            }
            Some(record) => {
                let target = edge
                    .specifier
                    .as_deref()
                    .and_then(|spec| module_file(&node_ids, ts, &edge.file, spec));
                reexports
                    .entry(edge.file.as_str())
                    .or_default()
                    .push((record, target));
            }
            None => {}
        }
    }

    let accessors: HashSet<&str> = nodes
        .iter()
        .filter(|n| n.kind == Kind::Method && is_accessor_signature(n.signature.as_deref()))
        .map(|n| n.id.as_str())
        .collect();

    let wrapped: HashSet<&str> = nodes
        .iter()
        .filter(|n| is_wrapped_component(n))
        .map(|n| n.id.as_str())
        .collect();

    Indexes {
        accessors,
        wrapped,
        walks: RefCell::default(),
        modules: RefCell::default(),
        direct_exports,
        default_exports,
        reexports,
        local_exports,
        ts,
        node_ids,
        callable_ids,
        global_name,
        per_file_name,
        owner_method,
        class_parents,
        class_traits,
        go_files_by_dir,
        java_files_by_suffix,
        c_files_by_suffix,
        php_files_by_suffix,
        rust_crate_roots,
        rust: RustCalls::default(),
        py: PyIndex::default(),
        go: GoIndex::default(),
        java: JavaIndex::default(),
        cs: CsIndex::default(),
        kt: KtIndex::default(),
    }
}

/// Reports whether a method signature opens with `get` or `set` before
/// its name, such as `static get size()`. A plain method named `get` has no
/// word before its `(`.
fn is_accessor_signature(signature: Option<&str>) -> bool {
    let head = signature.and_then(|s| s.split('(').next()).unwrap_or("");
    let words: Vec<&str> = head.split_whitespace().collect();
    words.len() > 1
        && words[..words.len() - 1]
            .iter()
            .any(|w| matches!(*w, "get" | "set"))
}

/// The posix directory holding `path`'s last segment, or `""` when `path`
/// has no `/` (the repo root).
fn parent_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

/// Every directory-boundary suffix of `path`'s posix segments, longest
/// first: `com/acme/Foo.java` gives `com/acme/Foo.java`, `acme/Foo.java`,
/// `Foo.java`.
fn path_suffixes(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    (0..parts.len()).map(|i| parts[i..].join("/")).collect()
}

/// C/C++ source and header extensions `resolveCInclude` matches, case
/// insensitively.
const C_EXTS: [&str; 12] = [
    "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "hxx", "inl", "ipp", "c++", "h++",
];

/// Reports whether `path`'s extension is a C/C++ source or header
/// extension.
fn is_c_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    C_EXTS.iter().any(|ext| lower.ends_with(&format!(".{ext}")))
}

/// Reports whether `path` is a Rust source file, by extension (Rust is a
/// breadth-tier grammar, so `lang_for_path` never claims it).
fn is_rust_file(path: &str) -> bool {
    path.ends_with(".rs")
}

/// Returns a node's owner name: its own `owner` field, else the
/// second-last dotted segment of its id after `#`.
fn owner_of(node: &Node) -> Option<String> {
    if let Some(owner) = &node.owner {
        return Some(owner.clone());
    }
    let after_hash = node.id.split_once('#')?.1;
    let segs: Vec<&str> = after_hash.split('.').collect();
    if segs.len() < 2 {
        return None;
    }
    Some(segs[segs.len() - 2].to_string())
}

/// Resolves one raw edge by its relation.
fn resolve_one(raw: &RawEdge, idx: &Indexes, go_modules: &[GoModule]) -> Option<Edge> {
    // An export record (`export ... from`, a local export name) feeds the
    // barrel walk only. It never becomes an `imports` graph edge.
    if raw.reexport.is_some() || matches!(raw.rust, Some(RustRec::Types { .. })) {
        return None;
    }
    match raw.relation {
        Relation::Contains => {
            let target = raw.target_id.clone()?;
            Some(Edge {
                source: raw.source.clone(),
                target,
                relation: Relation::Contains,
                confidence: Confidence::Extracted,
            })
        }
        Relation::Imports => {
            let specifier = raw.specifier.as_deref()?;
            let target = resolve_import_dispatch(idx, go_modules, &raw.file, specifier);
            Some(Edge {
                source: raw.source.clone(),
                target,
                relation: Relation::Imports,
                confidence: Confidence::Extracted,
            })
        }
        Relation::Calls => {
            let edge = resolve_calls(raw, idx)?;
            // A function passed as a value links only on an exact proof,
            // and never to a getter or setter.
            let exact = edge.confidence == Confidence::Extracted
                && !idx.accessors.contains(edge.target.as_str());
            (!raw.by_value || exact).then_some(edge)
        }
        Relation::Extends => {
            resolve_heritage(raw, Relation::Extends, &[Kind::Class, Kind::Interface], idx)
        }
        Relation::Implements => resolve_heritage(
            raw,
            Relation::Implements,
            &[Kind::Interface, Kind::Trait],
            idx,
        ),
        Relation::References => resolve_reference(raw, idx, go_modules),
    }
}

/// Dispatches a specifier to the resolver its importing file's grammar needs:
/// Go (only once a `go.mod` module was discovered), Java, C/C++, Rust, PHP,
/// else the dot-relative resolver every other grammar shares.
fn resolve_import_dispatch(
    idx: &Indexes,
    go_modules: &[GoModule],
    file: &str,
    specifier: &str,
) -> String {
    if !go_modules.is_empty() && file.ends_with(".go") {
        resolve_go_import(specifier, go_modules, &idx.go_files_by_dir)
    } else if is_java_file(file) {
        resolve_java_import(specifier, &idx.java_files_by_suffix)
    } else if is_c_ext(file) {
        resolve_c_include(specifier, file, &idx.node_ids, &idx.c_files_by_suffix)
    } else if is_rust_file(file) {
        resolve_rust_use(specifier, file, &idx.node_ids, &idx.rust_crate_roots)
    } else if is_php_file(file) {
        resolve_php_use(specifier, &idx.php_files_by_suffix)
    } else {
        resolve_import(&idx.node_ids, file, specifier)
    }
}

/// Resolves a Python function used as a value. The link stays only for an
/// exact proof, or a `self` or `cls` member, and only to a function or method.
fn resolve_py_ref(raw: &RawEdge, inner: Option<&PyRec>, idx: &Indexes) -> Option<Edge> {
    let call = RawEdge {
        py: inner.cloned(),
        ..raw.clone()
    };
    let edge = resolve_calls(&call, idx)?;
    let exact =
        edge.confidence == Confidence::Extracted || (raw.via_member && raw.recv_type.is_some());
    (exact && idx.callable_ids.contains(edge.target.as_str())).then_some(edge)
}

/// Resolves a `calls` raw edge: a typed member call via `resolve_typed_member`,
/// else a bare call via `resolve_name`, with a Python `Class` retry on miss.
fn resolve_calls(raw: &RawEdge, idx: &Indexes) -> Option<Edge> {
    if let Some(PyRec::Ref(inner)) = &raw.py {
        return resolve_py_ref(raw, inner.as_deref(), idx);
    }
    if raw.by_value && raw.kinds.is_some() {
        return resolve_jsx(raw, idx);
    }
    let name = raw.name.as_deref()?;
    if let Some(specifier) = raw.specifier.as_deref() {
        if is_node_builtin(specifier) {
            return None;
        }
        if raw.ns_export {
            // `r.fn()` on a named import: only a `export * as r` namespace
            // gives an exact edge. Any other result keeps the old path.
            if let Some(target) = ns_export_target(raw, name, specifier, &[Kind::Function], idx) {
                return Some(Edge {
                    source: raw.source.clone(),
                    target,
                    relation: Relation::Calls,
                    confidence: Confidence::Extracted,
                });
            }
        } else {
            let export = raw.import_name.as_deref().unwrap_or(name);
            match exact_import_target(raw, export, specifier, &[Kind::Function], idx) {
                ImportTarget::One(target) => {
                    return Some(Edge {
                        source: raw.source.clone(),
                        target,
                        relation: Relation::Calls,
                        confidence: Confidence::Extracted,
                    });
                }
                // The local name of an alias, default or namespace import
                // is free, so a name match on it means nothing.
                ImportTarget::Zero if raw.import_name.is_some() => return None,
                _ => {}
            }
        }
    }
    if let Some(PyRec::Call { chain }) = &raw.py {
        match idx.py.resolve_call(&raw.file, chain, name) {
            PyOutcome::Target(target) if idx.node_ids.contains(target.as_str()) => {
                return Some(Edge {
                    source: raw.source.clone(),
                    target,
                    relation: Relation::Calls,
                    confidence: Confidence::Extracted,
                });
            }
            // A repo module that lacks the name leaves no edge.
            PyOutcome::Drop => return None,
            _ => {}
        }
    }
    if let Some(GoRec::SameFile { target }) = &raw.go {
        if idx.node_ids.contains(target.as_str()) {
            return Some(Edge {
                source: raw.source.clone(),
                target: target.clone(),
                relation: Relation::Calls,
                confidence: Confidence::Extracted,
            });
        }
    }
    if let Some(GoRec::Cross(call)) = &raw.go {
        if let Some(target) = idx.go.resolve(&raw.file, call, name) {
            if idx.node_ids.contains(target.as_str()) {
                return Some(Edge {
                    source: raw.source.clone(),
                    target,
                    relation: Relation::Calls,
                    confidence: Confidence::Extracted,
                });
            }
        }
    }
    if let Some(JavaRec::Cross(call)) = &raw.java {
        if let Some(target) = idx.java.resolve(&raw.file, &raw.source, call, name) {
            if idx.node_ids.contains(target.as_str()) {
                return Some(Edge {
                    source: raw.source.clone(),
                    target,
                    relation: Relation::Calls,
                    confidence: Confidence::Extracted,
                });
            }
        }
    }
    if let Some(CsRec::Cross(call)) = &raw.cs {
        if let Some(target) = idx.cs.resolve(&raw.file, &raw.source, call, name) {
            if idx.node_ids.contains(target.as_str()) {
                return Some(Edge {
                    source: raw.source.clone(),
                    target,
                    relation: Relation::Calls,
                    confidence: Confidence::Extracted,
                });
            }
        }
        // Only a bare call keeps the old name path.
        if call.shape != CsShape::Bare {
            return None;
        }
    }
    if let Some(KtRec::Cross(call)) = &raw.kt {
        if let Some(target) = idx.kt.resolve(&raw.file, call, name) {
            if idx.node_ids.contains(target.as_str()) {
                return Some(Edge {
                    source: raw.source.clone(),
                    target,
                    relation: Relation::Calls,
                    confidence: Confidence::Extracted,
                });
            }
        }
    }
    let ts = is_ts_file(&raw.file);
    if let Some(target) = raw.target_id.as_ref().filter(|_| ts) {
        return idx.node_ids.contains(target.as_str()).then(|| Edge {
            source: raw.source.clone(),
            target: target.clone(),
            relation: Relation::Calls,
            confidence: Confidence::Extracted,
        });
    }
    if raw.via_member {
        let recv_type = raw.recv_type.as_deref()?;
        let (target, mut confidence) =
            resolve_typed_member(&raw.file, recv_type, name, raw.arg_count, idx)?;
        // Only the proof gives Extracted for a `.py`,
        // `.go`, `.java`, `.kt`, `.cs`, `.ts` or `.js` call.
        if ts
            || is_python_file(&raw.file)
            || is_go_file(&raw.file)
            || is_java_file(&raw.file)
            || is_kotlin_file(&raw.file)
            || is_csharp_file(&raw.file)
        {
            confidence = Confidence::Inferred;
        }
        return Some(Edge {
            source: raw.source.clone(),
            target,
            relation: Relation::Calls,
            confidence,
        });
    }
    if let Some(RustRec::Call { line }) = &raw.rust {
        match idx.rust.find(&raw.file, *line, name) {
            Found::Link(target, confidence) => {
                return Some(Edge {
                    source: raw.source.clone(),
                    target: target.to_string(),
                    relation: Relation::Calls,
                    confidence,
                })
            }
            // The call has a target that is no function of the repo.
            Found::Outside => return None,
            Found::Unknown => {}
        }
    }
    let proven = match &raw.py {
        Some(PyRec::SameFile { target }) => Some(target.clone()),
        _ => None,
    };
    if let Some(target) = proven.filter(|t| idx.node_ids.contains(t.as_str())) {
        return Some(Edge {
            source: raw.source.clone(),
            target,
            relation: Relation::Calls,
            confidence: Confidence::Extracted,
        });
    }
    let kinds = raw.kinds.clone().unwrap_or_else(|| bare_kinds(&raw.file));
    if let Some((target, mut confidence)) = resolve_name(&raw.file, name, &kinds, idx) {
        // Only the proof gives Extracted for a `.rs`,
        // `.java`, `.kt`, `.cs`, `.ts` or `.js` call.
        if ts
            || raw.file.ends_with(".rs")
            || is_python_file(&raw.file)
            || is_go_file(&raw.file)
            || is_java_file(&raw.file)
            || is_kotlin_file(&raw.file)
            || is_csharp_file(&raw.file)
        {
            confidence = Confidence::Inferred;
        }
        // Code renders such a component and never calls it, so `Error(..)` or
        // `@Column()` has another target.
        if confidence == Confidence::Inferred && idx.wrapped.contains(target.as_str()) {
            return None;
        }
        return Some(Edge {
            source: raw.source.clone(),
            target,
            relation: Relation::Calls,
            confidence,
        });
    }
    if is_python_file(&raw.file) {
        if let Some((target, _)) = resolve_name(&raw.file, name, &[Kind::Class], idx) {
            let confidence = Confidence::Inferred;
            return Some(Edge {
                source: raw.source.clone(),
                target,
                relation: Relation::Calls,
                confidence,
            });
        }
    }
    if is_swift_file(&raw.file) {
        let fallback = [Kind::Class, Kind::Struct, Kind::Enum];
        if let Some((target, confidence)) = resolve_name(&raw.file, name, &fallback, idx) {
            return Some(Edge {
                source: raw.source.clone(),
                target,
                relation: Relation::Calls,
                confidence,
            });
        }
    }
    None
}

/// Reports whether `node` is a component that a wrapper or another name gives
/// (`const Row = styled.tr`, `const Row = Base.Row`), and not a function that
/// the code itself writes. The signature shows it.
fn is_wrapped_component(node: &Node) -> bool {
    let value = node
        .signature
        .as_deref()
        .and_then(|s| s.strip_prefix(node.name.as_str()))
        .and_then(|s| s.strip_prefix(" = "));
    node.kind == Kind::Function
        && node.name.starts_with(|c: char| c.is_uppercase())
        && value.is_some_and(|v| {
            v.starts_with(|c: char| c.is_alphabetic())
                && !["async", "function"].iter().any(|w| v.starts_with(w))
        })
        && sieve_core::lang::lang_for_path(std::path::Path::new(&node.path))
            .is_some_and(|l| matches!(l.grammar, "typescript" | "tsx"))
}

/// Resolves a JSX tag. Only a proof gives a link: a local declaration, the
/// one export that an import names, or the one top-level declaration of the
/// file.
fn resolve_jsx(raw: &RawEdge, idx: &Indexes) -> Option<Edge> {
    let kinds = raw.kinds.as_deref()?;
    let target = match (&raw.target_id, raw.specifier.as_deref()) {
        (Some(id), _) => idx.node_ids.contains(id.as_str()).then(|| id.clone())?,
        (None, Some(specifier)) => {
            let name = raw.name.as_deref()?;
            if raw.ns_export {
                ns_export_target(raw, name, specifier, kinds, idx)?
            } else {
                let export = raw.import_name.as_deref().unwrap_or(name);
                match exact_import_target(raw, export, specifier, kinds, idx) {
                    ImportTarget::One(id) => id,
                    _ => return None,
                }
            }
        }
        (None, None) => match top_level(idx, &raw.file, raw.name.as_deref()?, kinds)[..] {
            [one] => one.id.clone(),
            _ => return None,
        },
    };
    Some(Edge {
        source: raw.source.clone(),
        target,
        relation: Relation::Calls,
        confidence: Confidence::Extracted,
    })
}

/// The top-level declarations of `name` in `file`, of the given kinds.
fn top_level<'a>(idx: &Indexes<'a>, file: &str, name: &str, kinds: &[Kind]) -> Vec<NodeRef<'a>> {
    let found = idx
        .per_file_name
        .get(file)
        .and_then(|names| names.get(name));
    let is_top = |n: &&NodeRef| {
        let scope = n.id.strip_prefix(file).and_then(|s| s.strip_prefix('#'));
        let rest = scope.and_then(|s| s.strip_prefix(name));
        rest.is_some_and(|r| r.is_empty() || r.starts_with('~')) && kinds.contains(&n.kind)
    };
    found
        .into_iter()
        .flatten()
        .filter(is_top)
        .copied()
        .collect()
}

/// A name that a file exports with no function of that name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LocalExport<'a> {
    /// The export gives this top-level name of the file.
    Name(&'a str),
    /// The export passes on an import: its file, and the name in it.
    Import(Option<String>, &'a str),
    /// A value that no declaration here names.
    Unknown,
}

/// The repo file that `specifier` names from the file `from`.
fn module_file(
    node_ids: &HashSet<&str>,
    ts: Option<&TsModules>,
    from: &str,
    specifier: &str,
) -> Option<String> {
    if specifier.starts_with('.') {
        let id = resolve_import(node_ids, from, specifier);
        return node_ids.contains(id.as_str()).then_some(id);
    }
    ts?.resolve(from, specifier, &|path| probe_file(node_ids, path))
}

/// Runs [`module_file`] one time for each folder and package name.
fn import_file(idx: &Indexes, from: &str, specifier: &str) -> Option<String> {
    if specifier.starts_with('.') {
        return module_file(&idx.node_ids, idx.ts, from, specifier);
    }
    let folder = from.rsplit_once('/').map_or("", |(dir, _)| dir);
    let key = (folder.to_string(), specifier.to_string());
    if let Some(found) = idx.modules.borrow().get(&key) {
        return found.clone();
    }
    let found = module_file(&idx.node_ids, idx.ts, from, specifier);
    idx.modules.borrow_mut().insert(key, found.clone());
    found
}

/// The repo file at `path`, which can lack its extension or name a folder.
pub(crate) fn probe_file(node_ids: &HashSet<&str>, path: &str) -> Option<String> {
    let id = resolve_import(node_ids, "", &format!("./{path}"));
    node_ids.contains(id.as_str()).then_some(id)
}

/// What an import specifier gives for one export name.
enum ImportTarget {
    /// Exactly one exported function: the call is exact.
    One(String),
    /// The specifier names a repo file with no matching export.
    Zero,
    /// Anything else: no repo file, or two or more matches.
    Other,
}

/// The longest re-export chain a walk follows.
const MAX_WALK_DEPTH: u32 = 8;

/// The most `lookup` calls one walk makes.
const MAX_WALK_LOOKUPS: u32 = 256;

/// What `lookup` finds for one export name in one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// Exactly one exported function, by id.
    One(String),
    /// The name is an `export * as ns` namespace of this file id.
    Ns(String),
    /// The name is absent, or a cycle re-entered it.
    Zero,
    /// Two or more exported functions in the defining file.
    Many,
    /// The walk cannot decide: a limit, an unresolved link, a star
    /// conflict, or a non-function export of the name. A nested `Stop`
    /// aborts the whole walk, so no other star wins by default.
    Stop,
}

/// The state one walk shares: the `(file, name)` pairs it visited, as the ES
/// `resolveSet` does, and its lookup count.
#[derive(Default)]
struct Walk {
    seen: HashSet<(String, String)>,
    lookups: u32,
}

/// Runs [`lookup`] one time for each name of a file. A large `export *` file
/// gives the same walk to each use of its names.
fn find_export(idx: &Indexes, file: &str, export: &str, kinds: &[Kind]) -> Lookup {
    let classes = kinds.contains(&Kind::Class);
    let key = (file.to_string(), export.to_string(), classes);
    if let Some(found) = idx.walks.borrow().get(&key) {
        return found.clone();
    }
    let found = lookup(idx, file, export, kinds, 0, &mut Walk::default());
    idx.walks.borrow_mut().insert(key, found.clone());
    found
}

/// Finds the export `export` (the string `default` means the default export)
/// of the repo file `file`: its own function, else a re-export record.
/// `kinds` are the kinds that count.
fn lookup(
    idx: &Indexes,
    file: &str,
    export: &str,
    kinds: &[Kind],
    depth: u32,
    walk: &mut Walk,
) -> Lookup {
    walk.lookups += 1;
    if depth > MAX_WALK_DEPTH || walk.lookups > MAX_WALK_LOOKUPS {
        return Lookup::Stop;
    }
    if !walk.seen.insert((file.to_string(), export.to_string())) {
        return Lookup::Zero;
    }
    // A file with no definition has no entry: it still gives `Zero`.
    let empty = HashMap::new();
    let names = idx.per_file_name.get(file).unwrap_or(&empty);
    let is_target = |n: &&NodeRef| {
        kinds.contains(&n.kind)
            && if export == "default" {
                idx.default_exports.contains(n.id.as_str())
            } else {
                idx.direct_exports.contains(n.id.as_str())
            }
    };
    let mut candidates: Vec<&NodeRef> = if export == "default" {
        names.values().flatten().filter(is_target).collect()
    } else {
        names
            .get(export)
            .map(|v| v.iter().filter(is_target).collect())
            .unwrap_or_default()
    };
    match candidates.len() {
        0 => {}
        1 => return Lookup::One(candidates.remove(0).id.clone()),
        _ => return Lookup::Many,
    }
    // A local non-function export of the name beats every star below it,
    // and a parent star must not pick another star over it.
    let local = idx.local_exports.get(file).and_then(|m| m.get(export));
    match local {
        Some(LocalExport::Name(name)) => {
            return match top_level(idx, file, name, kinds)[..] {
                [] => Lookup::Stop,
                [one] => Lookup::One(one.id.clone()),
                _ => Lookup::Many,
            }
        }
        Some(LocalExport::Import(Some(target), "*")) => return Lookup::Ns(target.clone()),
        Some(LocalExport::Import(Some(target), name)) => {
            return match lookup(idx, target, name, kinds, depth + 1, walk) {
                Lookup::Zero => Lookup::Stop,
                found => found,
            }
        }
        Some(_) => return Lookup::Stop,
        None => {}
    }
    let exported_node = names.get(export).is_some_and(|v| {
        v.iter()
            .any(|n| !kinds.contains(&n.kind) && idx.direct_exports.contains(n.id.as_str()))
    });
    if exported_node {
        return Lookup::Stop;
    }
    let records = idx.reexports.get(file).map(Vec::as_slice).unwrap_or(&[]);
    for (record, target) in records {
        match record {
            ReExport::Named {
                export: out,
                imported,
            } if out == export => {
                let Some(target) = target else {
                    return Lookup::Stop;
                };
                // The explicit export claims the name, so an absent name
                // in the target must not let a star win.
                return match lookup(idx, target, imported, kinds, depth + 1, walk) {
                    Lookup::Zero => Lookup::Stop,
                    found => found,
                };
            }
            ReExport::StarAs { export: out } if out == export => {
                return match target {
                    Some(target) => Lookup::Ns(target.clone()),
                    None => Lookup::Stop,
                };
            }
            _ => {}
        }
    }
    if export == "default" {
        return Lookup::Zero;
    }
    let mut hits: Vec<Lookup> = Vec::new();
    let mut unknown = false;
    for (_, target) in records
        .iter()
        .filter(|(record, _)| matches!(record, ReExport::Star))
    {
        let Some(target) = target else {
            unknown = true;
            continue;
        };
        match lookup(idx, target, export, kinds, depth + 1, walk) {
            Lookup::Stop => return Lookup::Stop,
            Lookup::Zero => {}
            hit => {
                let same = matches!(hit, Lookup::One(_) | Lookup::Ns(_)) && hits.contains(&hit);
                if !same {
                    hits.push(hit);
                }
            }
        }
    }
    // An unresolved star may export the name, so no hit is safe.
    if unknown || hits.len() > 1 {
        return Lookup::Stop;
    }
    hits.pop().unwrap_or(Lookup::Zero)
}

/// The export indexes of one graph, for the rename plan. It wraps
/// [`build_indexes`] and exposes the barrel walk and the import resolver.
pub(crate) struct ExportIndex<'a> {
    idx: Indexes<'a>,
}

impl<'a> ExportIndex<'a> {
    /// Builds the indexes over `nodes` and `raw`.
    pub(crate) fn new(nodes: &'a [Node], raw: &'a [RawEdge]) -> Self {
        Self {
            idx: build_indexes(nodes, raw, None),
        }
    }

    /// Finds the export `export` of the repo file `file`, through any barrel.
    pub(crate) fn lookup(&self, file: &str, export: &str) -> Lookup {
        let kinds = [Kind::Function];
        lookup(&self.idx, file, export, &kinds, 0, &mut Walk::default())
    }

    /// The repo file id that the relative `specifier` names from `from_path`,
    /// or `None` for a bare specifier or a path with no repo file.
    pub(crate) fn resolve_import(&self, from_path: &str, specifier: &str) -> Option<String> {
        if !specifier.starts_with('.') {
            return None;
        }
        let id = resolve_import(&self.idx.node_ids, from_path, specifier);
        self.idx.node_ids.contains(id.as_str()).then_some(id)
    }
}

/// The exported function `export` (the string `default` means the default
/// export) that the `specifier` names, through any barrel. Only a
/// single match is exact; the caller keeps the name-matched path for `Other`.
fn exact_import_target(
    raw: &RawEdge,
    export: &str,
    specifier: &str,
    kinds: &[Kind],
    idx: &Indexes,
) -> ImportTarget {
    let Some(file_id) = import_file(idx, &raw.file, specifier) else {
        return ImportTarget::Other;
    };
    match find_export(idx, &file_id, export, kinds) {
        Lookup::One(id) => ImportTarget::One(id),
        Lookup::Many => ImportTarget::Other,
        // `export default trace(..)(run)`: the value can still be `run`, so
        // the name can give a guess.
        Lookup::Stop
            if !specifier.starts_with('.')
                && export == "default"
                && idx
                    .local_exports
                    .get(file_id.as_str())
                    .is_some_and(|m| m.get(export) == Some(&LocalExport::Unknown)) =>
        {
            ImportTarget::Other
        }
        Lookup::Ns(_) | Lookup::Zero | Lookup::Stop => ImportTarget::Zero,
    }
}

/// The function id that an `r.name()` call reaches when `r` is a named
/// import of a `export * as r` namespace. The first lookup must give the
/// namespace. The second lookup starts with a fresh depth and a fresh
/// `seen`.
fn ns_export_target(
    raw: &RawEdge,
    name: &str,
    specifier: &str,
    kinds: &[Kind],
    idx: &Indexes,
) -> Option<String> {
    let barrel = import_file(idx, &raw.file, specifier)?;
    let export = raw.import_name.as_deref()?;
    let Lookup::Ns(file) = find_export(idx, &barrel, export, kinds) else {
        return None;
    };
    match find_export(idx, &file, name, kinds) {
        Lookup::One(id) => Some(id),
        _ => None,
    }
}

/// Node's built-in modules, bare names. A `node:` specifier also counts.
const NODE_BUILTINS: &[&str] = &[
    "assert",
    "assert/strict",
    "async_hooks",
    "buffer",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "dns/promises",
    "domain",
    "events",
    "fs",
    "fs/promises",
    "http",
    "http2",
    "https",
    "inspector",
    "inspector/promises",
    "module",
    "net",
    "os",
    "path",
    "path/posix",
    "path/win32",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "readline/promises",
    "repl",
    "stream",
    "stream/consumers",
    "stream/promises",
    "stream/web",
    "string_decoder",
    "sys",
    "timers",
    "timers/promises",
    "tls",
    "trace_events",
    "tty",
    "url",
    "util",
    "util/types",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "zlib",
];

/// Reports whether `specifier` names a Node built-in module.
fn is_node_builtin(specifier: &str) -> bool {
    specifier.starts_with("node:") || NODE_BUILTINS.contains(&specifier)
}

/// The kind set a bare call resolves against, by the calling file's
/// grammar: a `.java` file widens to every type-shaped kind, because a
/// bare Java call is a same-name constructor, never a free function
///. Every other known grammar keeps `function`.
/// An explicit `raw.kinds` (R only) overrides this in `resolve_calls`.
fn bare_kinds(file: &str) -> Vec<Kind> {
    if is_java_file(file) {
        vec![Kind::Class, Kind::Struct, Kind::Enum, Kind::Interface]
    } else {
        vec![Kind::Function]
    }
}

/// Resolves an `extends` or `implements` raw edge. An unresolved base
/// keeps the raw name as target, with `Inferred` confidence.
fn resolve_heritage(
    raw: &RawEdge,
    relation: Relation,
    kinds: &[Kind],
    idx: &Indexes,
) -> Option<Edge> {
    let name = raw.name.as_deref()?;
    match resolve_name(&raw.file, name, kinds, idx) {
        Some((target, confidence)) => Some(Edge {
            source: raw.source.clone(),
            target,
            relation,
            confidence,
        }),
        None => Some(Edge {
            source: raw.source.clone(),
            target: name.to_string(),
            relation,
            confidence: Confidence::Inferred,
        }),
    }
}

/// Resolves a `references` raw edge. With a specifier (an import-bound
/// name), the specifier resolves to a file id, then the candidates of
/// that name in that file with no kind filter give the target. With no
/// specifier (generic origin), `raw.kinds`
/// names the candidate kind set and [`resolve_name`] finds the target,
/// same-file first, else repo-wide unique. Either path drops a self-loop.
fn resolve_reference(raw: &RawEdge, idx: &Indexes, go_modules: &[GoModule]) -> Option<Edge> {
    let name = raw.name.as_deref()?;
    let (target, confidence) = if let Some(specifier) = raw.specifier.as_deref() {
        let file_id = resolve_import_dispatch(idx, go_modules, &raw.file, specifier);
        if !idx.node_ids.contains(file_id.as_str()) {
            return None;
        }
        let candidates = idx.per_file_name.get(file_id.as_str())?.get(name)?;
        if candidates.len() != 1 {
            return None;
        }
        (candidates[0].id.clone(), Confidence::Extracted)
    } else {
        let kinds = raw.kinds.as_deref()?;
        resolve_name(&raw.file, name, kinds, idx)?
    };
    if raw.source == target {
        return None;
    }
    Some(Edge {
        source: raw.source.clone(),
        target,
        relation: Relation::References,
        confidence,
    })
}

/// `resolveName`: a same-file unique match by kind is `Extracted`; a
/// repo-wide unique reachable match by kind is `Inferred`; else `None`.
fn resolve_name(
    file: &str,
    name: &str,
    kinds: &[Kind],
    idx: &Indexes,
) -> Option<(String, Confidence)> {
    let same_file: Vec<&NodeRef> = idx
        .per_file_name
        .get(file)
        .and_then(|m| m.get(name))
        .map(|v| v.iter().filter(|n| kinds.contains(&n.kind)).collect())
        .unwrap_or_default();
    if same_file.len() == 1 {
        return Some((same_file[0].id.clone(), Confidence::Extracted));
    }
    if !same_file.is_empty() {
        return None;
    }

    let repo_wide: Vec<&NodeRef> = idx
        .global_name
        .get(name)
        .map(|v| {
            v.iter()
                .filter(|n| kinds.contains(&n.kind) && reachable(file, &n.path))
                .collect()
        })
        .unwrap_or_default();
    if repo_wide.len() == 1 {
        return Some((repo_wide[0].id.clone(), Confidence::Inferred));
    }
    None
}

/// `resolveTypedMember`: a breadth-first climb up `classParents`, depth 0
/// to 3 inclusive, cycle-guarded by a visited set.
fn resolve_typed_member(
    file: &str,
    recv_type: &str,
    name: &str,
    arg_count: Option<u32>,
    idx: &Indexes,
) -> Option<(String, Confidence)> {
    let mut frontier = vec![recv_type.to_string()];
    let mut visited: HashSet<String> = HashSet::new();
    for _depth in 0..=3 {
        let mut next_frontier = Vec::new();
        for ty in &frontier {
            if !visited.insert(ty.clone()) {
                continue;
            }
            let key = format!("{ty}.{name}");
            let candidates: Vec<&NodeRef> = idx
                .owner_method
                .get(&key)
                .map(|v| v.iter().filter(|n| reachable(file, &n.path)).collect())
                .unwrap_or_default();
            let candidates = narrow_by_arity(candidates, arg_count);
            if candidates.len() == 1 {
                let confidence = if candidates[0].path == file {
                    Confidence::Extracted
                } else {
                    Confidence::Inferred
                };
                return Some((candidates[0].id.clone(), confidence));
            }
            // Swift, Kotlin and C#: 2+ candidates surviving arity narrowing
            // are always ambiguous. A tie-break pick is a guess, so there is
            // no same-file fallback.
            if is_no_tiebreak_file(file) && candidates.len() >= 2 {
                return None;
            }
            if !candidates.is_empty() {
                if let Some(same_file) = candidates.iter().find(|n| n.path == file) {
                    return Some((same_file.id.clone(), Confidence::Extracted));
                }
                return None;
            }
            if let Some(hit) = resolve_trait_member(file, ty, name, idx) {
                return Some(hit);
            }
            if let Some(parents) = idx.class_parents.get(ty) {
                next_frontier.extend(parents.iter().cloned());
            }
        }
        if next_frontier.is_empty() {
            break;
        }
        frontier = next_frontier;
    }
    None
}

/// `narrowByArity`: a no-op when `arg_count` is absent or fewer than two
/// candidates remain. A candidate with no `arity` is always kept. A
/// variadic candidate fits when `arg_count >= arity - 1`; a fixed-arity
/// candidate fits only an exact match. An empty result returns the
/// original set unchanged.
fn narrow_by_arity<'a>(
    candidates: Vec<&'a NodeRef<'a>>,
    arg_count: Option<u32>,
) -> Vec<&'a NodeRef<'a>> {
    let Some(arg_count) = arg_count else {
        return candidates;
    };
    if candidates.len() < 2 {
        return candidates;
    }
    let narrowed: Vec<&NodeRef> = candidates
        .iter()
        .copied()
        .filter(|c| match c.arity {
            None => true,
            Some(arity) => {
                if c.variadic == Some(true) {
                    arg_count >= arity.saturating_sub(1)
                } else {
                    arity == arg_count
                }
            }
        })
        .collect();
    if narrowed.is_empty() {
        candidates
    } else {
        narrowed
    }
}

/// `resolveTraitMember`: a PHP class's own traits (`classTraits`, built
/// from `implements` raw edges) each get one direct `owner_method`
/// lookup, no further climb, before `resolve_typed_member` climbs to a
/// parent class.
fn resolve_trait_member(
    file: &str,
    class_name: &str,
    name: &str,
    idx: &Indexes,
) -> Option<(String, Confidence)> {
    let traits = idx.class_traits.get(class_name)?;
    for trait_name in traits {
        let key = format!("{trait_name}.{name}");
        let candidates: Vec<&NodeRef> = idx
            .owner_method
            .get(&key)
            .map(|v| v.iter().filter(|n| reachable(file, &n.path)).collect())
            .unwrap_or_default();
        if candidates.len() == 1 {
            let confidence = if candidates[0].path == file {
                Confidence::Extracted
            } else {
                Confidence::Inferred
            };
            return Some((candidates[0].id.clone(), confidence));
        }
    }
    None
}

/// `reachable`: two grammars filter each other only inside a known
/// family; `[typescript, tsx]` is one family, `[java, kotlin, scala,
/// clojure]` is one family, `[c, cpp]` is one family. Every other
/// recognized grammar is its own singleton family: a Go file cannot
/// reach a Swift name, and a Swift file cannot reach an R name, even
/// though nothing groups Go, Swift, or R with anything else. An
/// unrecognized path (`lang_for_path` finds no grammar at all) never
/// filters: absence of data is not evidence of a mismatch.
fn reachable(from_path: &str, to_path: &str) -> bool {
    match (family(from_path), family(to_path)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The resolution family of a file path's grammar: the grouped family
/// name for `[typescript, tsx]`, `[java, kotlin, scala, clojure]`, and
/// `[c, cpp]`; the grammar's own name otherwise; `None` only when no
/// grammar recognizes the path at all.
/// A breadth-tier path (`generic_lang_of`) is its own singleton family
/// too, so a Ruby name and a Lua name never cross-reach, even though
/// neither is a depth-tier grammar.
fn family(path: &str) -> Option<&'static str> {
    file_info(path).family
}

/// What the link learns once about one file path.
#[derive(Clone, Copy)]
struct FileInfo {
    /// The depth-tier grammar of `lang_for_path`.
    grammar: Option<&'static str>,
    /// The resolution family (see [`family`]).
    family: Option<&'static str>,
}

/// The most paths the language memo holds before it starts again.
const INFO_MEMO_MAX: usize = 200_000;

thread_local! {
    /// `lang_for_path` and `generic_lang_of` cost a lower-cased copy and a
    /// table scan. The link asks about the same file for every edge, so the
    /// answer is kept per path. The answer depends on the path only.
    static INFO_MEMO: std::cell::RefCell<HashMap<String, FileInfo>> =
        std::cell::RefCell::new(HashMap::new());
}

/// The language facts of one path, computed once and reused.
fn file_info(path: &str) -> FileInfo {
    INFO_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if let Some(info) = memo.get(path) {
            return *info;
        }
        let grammar = lang_for_path(Path::new(path)).map(|lang| lang.grammar);
        let family = grammar
            .or_else(|| generic_lang_of(path).map(|lang| lang.name))
            .map(|g| match g {
                "typescript" | "tsx" => "typescript",
                "java" | "kotlin" | "scala" | "clojure" => "java",
                "c" | "cpp" => "c",
                other => other,
            });
        if memo.len() >= INFO_MEMO_MAX {
            memo.clear();
        }
        let info = FileInfo { grammar, family };
        memo.insert(path.to_string(), info);
        info
    })
}

fn is_ts_file(path: &str) -> bool {
    family(path) == Some("typescript") || crate::container::container_lang_of(path).is_some()
}

/// Reports whether `path`'s grammar is Python.
fn is_python_file(path: &str) -> bool {
    file_info(path).grammar == Some("python")
}

/// Reports whether `path`'s grammar is Go.
fn is_go_file(path: &str) -> bool {
    file_info(path).grammar == Some("go")
}

/// Reports whether `path`'s grammar is C#.
fn is_csharp_file(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("cs"))
}

/// Reports whether `path`'s grammar is Java.
fn is_java_file(path: &str) -> bool {
    file_info(path).grammar == Some("java")
}

/// Reports whether `path`'s grammar is Kotlin.
fn is_kotlin_file(path: &str) -> bool {
    file_info(path).grammar == Some("kotlin")
}

/// Reports whether `path`'s grammar is PHP.
fn is_php_file(path: &str) -> bool {
    file_info(path).grammar == Some("php")
}

/// Reports whether `path`'s grammar is Swift.
fn is_swift_file(path: &str) -> bool {
    file_info(path).grammar == Some("swift")
}

/// Reports whether `path` is Swift, Kotlin or C#. These languages never
/// pick a same-file candidate when 2 or more candidates remain.
fn is_no_tiebreak_file(path: &str) -> bool {
    matches!(file_info(path).grammar, Some("swift" | "kotlin"))
        || generic_lang_of(path).is_some_and(|l| l.name == "c_sharp")
}

/// `resolveImport`: a bare specifier stays raw; a dot-leading specifier
/// joins against the importing file's directory, strips one known
/// extension, then probes the path, `+ext`, and `/index+ext`. The first
/// existing node id wins; else the raw specifier stays.
fn resolve_import(node_ids: &HashSet<&str>, from_path: &str, specifier: &str) -> String {
    if !specifier.starts_with('.') {
        return specifier.to_string();
    }
    let joined = join_normalized(from_path, specifier);
    let stripped = strip_known_ext(&joined);

    if node_ids.contains(stripped.as_str()) {
        return stripped;
    }
    for ext in EXTS {
        let candidate = format!("{stripped}{ext}");
        if node_ids.contains(candidate.as_str()) {
            return candidate;
        }
    }
    for ext in EXTS {
        let candidate = format!("{stripped}/index{ext}");
        if node_ids.contains(candidate.as_str()) {
            return candidate;
        }
    }
    specifier.to_string()
}

/// Joins `from_path`'s directory with `specifier`, then normalizes `.`
/// and `..` segments. A segment such as `.rel` is not special; it joins
/// literally.
fn join_normalized(from_path: &str, specifier: &str) -> String {
    let dir = Path::new(from_path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let joined = if dir.is_empty() {
        specifier.to_string()
    } else {
        format!("{dir}/{specifier}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Strips one known extension from `path`, if it ends with one.
fn strip_known_ext(path: &str) -> String {
    for ext in EXTS {
        if let Some(stripped) = path.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    path.to_string()
}

/// Joins two posix directory strings (either may be empty for the repo
/// root), then normalizes `.` and `..` segments.
fn join_dirs(a: &str, b: &str) -> String {
    let joined = match (a.is_empty(), b.is_empty()) {
        (true, true) => String::new(),
        (true, false) => b.to_string(),
        (false, true) => a.to_string(),
        (false, false) => format!("{a}/{b}"),
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// `resolveGoImport`: a Go import package path resolves to the in-repo
/// directory of the module whose path is its longest-matching prefix,
/// then to a deterministic (lowest-sorted) `.go` file node in that
/// directory. Stdlib, third-party, or a directory with no claimed `.go`
/// file stays the raw package path.
fn resolve_go_import(
    spec: &str,
    modules: &[GoModule],
    files_by_dir: &HashMap<String, Vec<String>>,
) -> String {
    let mut best: Option<(&GoModule, String)> = None;
    for module in modules {
        let subpath = if spec == module.module {
            Some(String::new())
        } else {
            spec.strip_prefix(&format!("{}/", module.module))
                .map(|rest| rest.to_string())
        };
        let Some(subpath) = subpath else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(m, _)| module.module.len() > m.module.len())
        {
            best = Some((module, subpath));
        }
    }
    let Some((module, subpath)) = best else {
        return spec.to_string();
    };
    let dir = join_dirs(&module.dir, &subpath);
    let Some(files) = files_by_dir.get(&dir) else {
        return spec.to_string();
    };
    if files.is_empty() {
        return spec.to_string();
    }
    let mut sorted = files.clone();
    sorted.sort();
    sorted.remove(0)
}

/// `resolveJavaImport`: a fully-qualified Java type name resolves to the
/// in-repo file whose path-suffix uniquely matches it; `import static
/// a.b.C.member` retries as the enclosing type `a.b.C` on a miss. A
/// wildcard, an ambiguous suffix, or a JDK/third-party type stays the raw
/// specifier.
fn resolve_java_import(spec: &str, files_by_suffix: &HashMap<String, Vec<String>>) -> String {
    let hit = |fqn: &str| -> Option<String> {
        let suffix = format!("{}.java", fqn.replace('.', "/"));
        let files = files_by_suffix.get(&suffix)?;
        (files.len() == 1).then(|| files[0].clone())
    };
    if let Some(direct) = hit(spec) {
        return direct;
    }
    if let Some(dot) = spec.rfind('.') {
        if dot > 0 {
            if let Some(enclosing) = hit(&spec[..dot]) {
                return enclosing;
            }
        }
    }
    spec.to_string()
}

/// `resolveCInclude`: a `#include "path"` resolves relative to the
/// including file first (certain), else by a unique path-suffix match,
/// which covers a header reached through an `-I` include directory. A
/// system header, an ambiguous suffix, or a miss stays the raw path.
fn resolve_c_include(
    spec: &str,
    file: &str,
    node_ids: &HashSet<&str>,
    files_by_suffix: &HashMap<String, Vec<String>>,
) -> String {
    let rel_join = join_normalized(file, spec);
    if node_ids.contains(rel_join.as_str()) {
        return rel_join;
    }
    let trimmed = spec
        .strip_prefix("./")
        .or_else(|| spec.strip_prefix('/'))
        .unwrap_or(spec);
    if let Some(hits) = files_by_suffix.get(trimmed) {
        if hits.len() == 1 {
            return hits[0].clone();
        }
    }
    spec.to_string()
}

/// `resolvePhpUse`: a PHP `use App\Models\User` resolves to the in-repo
/// class file whose path-suffix is the longest namespace tail that
/// uniquely names one file (`App/Models/User.php`, then
/// `Models/User.php`, then `User.php`). An ambiguous tail at any level, or
/// a vendor/out-of-repo class, stays the raw name.
fn resolve_php_use(fqn: &str, files_by_suffix: &HashMap<String, Vec<String>>) -> String {
    let parts: Vec<&str> = fqn.split('\\').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return fqn.to_string();
    }
    for i in 0..parts.len() {
        let suffix = format!("{}.php", parts[i..].join("/"));
        let Some(hits) = files_by_suffix.get(&suffix) else {
            continue;
        };
        if hits.len() == 1 {
            return hits[0].clone();
        }
        if hits.len() > 1 {
            break; // ambiguous at the most specific level — do not guess
        }
    }
    fqn.to_string()
}

/// `resolveRustUse`: a `crate`-relative module path (`crate/a/b`, from
/// `use crate::a::b::Item`) resolves to `<crate root>/a/b.rs` or
/// `.../a/b/mod.rs`, where the crate root is the longest `lib.rs`/`main.rs`
/// directory that contains the importing file. No owning crate root, no
/// module match, or an ambiguous level keeps the `crate::...` string.
fn resolve_rust_use(
    spec: &str,
    file: &str,
    node_ids: &HashSet<&str>,
    crate_roots: &[String],
) -> String {
    let full = spec
        .strip_prefix("crate")
        .map_or(spec, |rest| rest.strip_prefix('/').unwrap_or(rest));
    let as_crate_string = |full: &str| -> String {
        if full.is_empty() {
            "crate".to_string()
        } else {
            format!("crate::{}", full.replace('/', "::"))
        }
    };

    let mut owning: Vec<&String> = crate_roots
        .iter()
        .filter(|root| {
            root.is_empty() || file == root.as_str() || file.starts_with(&format!("{root}/"))
        })
        .collect();
    owning.sort_by_key(|a| std::cmp::Reverse(a.len()));
    let Some(root) = owning.first() else {
        return as_crate_string(full);
    };

    let segs: Vec<&str> = if full.is_empty() {
        Vec::new()
    } else {
        full.split('/').collect()
    };
    let hits_for = |rels: &[String]| -> HashSet<String> {
        rels.iter()
            .map(|rel| join_dirs(root, rel))
            .filter(|cand| node_ids.contains(cand.as_str()))
            .collect()
    };
    for k in (1..=segs.len()).rev() {
        let mod_path = segs[..k].join("/");
        let hits = hits_for(&[format!("{mod_path}.rs"), format!("{mod_path}/mod.rs")]);
        if hits.len() == 1 {
            return hits.into_iter().next().unwrap();
        }
        if hits.len() > 1 {
            break; // ambiguous at this level — do not guess
        }
    }
    if segs.len() <= 1 {
        let hits = hits_for(&["lib.rs".to_string(), "main.rs".to_string()]);
        if hits.len() == 1 {
            return hits.into_iter().next().unwrap();
        }
    }
    as_crate_string(full)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sieve_core::{span, Origin, SummaryState};

    fn node(id: &str, name: &str, kind: Kind, path: &str, owner: Option<&str>) -> Node {
        Node {
            id: id.to_string(),
            name: name.to_string(),
            kind,
            path: path.to_string(),
            span: span(1, 2),
            signature: None,
            exported: true,
            origin: Origin::Ast,
            body_hash: "0".repeat(64),
            chars: None,
            body_text: None,
            summary_state: SummaryState::Pending,
            summary: None,
            crux: None,
            owner: owner.map(str::to_string),
            arity: None,
            variadic: None,
        }
    }

    fn call_edge(source: &str, file: &str, name: &str) -> RawEdge {
        RawEdge {
            source: source.to_string(),
            relation: Relation::Calls,
            file: file.to_string(),
            target_id: None,
            specifier: None,
            name: Some(name.to_string()),
            via_member: false,
            recv_type: None,
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }
    }

    #[test]
    fn two_same_file_candidates_drop_the_call_edge() {
        let nodes = vec![
            node("a.ts#f", "f", Kind::Function, "a.ts", None),
            node("a.ts#f~2", "f", Kind::Function, "a.ts", None),
        ];
        let raw = vec![call_edge("a.ts#caller", "a.ts", "f")];
        assert!(resolve_edges(&nodes, &raw).is_empty());
    }

    #[test]
    fn repo_wide_unique_gives_inferred() {
        let nodes = vec![node("b.ts#f", "f", Kind::Function, "b.ts", None)];
        let raw = vec![call_edge("a.ts#caller", "a.ts", "f")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].confidence, Confidence::Inferred);
        assert_eq!(edges[0].target, "b.ts#f");
    }

    #[test]
    fn python_class_retry_resolves_a_class_call_as_inferred() {
        let nodes = vec![node("a.py#Box", "Box", Kind::Class, "a.py", None)];
        let raw = vec![call_edge("a.py#caller", "a.py", "Box")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, "a.py#Box");
        assert_eq!(edges[0].confidence, Confidence::Inferred);
    }

    #[test]
    fn owner_method_index_ignores_a_non_method_node_with_a_dotted_id() {
        // A nested function's id looks like `Box.helper`, the same shape
        // `owner_of`'s id fallback reads for a method. `owner_method` must
        // still skip it, because it is not a method.
        let nodes = vec![node(
            "a.ts#Box.helper",
            "helper",
            Kind::Function,
            "a.ts",
            None,
        )];
        let raw = vec![RawEdge {
            source: "a.ts#caller".to_string(),
            relation: Relation::Calls,
            file: "a.ts".to_string(),
            target_id: None,
            specifier: None,
            name: Some("helper".to_string()),
            via_member: true,
            recv_type: Some("Box".to_string()),
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }];
        assert!(resolve_edges(&nodes, &raw).is_empty());
    }

    #[test]
    fn a_member_call_with_no_recv_type_drops() {
        let nodes = vec![node(
            "a.ts#Box.run",
            "run",
            Kind::Method,
            "a.ts",
            Some("Box"),
        )];
        let raw = vec![RawEdge {
            source: "a.ts#caller".to_string(),
            relation: Relation::Calls,
            file: "a.ts".to_string(),
            target_id: None,
            specifier: None,
            name: Some("run".to_string()),
            via_member: true,
            recv_type: None,
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }];
        assert!(resolve_edges(&nodes, &raw).is_empty());
    }

    #[test]
    fn depth_three_climb_finds_a_method_and_depth_four_does_not() {
        let mut nodes = vec![node("a.ts#T0.m", "m", Kind::Method, "a.ts", Some("T0"))];
        let mut raw = vec![RawEdge {
            source: "a.ts#caller".to_string(),
            relation: Relation::Calls,
            file: "a.ts".to_string(),
            target_id: None,
            specifier: None,
            name: Some("m".to_string()),
            via_member: true,
            recv_type: Some("T3".to_string()),
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }];
        for i in (0..3).rev() {
            raw.push(RawEdge {
                source: format!("a.ts#T{}", i + 1),
                relation: Relation::Extends,
                file: "a.ts".to_string(),
                target_id: None,
                specifier: None,
                name: Some(format!("T{i}")),
                via_member: false,
                recv_type: None,
                arg_count: None,
                kinds: None,
                implicit_self: false,
                direct_export: false,
                import_name: None,
                default_export: false,
                reexport: None,
                ns_export: false,
                by_value: false,
                rust: None,
                py: None,
                go: None,
                java: None,
                cs: None,
                kt: None,
            });
        }
        for i in 1..=3 {
            nodes.push(node(
                &format!("a.ts#T{i}"),
                &format!("T{i}"),
                Kind::Class,
                "a.ts",
                None,
            ));
        }
        let edges = resolve_edges(&nodes, &raw);
        let call = edges
            .iter()
            .find(|e| e.relation == Relation::Calls)
            .expect("depth-3 climb should find the method");
        assert_eq!(call.target, "a.ts#T0.m");

        // Depth 4: T4 -> T3 -> T2 -> T1 -> T0, the method sits one level too far.
        raw.push(RawEdge {
            source: "a.ts#T4".to_string(),
            relation: Relation::Extends,
            file: "a.ts".to_string(),
            target_id: None,
            specifier: None,
            name: Some("T3".to_string()),
            via_member: false,
            recv_type: None,
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        });
        nodes.push(node("a.ts#T4", "T4", Kind::Class, "a.ts", None));
        raw[0].recv_type = Some("T4".to_string());
        let edges = resolve_edges(&nodes, &raw);
        assert!(!edges.iter().any(|e| e.relation == Relation::Calls));
    }

    #[test]
    fn two_candidates_at_one_level_with_none_same_file_stop_the_climb() {
        let nodes = vec![
            node("a.ts#T0.m", "m", Kind::Method, "a.ts", Some("T0")),
            node("b.ts#T0.m", "m", Kind::Method, "b.ts", Some("T0")),
        ];
        let raw = vec![RawEdge {
            source: "c.ts#caller".to_string(),
            relation: Relation::Calls,
            file: "c.ts".to_string(),
            target_id: None,
            specifier: None,
            name: Some("m".to_string()),
            via_member: true,
            recv_type: Some("T0".to_string()),
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }];
        assert!(resolve_edges(&nodes, &raw).is_empty());
    }

    fn member_call(file: &str) -> RawEdge {
        RawEdge {
            via_member: true,
            recv_type: Some("T".to_string()),
            ..call_edge(&format!("{file}#caller"), file, "m")
        }
    }

    #[test]
    fn kotlin_and_csharp_ties_are_not_extracted_and_unique_stays_inferred() {
        for file in ["a.kt", "a.kts", "a.cs", "A.KT", "A.CS"] {
            // Only the Kotlin and C# proofs give Extracted, so a unique
            // typed member call stays Inferred.
            let want = Confidence::Inferred;
            let two = vec![
                node(&format!("{file}#T.m"), "m", Kind::Method, file, Some("T")),
                node(&format!("{file}#T.m~2"), "m", Kind::Method, file, Some("T")),
            ];
            assert!(resolve_edges(&two, &[member_call(file)]).is_empty());
            let one = &two[..1];
            let edges = resolve_edges(one, &[member_call(file)]);
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].confidence, want);
        }
    }

    #[test]
    fn dedupe_keeps_one_edge_and_the_exact_confidence() {
        let nodes = vec![node("a.ts#f", "f", Kind::Function, "a.ts", None)];
        let guess = call_edge("a.ts#caller", "a.ts", "f");
        let mut exact = guess.clone();
        exact.target_id = Some("a.ts#f".to_string());
        for raw in [[guess.clone(), exact.clone()], [exact, guess]] {
            let edges = resolve_edges(&nodes, &raw);
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].confidence, Confidence::Extracted);
        }
    }

    #[test]
    fn relative_import_probes_dot_ts_then_index_dot_ts() {
        let nodes = [node(
            "src/util.ts",
            "util.ts",
            Kind::File,
            "src/util.ts",
            None,
        )];
        let node_ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            resolve_import(&node_ids, "src/app.ts", "./util"),
            "src/util.ts"
        );

        let nodes = [node(
            "src/util/index.ts",
            "index.ts",
            Kind::File,
            "src/util/index.ts",
            None,
        )];
        let node_ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(
            resolve_import(&node_ids, "src/app.ts", "./util"),
            "src/util/index.ts"
        );
    }

    fn java_method_node(id: &str, name: &str, owner: &str, arity: u32, variadic: bool) -> Node {
        let mut n = node(id, name, Kind::Method, "a.java", Some(owner));
        n.arity = Some(arity);
        n.variadic = variadic.then_some(true);
        n
    }

    #[test]
    fn java_bare_new_resolves_to_the_class_node() {
        let nodes = vec![node("a.java#App", "App", Kind::Class, "a.java", None)];
        let raw = vec![RawEdge {
            source: "a.java#caller".to_string(),
            relation: Relation::Calls,
            file: "a.java".to_string(),
            target_id: None,
            specifier: None,
            name: Some("App".to_string()),
            via_member: false,
            recv_type: None,
            arg_count: Some(1),
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, "a.java#App");
    }

    #[test]
    fn narrow_by_arity_keeps_only_the_matching_fixed_arity_overload() {
        let one = java_method_node("a.java#T.m1", "m", "T", 1, false);
        let two = java_method_node("a.java#T.m2", "m", "T", 2, false);
        let (one_ref, two_ref): (&Node, &Node) = (&one, &two);
        let narrowed = narrow_by_arity(vec![&one_ref, &two_ref], Some(2));
        assert_eq!(narrowed.len(), 1);
        assert_eq!(narrowed[0].id, "a.java#T.m2");
    }

    #[test]
    fn narrow_by_arity_keeps_a_variadic_overload_at_or_above_arity_minus_one() {
        let fixed = java_method_node("a.java#T.m1", "m", "T", 3, false);
        let variadic = java_method_node("a.java#T.m2", "m", "T", 1, true);
        let (fixed_ref, variadic_ref): (&Node, &Node) = (&fixed, &variadic);
        let narrowed = narrow_by_arity(vec![&fixed_ref, &variadic_ref], Some(1));
        assert_eq!(narrowed.len(), 1);
        assert_eq!(narrowed[0].id, "a.java#T.m2");
    }

    #[test]
    fn narrow_by_arity_is_a_no_op_below_two_candidates_or_with_no_arg_count() {
        let one = java_method_node("a.java#T.m1", "m", "T", 1, false);
        let two = java_method_node("a.java#T.m2", "m", "T", 2, false);
        let (one_ref, two_ref): (&Node, &Node) = (&one, &two);
        assert_eq!(narrow_by_arity(vec![&one_ref], Some(9)).len(), 1);
        assert_eq!(narrow_by_arity(vec![&one_ref, &two_ref], None).len(), 2);
    }

    #[test]
    fn resolve_trait_member_finds_a_method_the_class_pulls_in_with_use() {
        let nodes = vec![
            node("a.php#App", "App", Kind::Class, "a.php", None),
            node("a.php#Named", "Named", Kind::Trait, "a.php", None),
            node(
                "a.php#Named.label",
                "label",
                Kind::Method,
                "a.php",
                Some("Named"),
            ),
        ];
        let raw = vec![RawEdge {
            source: "a.php#App".to_string(),
            relation: Relation::Implements,
            file: "a.php".to_string(),
            target_id: None,
            specifier: None,
            name: Some("Named".to_string()),
            via_member: false,
            recv_type: None,
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }];
        let idx = build_indexes(&nodes, &raw, None);
        let hit = resolve_trait_member("a.php", "App", "label", &idx);
        assert_eq!(hit.map(|(id, _)| id), Some("a.php#Named.label".to_string()));
    }

    /// A file→file `imports` raw edge, the shape both the native and the
    /// generic extractors emit (`source == file`).
    fn import_edge(file: &str, specifier: &str) -> RawEdge {
        RawEdge {
            source: file.to_string(),
            relation: Relation::Imports,
            file: file.to_string(),
            target_id: None,
            specifier: Some(specifier.to_string()),
            name: None,
            via_member: false,
            recv_type: None,
            arg_count: None,
            kinds: None,
            implicit_self: false,
            direct_export: false,
            import_name: None,
            default_export: false,
            reexport: None,
            ns_export: false,
            by_value: false,
            rust: None,
            py: None,
            go: None,
            java: None,
            cs: None,
            kt: None,
        }
    }

    fn file_node(path: &str) -> Node {
        node(path, path, Kind::File, path, None)
    }

    #[test]
    fn go_import_resolves_to_the_module_relative_package_dir() {
        let nodes = vec![file_node("go/util/util.go")];
        let modules = vec![GoModule {
            module: "example.com/app".to_string(),
            dir: "go".to_string(),
            links: Vec::new(),
        }];
        let raw = vec![import_edge("go/main.go", "example.com/app/util")];
        let edges = resolve_edges_with_go_modules(&nodes, &raw, &modules);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, "go/util/util.go");
    }

    #[test]
    fn go_import_with_no_matching_module_stays_the_raw_specifier() {
        let modules = vec![GoModule {
            module: "example.com/app".to_string(),
            dir: "go".to_string(),
            links: Vec::new(),
        }];
        let raw = vec![import_edge("go/main.go", "fmt")];
        let edges = resolve_edges_with_go_modules(&[], &raw, &modules);
        assert_eq!(edges[0].target, "fmt");
    }

    #[test]
    fn java_import_resolves_by_the_longest_matching_path_suffix() {
        let nodes = vec![file_node("com/acme/Util.java")];
        let raw = vec![import_edge("java/App.java", "com.acme.Util")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, "com/acme/Util.java");
    }

    #[test]
    fn java_static_import_retries_the_enclosing_type() {
        let nodes = vec![file_node("com/acme/Util.java")];
        let raw = vec![import_edge("java/App.java", "com.acme.Util.CONST")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, "com/acme/Util.java");
    }

    #[test]
    fn java_wildcard_import_stays_the_raw_package() {
        let nodes = vec![file_node("com/acme/Util.java")];
        let raw = vec![import_edge("java/App.java", "com.acme.*")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "com.acme.*");
    }

    #[test]
    fn c_include_resolves_relative_to_the_including_file_first() {
        let nodes = vec![file_node("c/inc/b.h")];
        let raw = vec![import_edge("c/a.c", "inc/b.h")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "c/inc/b.h");
    }

    #[test]
    fn c_include_falls_back_to_a_unique_path_suffix() {
        let nodes = vec![file_node("c/inc/b.h")];
        let raw = vec![import_edge("c/a.c", "b.h")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "c/inc/b.h");
    }

    #[test]
    fn c_include_of_a_system_header_stays_the_raw_path() {
        let raw = vec![import_edge("c/a.c", "stdio.h")];
        let edges = resolve_edges(&[], &raw);
        assert_eq!(edges[0].target, "stdio.h");
    }

    #[test]
    fn php_use_resolves_by_the_longest_namespace_tail() {
        let nodes = vec![file_node("App/Models/User.php")];
        let raw = vec![import_edge("php/App.php", "App\\Models\\User")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "App/Models/User.php");
    }

    #[test]
    fn php_use_of_a_vendor_class_stays_the_raw_name() {
        let nodes = vec![file_node("App/Models/User.php")];
        let raw = vec![import_edge("php/App.php", "Foo\\Bar")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "Foo\\Bar");
    }

    #[test]
    fn rust_use_crate_resolves_relative_to_the_crate_root() {
        let nodes = vec![file_node("lib.rs"), file_node("a/b.rs")];
        let raw = vec![import_edge("lib.rs", "crate/a/b")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "a/b.rs");
    }

    #[test]
    fn rust_use_with_no_module_match_stays_the_crate_string() {
        let nodes = vec![file_node("lib.rs"), file_node("a/b.rs")];
        let raw = vec![import_edge("lib.rs", "crate/a/missing")];
        let edges = resolve_edges(&nodes, &raw);
        assert_eq!(edges[0].target, "crate::a::missing");
    }
}

#[cfg(test)]
mod xfile_tests {
    use super::*;
    use crate::extract::Extractor;
    use sieve_core::{span, Origin, SummaryState};

    fn file_node(path: &str) -> Node {
        Node {
            id: path.to_string(),
            name: path.to_string(),
            kind: Kind::File,
            path: path.to_string(),
            span: span(1, 1),
            signature: None,
            exported: false,
            origin: Origin::Ast,
            body_hash: "0".repeat(64),
            chars: None,
            body_text: None,
            summary_state: SummaryState::Pending,
            summary: None,
            crux: None,
            owner: None,
            arity: None,
            variadic: None,
        }
    }

    type Hit = Option<(String, Confidence)>;

    /// Extracts every `(path, source)` file, resolves the edges, and returns the one `calls` edge that `main.ts` makes.
    fn main_call(files: &[(&str, &str)]) -> Hit {
        let mut extractor = Extractor::new().expect("build extractor");
        let mut nodes = Vec::new();
        let mut raw = Vec::new();
        for (path, source) in files {
            nodes.push(file_node(path));
            let (n, r) = extractor.extract_file(path, source, "typescript");
            nodes.extend(n);
            raw.extend(r);
        }
        resolve_edges(&nodes, &raw)
            .into_iter()
            .find(|e| e.relation == Relation::Calls && e.source.starts_with("main.ts#"))
            .map(|e| (e.target, e.confidence))
    }

    /// How many Function nodes named `helper` the files define.
    fn helper_count(files: &[(&str, &str)]) -> usize {
        let mut extractor = Extractor::new().expect("build extractor");
        files
            .iter()
            .flat_map(|(path, source)| extractor.extract_file(path, source, "typescript").0)
            .filter(|n| n.kind == Kind::Function && n.name == "helper")
            .count()
    }

    fn hit(target: &str, confidence: Confidence) -> Hit {
        Some((target.to_string(), confidence))
    }

    const LIB: (&str, &str) = ("lib.ts", "export function helper(): number { return 1; }\n");
    const OTHER: (&str, &str) = (
        "other.ts",
        "export function helper(): number { return 2; }\n",
    );

    /// A `main.ts` whose `run` calls `helper()` imported from `spec`.
    fn main_src(spec: &str) -> String {
        format!(
            "import {{ helper }} from \"{spec}\";\nexport function run() {{ return helper(); }}\n"
        )
    }

    #[test]
    fn test_xfile_named_relative_import_is_extracted_under_sieve_only() {
        let src = main_src("./lib");
        let files = [LIB, ("main.ts", src.as_str())];
        assert_eq!(
            main_call(&files),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_two_same_name_files_pick_the_imported_file() {
        let src = main_src("./lib");
        let files = [LIB, OTHER, ("main.ts", src.as_str())];
        assert_eq!(
            main_call(&files),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_aliased_import_is_extracted() {
        let src = "import { helper as h } from \"./lib\";\nexport function run() { return h(); }\n";
        let files = [LIB, ("main.ts", src)];
        assert_eq!(
            main_call(&files),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_named_reexport_barrel_is_extracted() {
        let barrel = ("barrel.ts", "export { helper } from \"./lib\";\n");
        let src = main_src("./barrel");
        let files = [LIB, barrel, ("main.ts", src.as_str())];
        assert_eq!(
            main_call(&files),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_non_exported_function_is_not_promoted() {
        let hidden = (
            "hidden.ts",
            "function helper(): number { return 3; }\nexport const x = 1;\n",
        );
        let src = main_src("./hidden");
        let files = [hidden, ("main.ts", src.as_str())];
        assert_eq!(
            main_call(&files),
            hit("hidden.ts#helper", Confidence::Inferred)
        );
    }

    #[test]
    fn test_xfile_two_candidates_in_the_file_keep_the_name_matched_path() {
        let twice = (
            "twice.ts",
            "export function helper() { return 1; }\nexport const helper = () => 2;\n",
        );
        let src = main_src("./twice");
        let files = [twice, ("main.ts", src.as_str())];
        assert_eq!(helper_count(&files), 2);
        assert_ne!(
            main_call(&files).map(|(_, c)| c),
            Some(Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_arrow_const_function_is_promoted() {
        let arrow = ("arrow.ts", "export const helper = () => 1;\n");
        let src = main_src("./arrow");
        let files = [arrow, ("main.ts", src.as_str())];
        assert_eq!(
            main_call(&files),
            hit("arrow.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_node_builtin_call_loses_its_repo_edge_under_sieve_only() {
        let local = (
            "util.ts",
            "export function helper(): string { return \"a\"; }\n",
        );
        for spec in [
            "node:path",
            "path",
            "timers/promises",
            "fs/promises",
            "child_process",
            "worker_threads",
        ] {
            let src = main_src(spec);
            let files = [local, ("main.ts", src.as_str())];
            assert_eq!(main_call(&files), None, "{spec}");
        }
    }

    #[test]
    fn test_xfile_package_specifiers_keep_the_name_matched_path() {
        for spec in ["react", "@/x", "@scope/pkg"] {
            let src = main_src(spec);
            let files = [LIB, ("main.ts", src.as_str())];
            assert_eq!(
                main_call(&files),
                hit("lib.ts#helper", Confidence::Inferred),
                "{spec}"
            );
        }
    }

    #[test]
    fn test_xfile_callback_parameter_shadow_gives_no_extracted_edge() {
        let shadowed = "import { helper } from \"./lib\";\nexport function run(xs: Array<() => number>) { return xs.map((helper) => helper()); }\n";
        let files = [LIB, ("main.ts", shadowed)];
        assert_ne!(
            main_call(&files).map(|(_, c)| c),
            Some(Confidence::Extracted)
        );
        let plain = "import { helper } from \"./lib\";\nexport function run(xs: number[]) { return xs.map((x) => helper()); }\n";
        let files = [LIB, ("main.ts", plain)];
        assert_eq!(
            main_call(&files),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_nested_function_in_an_exported_function_is_not_promoted() {
        let outer = (
            "outer.ts",
            "export function outer() {\n  function helper() { return 1; }\n  return helper();\n}\n",
        );
        let src = main_src("./outer");
        let files = [outer, ("main.ts", src.as_str())];
        assert_eq!(helper_count(&files), 1);
        assert_ne!(
            main_call(&files).map(|(_, c)| c),
            Some(Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_default_export_imported_by_name_is_not_promoted() {
        let def = (
            "def.ts",
            "export default function helper(): number { return 1; }\n",
        );
        let src = main_src("./def");
        let files = [def, ("main.ts", src.as_str())];
        assert_eq!(helper_count(&files), 1);
        assert_ne!(
            main_call(&files).map(|(_, c)| c),
            Some(Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_javascript_files_resolve_like_typescript() {
        let lib = ("lib.js", "export function helper() { return 1; }\n");
        let src = main_src("./lib.js");
        let files = [lib, ("main.js", src.as_str())];
        let call = || {
            let mut extractor = Extractor::new().expect("build extractor");
            let mut nodes = Vec::new();
            let mut raw = Vec::new();
            for (path, source) in files {
                nodes.push(file_node(path));
                let (n, r) = extractor.extract_file(path, source, "typescript");
                nodes.extend(n);
                raw.extend(r);
            }
            resolve_edges(&nodes, &raw)
                .into_iter()
                .find(|e| e.relation == Relation::Calls)
                .map(|e| e.confidence)
        };
        assert_eq!(call(), Some(Confidence::Extracted));
    }

    #[test]
    fn test_xfile_for_of_and_catch_bindings_shadow_the_import() {
        let for_of = "import { helper } from \"./lib\";\nexport function run(xs: Array<() => number>) { for (const helper of xs) { helper(); } }\n";
        let catch = "import { helper } from \"./lib\";\nexport function run() { try { return 1; } catch (helper) { helper(); } }\n";
        for src in [for_of, catch] {
            let files = [LIB, ("main.ts", src)];
            assert_ne!(
                main_call(&files).map(|(_, c)| c),
                Some(Confidence::Extracted),
                "{src}"
            );
        }
    }

    /// A `main.ts` of `src` with the extra `files`, and the one call it makes.
    fn call_with(src: &str, extra: &[(&str, &str)]) -> Hit {
        let mut files = extra.to_vec();
        files.push(("main.ts", src));
        main_call(&files)
    }

    #[test]
    fn test_xfile_namespace_call_is_extracted() {
        let src = "import * as ns from \"./lib\";\nexport function run() { return ns.helper(); }\n";
        assert_eq!(
            call_with(src, &[LIB]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_default_function_is_extracted() {
        let def = ("def.ts", "export default function build() { return 1; }\n");
        let decoy = ("decoy.ts", "export function x() { return 2; }\n");
        let src = "import x from \"./def\";\nexport function run() { return x(); }\n";
        assert_eq!(
            call_with(src, &[def, decoy]),
            hit("def.ts#build", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_default_identifier_is_extracted() {
        let def = (
            "def.js",
            "function make() { return 1; }\nexport default make;\n",
        );
        let src = "import mk from \"./def.js\";\nexport function run() { return mk(); }\n";
        assert_eq!(
            call_with(src, &[def]),
            hit("def.js#make", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_default_clause_is_extracted() {
        let def = (
            "def.ts",
            "const create = () => 1;\nexport { create as default };\n",
        );
        let src = "import cr from \"./def\";\nexport function run() { return cr(); }\n";
        assert_eq!(
            call_with(src, &[def]),
            hit("def.ts#create", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_default_as_named_is_extracted() {
        let def = ("def.ts", "export default function build() { return 1; }\n");
        let src =
            "import { default as b2 } from \"./def\";\nexport function run() { return b2(); }\n";
        assert_eq!(
            call_with(src, &[def]),
            hit("def.ts#build", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_namespace_through_star_barrel_is_extracted() {
        let barrel = ("barrel.ts", "export * from \"./lib\";\n");
        let src =
            "import * as ns from \"./barrel\";\nexport function run() { return ns.helper(); }\n";
        assert_eq!(
            call_with(src, &[LIB, barrel]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_alias_from_builtin_drops() {
        let join = (
            "join.ts",
            "export function join(): string { return \"\"; }\n",
        );
        let src = "import { join as j } from \"path\";\nexport function run() { return j(); }\n";
        assert_eq!(call_with(src, &[join]), None);
    }

    #[test]
    fn test_xfile_alias_with_zero_candidates_drops() {
        let decoy = ("decoy.ts", "export function h() { return 2; }\n");
        let src =
            "import { nothing as h } from \"./lib\";\nexport function run() { return h(); }\n";
        assert_eq!(call_with(src, &[LIB, decoy]), None);
    }

    #[test]
    fn test_xfile_default_reexport_reaches_impl() {
        let barrel = (
            "barrel.ts",
            "export { make as default } from \"./impl\";\nexport function make() { return 2; }\n",
        );
        let imp = ("impl.ts", "export function make() { return 1; }\n");
        let src = "import m from \"./barrel\";\nexport function run() { return m(); }\n";
        assert_eq!(
            call_with(src, &[barrel, imp]),
            hit("impl.ts#make", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_alias_through_star_barrel_is_extracted() {
        let barrel = ("barrel.ts", "export * from \"./lib\";\n");
        let decoy = ("decoy.ts", "export function h() { return 2; }\n");
        let src =
            "import { helper as h } from \"./barrel\";\nexport function run() { return h(); }\n";
        assert_eq!(
            call_with(src, &[LIB, barrel, decoy]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    /// A `main.ts` that imports `{ helper as h }` from `./barrel` and calls `h()`.
    const ALIAS_MAIN: &str =
        "import { helper as h } from \"./barrel\";\nexport function run() { return h(); }\n";

    /// A `main.ts` that imports `{ helper }` from `./barrel` and calls `helper()`.
    fn plain_main() -> String {
        main_src("./barrel")
    }

    #[test]
    fn test_xfile_alias_of_name_absent_from_barrel_drops() {
        let barrel = ("barrel.ts", "export * from \"./lib\";\n");
        let decoy = ("decoy.ts", "export function h() { return 2; }\n");
        let src =
            "import { nothing as h } from \"./barrel\";\nexport function run() { return h(); }\n";
        assert_eq!(call_with(src, &[LIB, barrel, decoy]), None);
    }

    #[test]
    fn test_xfile_aliased_named_reexport_is_extracted() {
        let lib = (
            "lib.ts",
            "export function helper() { return 1; }\nexport function other() { return 2; }\n",
        );
        let barrel = ("barrel.ts", "export { other as renamed } from \"./lib\";\n");
        let src =
            "import { renamed as r } from \"./barrel\";\nexport function run() { return r(); }\n";
        assert_eq!(
            call_with(src, &[lib, barrel]),
            hit("lib.ts#other", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_default_reexport_forms_are_extracted() {
        let def = ("def.ts", "export default function build() { return 1; }\n");
        let cases = [
            (
                "export { default } from \"./def\";\n",
                "import x from \"./barrel\";\nexport function run() { return x(); }\n",
                "def.ts#build",
            ),
            (
                "export { default as lb } from \"./def\";\n",
                "import { lb } from \"./barrel\";\nexport function run() { return lb(); }\n",
                "def.ts#build",
            ),
            (
                "export { helper as default } from \"./lib\";\n",
                "import x from \"./barrel\";\nexport function run() { return x(); }\n",
                "lib.ts#helper",
            ),
        ];
        for (barrel, src, want) in cases {
            assert_eq!(
                call_with(src, &[def, LIB, ("barrel.ts", barrel)]),
                hit(want, Confidence::Extracted),
                "{barrel}"
            );
        }
    }

    #[test]
    fn test_xfile_star_chain_of_two_is_extracted() {
        let b1 = ("b1.ts", "export * from \"./barrel\";\n");
        let barrel = ("barrel.ts", "export * from \"./lib\";\n");
        let src = main_src("./b1");
        assert_eq!(
            call_with(&src, &[LIB, b1, barrel]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    /// The two files of a star cycle: `a.ts` defines `ca`, `b.ts` defines `cb`.
    const CYCLE: [(&str, &str); 2] = [
        ("a.ts", "export * from \"./b\";\nexport function ca() {}\n"),
        ("b.ts", "export * from \"./a\";\nexport function cb() {}\n"),
    ];

    #[test]
    fn test_xfile_star_cycle_finds_the_name() {
        let src = "import { cb } from \"./a\";\nexport function run() { return cb(); }\n";
        assert_eq!(
            call_with(src, &CYCLE),
            hit("b.ts#cb", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_star_cycle_without_the_name_gives_zero() {
        let src = "import { zzz as z } from \"./a\";\nexport function run() { return z(); }\n";
        assert_eq!(call_with(src, &CYCLE), None);
    }

    #[test]
    fn test_xfile_star_diamond_same_target_is_extracted() {
        let top = (
            "barrel.ts",
            "export * from \"./left\";\nexport * from \"./right\";\n",
        );
        let left = ("left.ts", "export * from \"./lib\";\n");
        let right = ("right.ts", "export * from \"./lib\";\n");
        assert_eq!(
            call_with(&plain_main(), &[LIB, top, left, right]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_depth_limit_gives_zero() {
        // `b0` re-exports `b1`, and so on; the last barrel re-exports `lib`.
        let chain = |len: usize| -> Vec<(String, String)> {
            (0..len)
                .map(|i| {
                    let next = if i + 1 == len {
                        "lib".to_string()
                    } else {
                        format!("b{}", i + 1)
                    };
                    (format!("b{i}.ts"), format!("export * from \"./{next}\";\n"))
                })
                .collect()
        };
        let run = |len: usize| {
            let owned = chain(len);
            let mut files: Vec<(&str, &str)> = vec![LIB];
            files.extend(owned.iter().map(|(p, s)| (p.as_str(), s.as_str())));
            let src =
                "import { helper as h } from \"./b0\";\nexport function run() { return h(); }\n";
            call_with(src, &files)
        };
        assert_eq!(run(8), hit("lib.ts#helper", Confidence::Extracted));
        assert_eq!(run(10), None);
    }

    #[test]
    fn test_xfile_star_conflict_gives_no_extracted_edge() {
        let barrel = (
            "barrel.ts",
            "export * from \"./lib\";\nexport * from \"./other\";\n",
        );
        assert_eq!(call_with(ALIAS_MAIN, &[LIB, OTHER, barrel]), None);
        let hit = call_with(&plain_main(), &[LIB, OTHER, barrel]);
        assert_ne!(hit.map(|(_, c)| c), Some(Confidence::Extracted));
    }

    #[test]
    fn test_xfile_unresolved_star_blocks_a_single_hit() {
        let barrel = (
            "barrel.ts",
            "export * from \"pkg\";\nexport * from \"./lib\";\n",
        );
        assert_eq!(call_with(ALIAS_MAIN, &[LIB, barrel]), None);
    }

    #[test]
    fn test_xfile_nested_unknown_star_aborts_the_walk() {
        // `mid` has an unresolved star, so `top` must not
        // fall through to its second star `lib`.
        let mid = (
            "mid.ts",
            "export * from \"pkg\";\nexport * from \"./other\";\n",
        );
        let top = (
            "barrel.ts",
            "export * from \"./mid\";\nexport * from \"./lib\";\n",
        );
        assert_eq!(call_with(ALIAS_MAIN, &[LIB, OTHER, mid, top]), None);
    }

    #[test]
    fn test_xfile_local_function_beats_star() {
        let barrel = (
            "barrel.ts",
            "export * from \"./lib\";\nexport function helper() { return 9; }\n",
        );
        assert_eq!(
            call_with(&plain_main(), &[LIB, barrel]),
            hit("barrel.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_local_non_function_export_blocks_star() {
        let barrel = (
            "barrel.ts",
            "export * from \"./lib\";\nexport const helper = 1;\n",
        );
        assert_eq!(call_with(ALIAS_MAIN, &[LIB, barrel]), None);
        // A non-function export in a star's target blocks the other star too.
        let nonfn = ("nonfn.ts", "export const helper = (() => () => 1)();\n");
        let mix = (
            "barrel.ts",
            "export * from \"./nonfn\";\nexport * from \"./other\";\n",
        );
        assert_eq!(call_with(ALIAS_MAIN, &[nonfn, OTHER, mix]), None);
        // A class is an exported node of another kind.
        let class = ("klass.ts", "export class helper {}\n");
        let mix = (
            "barrel.ts",
            "export * from \"./klass\";\nexport * from \"./other\";\n",
        );
        assert_eq!(call_with(ALIAS_MAIN, &[class, OTHER, mix]), None);
    }

    #[test]
    fn test_xfile_star_never_carries_default() {
        let def = ("def.ts", "export default function build() { return 1; }\n");
        let barrel = ("barrel.ts", "export * from \"./def\";\n");
        let src = "import x from \"./barrel\";\nexport function run() { return x(); }\n";
        assert_eq!(call_with(src, &[def, barrel]), None);
    }

    #[test]
    fn test_xfile_star_as_namespace_member_call_is_extracted() {
        let barrel = ("barrel.ts", "export * as tools from \"./lib\";\n");
        let src = "import { tools } from \"./barrel\";\nexport function run() { return tools.helper(); }\n";
        assert_eq!(
            call_with(src, &[LIB, barrel]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_xfile_named_import_static_member_call_keeps_old_path() {
        let foo = (
            "foo.ts",
            "export class Foo { static create() { return 1; } }\n",
        );
        let src =
            "import { Foo } from \"./foo\";\nexport function run() { return Foo.create(); }\n";
        // The first lookup gives Many or Zero for a class, not a namespace.
        // The old path has no receiver type for an import, so the edge drops.
        assert_eq!(call_with(src, &[foo]), None);
    }

    #[test]
    fn test_xfile_named_import_of_function_with_property_keeps_old_path() {
        let prop = (
            "prop.ts",
            "export function tools() { return 1; }\ntools.fn = () => 2;\n",
        );
        let decoy = ("decoy.ts", "export function fn() { return 3; }\n");
        let src =
            "import { tools } from \"./prop\";\nexport function run() { return tools.fn(); }\n";
        // The first lookup gives One(tools), not a namespace, so the old path
        // runs. It has no receiver type, so the edge drops.
        assert_eq!(call_with(src, &[prop, decoy]), None);
    }

    #[test]
    fn test_xfile_reexport_record_gives_no_graph_edge() {
        let mut extractor = Extractor::new().expect("build extractor");
        let sources = [
            ("lib.ts", "export function helper() {}\n"),
            (
                "barrel.ts",
                "export * from \"./lib\";\nexport { helper as h } from \"./lib\";\nexport * as ns from \"./lib\";\nexport const v = 1;\n",
            ),
        ];
        let mut nodes = Vec::new();
        let mut raw = Vec::new();
        for (path, source) in sources {
            nodes.push(file_node(path));
            let (n, r) = extractor.extract_file(path, source, "typescript");
            nodes.extend(n);
            raw.extend(r);
        }
        assert!(raw.iter().any(|e| e.reexport.is_some()));
        let edges = resolve_edges(&nodes, &raw);
        assert!(edges.iter().all(|e| e.relation != Relation::Imports));
    }

    #[test]
    fn test_value_arg_same_file_function_links() {
        let src = "function helper(x: number) { return x; }\nexport function run(items: number[]) { return items.map(helper); }\n";
        assert_eq!(
            main_call(&[("main.ts", src)]),
            hit("main.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_value_arg_imported_function_links() {
        let src = "import { helper } from \"./lib\";\nexport function run(items: number[]) { return items.map(helper); }\n";
        assert_eq!(
            main_call(&[LIB, ("main.ts", src)]),
            hit("lib.ts#helper", Confidence::Extracted)
        );
    }

    #[test]
    fn test_value_arg_this_method_links_and_a_getter_does_not() {
        let src = "export class K {\n  helper(x: number) { return x; }\n  get size() { return 1; }\n  run(items: number[]) { return items.map(this.helper); }\n  peek() { return use(this.size); }\n}\n";
        let mut extractor = Extractor::new().expect("build extractor");
        let (mut nodes, raw) = extractor.extract_file("main.ts", src, "typescript");
        nodes.push(file_node("main.ts"));
        let edges: Vec<(String, String)> = resolve_edges(&nodes, &raw)
            .into_iter()
            .filter(|e| e.relation == Relation::Calls)
            .map(|e| (e.source, e.target))
            .collect();
        assert_eq!(
            edges,
            vec![("main.ts#K.run".to_string(), "main.ts#K.helper".to_string())]
        );
    }

    #[test]
    fn test_value_arg_parameter_named_helper_gives_no_link() {
        let src = "function helper() {}\nexport function run(items: number[], helper: (x: number) => number) { return items.map(helper); }\n";
        assert_eq!(main_call(&[("main.ts", src)]), None);
    }

    #[test]
    fn test_value_arg_inner_binding_never_links_to_the_outer_function() {
        let src = "function helper() {}\nexport function run(items: number[]) { const helper = (x: number) => x; return items.map(helper); }\n";
        assert_eq!(
            main_call(&[("main.ts", src)]),
            hit("main.ts#run.helper", Confidence::Extracted)
        );
        let cb = "function helper() {}\nexport function run(xs: number[][]) { return xs.map((helper) => [1].map(helper)); }\n";
        assert_eq!(main_call(&[("main.ts", cb)]), None);
    }

    #[test]
    fn test_value_arg_unproven_name_gives_no_link() {
        // `helper` is not imported here: a repo-wide name match is only Inferred.
        let src = "export function run(items: number[]) { return items.map(helper); }\n";
        assert_eq!(main_call(&[LIB, ("main.ts", src)]), None);
    }

    fn plain_links(path: &str, src: &str) -> Vec<(String, String, Confidence)> {
        let mut extractor = Extractor::new().expect("build extractor");
        let (mut nodes, raw) = extractor.extract_file(path, src, "typescript");
        nodes.push(file_node(path));
        resolve_edges(&nodes, &raw)
            .into_iter()
            .filter(|e| e.relation == Relation::Calls)
            .map(|e| {
                let id = |s: String| {
                    s.trim_start_matches(path)
                        .trim_start_matches('#')
                        .to_string()
                };
                (id(e.source), id(e.target), e.confidence)
            })
            .collect()
    }

    fn link_to(source: &str, target: &str, confidence: Confidence) -> (String, String, Confidence) {
        (source.to_string(), target.to_string(), confidence)
    }

    #[test]
    fn a_call_of_a_parameter_or_a_local_value_is_never_exact() {
        for body in [
            "function use(save: () => void) { save(); }",
            "function use({ save }: P) { save(); }",
            "const use = ({ save }: P) => save();",
            "function use({ on: { save } }: P) { const go = () => 1; save(); }",
            "function use() { const save = make(); save(); }",
            "function use() { const { save } = make(); save(); }",
            "function use(xs: F[]) { for (const save of xs) save(); }",
            "function use() { try { a; } catch (save) { save(); } }",
            "function use(a: boolean) { if (a) { var save = make(); } save(); }",
        ] {
            let src = format!("function outer() {{ const save = () => 1; }}\n{body}\n");
            assert_eq!(
                plain_links("a.ts", &src),
                vec![link_to("use", "outer.save", Confidence::Inferred)],
                "{body}"
            );
        }
    }

    #[test]
    fn a_name_that_no_scope_declares_is_a_guess() {
        let src = "function outer() { const save = () => 1; }\nfunction use() { save(); }\n";
        assert_eq!(
            plain_links("a.ts", src),
            vec![link_to("use", "outer.save", Confidence::Inferred)]
        );
    }

    #[test]
    fn a_local_name_gives_no_guess_in_another_file() {
        let lib = ("lib.ts", "export function save() {}\n");
        let main = |body: &str| main_call(&[lib, ("main.ts", body)]);
        assert_eq!(
            main("export function run() { save(); }\n"),
            hit("lib.ts#save", Confidence::Inferred)
        );
        assert_eq!(main("export function run(save: F) { save(); }\n"), None);
        assert_eq!(
            main("export function run() { const [a, save] = use(); save(); }\n"),
            None
        );
    }

    #[test]
    fn a_name_from_require_keeps_the_guess() {
        let lib = ("lib.js", "export function save() {}\n");
        let mut sources = Vec::new();
        for line in [
            "const { save } = require(\"./lib\");",
            "const save = require(\"./lib\").save;",
            "var { save } = require(\"./lib\");",
            "const { save } = await import(\"./lib\");",
        ] {
            sources.push(format!("{line}\nfunction run() {{ save(); }}\n"));
            sources.push(format!("async function run() {{ {line} save(); }}\n"));
        }
        for src in &sources {
            assert_eq!(
                main_call(&[lib, ("main.ts", src.as_str())]),
                hit("lib.js#save", Confidence::Inferred),
                "{src}"
            );
        }
    }

    #[test]
    fn a_name_in_a_with_block_is_a_guess() {
        let src = "function save() {}\nfunction use(o) { with (o) { save(); } }\n";
        assert_eq!(
            plain_links("a.js", src),
            vec![link_to("use", "save", Confidence::Inferred)]
        );
    }

    #[test]
    fn a_decorator_of_a_parameter_binds_no_name() {
        let src = "const token = () => 1;\nclass A { constructor(@Inject(token()) x: X) {} }\n";
        assert_eq!(
            plain_links("a.ts", src),
            vec![link_to("A.constructor", "token", Confidence::Extracted)]
        );
    }

    #[test]
    fn the_nearest_function_of_the_name_gets_the_exact_link() {
        let src = "function save() {}\nfunction one() {\n  const save = () => 1;\n  save();\n  on(save);\n}\nfunction two() {\n  function save() {}\n  return () => save();\n}\nfunction three() { save(); }\nexport const four = () => { on(save); };\n";
        assert_eq!(
            plain_links("a.ts", src),
            vec![
                link_to("one", "one.save", Confidence::Extracted),
                link_to("two", "two.save", Confidence::Extracted),
                link_to("three", "save", Confidence::Extracted),
                link_to("four", "save", Confidence::Extracted),
            ]
        );
    }

    #[test]
    fn a_method_call_is_exact_only_to_the_class_of_its_receiver() {
        let src = "class A {\n  static load(c) {\n    const a = new A();\n    a.load(c);\n    on(a.stop);\n  }\n  load(c) {}\n  stop() {}\n}\nclass B {\n  run(a: A) { a.stop(); }\n  test(a: A) { if (a instanceof B) a.stop(); }\n  miss() { this.stop(); }\n}\n";
        assert_eq!(
            plain_links("a.ts", src),
            vec![
                link_to("A.load", "A.load~2", Confidence::Extracted),
                link_to("A.load", "A.stop", Confidence::Extracted),
                link_to("B.run", "A.stop", Confidence::Extracted),
                link_to("B.test", "A.stop", Confidence::Inferred),
            ]
        );
    }

    #[test]
    fn a_method_call_finds_its_class_when_two_classes_stand_on_one_line() {
        let src = "class a{f(){}g(){this.f()}}class b{f(){}g(){this.f()}}\n";
        assert_eq!(
            plain_links("a.js", src),
            vec![
                link_to("a.g", "a.f", Confidence::Extracted),
                link_to("b.g", "b.f", Confidence::Extracted),
            ]
        );
    }

    #[test]
    fn two_functions_of_one_name_on_one_line_prove_nothing() {
        let src = "function a(){function e(){} e()} function b(){function e(){} e()}\n";
        assert_eq!(plain_links("a.js", src), vec![]);
    }

    #[test]
    fn a_function_expression_that_calls_itself_links_to_its_variable() {
        let src = "const save = function save() { save(); };\nfunction save2() {}\n";
        assert_eq!(
            plain_links("a.ts", src),
            vec![link_to("save", "save", Confidence::Extracted)]
        );
    }

    #[test]
    fn a_var_function_in_a_block_binds_in_the_whole_function() {
        let one = "function use(a) { if (a) { var save = function () {}; } save(); }\n";
        assert_eq!(
            plain_links("a.js", one),
            vec![link_to("use", "use.save", Confidence::Extracted)]
        );
    }

    #[test]
    fn two_functions_of_one_name_in_one_scope_give_no_exact_link() {
        for src in [
            "function use(a) {\n  if (a) { var save = function () {}; }\n  else { var save = function () {}; }\n  save();\n}\n",
            "function use() {\n  function save() {}\n  function save() {}\n  save();\n}\n",
        ] {
            assert!(
                plain_links("a.js", src)
                    .iter()
                    .all(|link| link.2 == Confidence::Inferred),
                "{src}"
            );
        }
    }

    #[test]
    fn a_function_expression_name_binds_only_inside_itself() {
        let src = "function save() {}\non(function save() { save(); });\nsave();\n";
        assert_eq!(
            plain_links("a.ts", src),
            vec![link_to("", "save", Confidence::Extracted)]
        );
    }

    #[test]
    fn the_class_of_an_object_is_no_function() {
        let src = "class A { constructor() {} run() { on(this.constructor); } }\n";
        assert_eq!(plain_links("a.ts", src), vec![]);
    }
}
