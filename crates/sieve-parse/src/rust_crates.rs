//! Reads the crates that a repo uses from the sources that Cargo keeps on
//! this machine. It keeps only what a name lookup needs: the modules, the
//! imports, the names of types, and the traits with the names of their
//! methods. The lock file of the repo tells the version. No code of another
//! crate goes into the graph.
//!
//! A crate that this pass cannot find or read stays unknown.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tree_sitter::Parser;

use crate::pack::{from_text, pack_struct, to_text, Pack, Reader};
use crate::rust_facts::{extract_outline, Outline, GENERATED, WORD_ANY, WORD_TRAIT, WORD_USE};
use crate::rust_std::{table, StdKind};
use crate::rust_tree::{crate_manifest, RustPackage};
use crate::rust_world::module_files;
use crate::types::{Decls, Interner, Item, ItemKind, Owner, UseDecl, Vis};

/// The start of the key of a crate that is not in the repo. No repo path
/// starts with it, because a walk gives no such name for a `.rs` file.
const MARK: char = '~';

/// The key of a dependency that the build does not have.
pub const OFF: &str = "~off";

/// The most crates that one build reads, and the most text of one crate.
const MAX_CRATES: usize = 400;
const MAX_CRATE_BYTES: u64 = 12_000_000;

/// From this number of items a crate without a trait loses its names.
const MANY_ITEMS: usize = 5_000;

const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

// The lock files.

/// One `[[package]]` of a lock file.
#[derive(Debug, Default)]
struct Locked {
    name: String,
    version: String,
    source: Option<String>,
    /// Each entry of `dependencies`: a name, and a version when the lock
    /// file has more than one.
    deps: Vec<(String, Option<String>)>,
}

/// The lock files of a repo, each with its directory.
#[derive(Default)]
pub struct Locks(Vec<(String, Vec<Locked>)>);

/// The dependencies of one locked package.
pub struct LockedDeps<'l> {
    lock: usize,
    all: &'l [Locked],
    of: &'l Locked,
}

/// Reads one `Cargo.lock`. Cargo writes one entry for each line.
fn parse_lock(text: &str) -> Vec<Locked> {
    let mut out: Vec<Locked> = Vec::new();
    let mut in_deps = false;
    for line in text.lines().map(str::trim) {
        if line == "[[package]]" {
            out.push(Locked::default());
            in_deps = false;
            continue;
        }
        if line.starts_with('[') {
            // A table of an old lock file: no package follows in it.
            out.push(Locked::default());
            in_deps = false;
            continue;
        }
        let Some(p) = out.last_mut() else { continue };
        if in_deps {
            in_deps = !line.starts_with(']');
            let mut words = line
                .trim_end_matches(',')
                .trim_matches('"')
                .split_whitespace();
            if let (true, Some(name)) = (in_deps, words.next()) {
                p.deps
                    .push((name.to_string(), words.next().map(str::to_string)));
            }
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        let value = value.trim_matches('"').to_string();
        match key {
            "name" => p.name = value,
            "version" => p.version = value,
            "source" => p.source = Some(value),
            "dependencies" => in_deps = value == "[",
            _ => {}
        }
    }
    out.retain(|p| !p.name.is_empty());
    out
}

/// True for text that is safe as a part of a directory name.
fn is_plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

impl Locks {
    /// `files` holds the directory and the text of each lock file.
    pub fn new(files: &[(String, String)]) -> Self {
        let all = files.iter();
        Locks(all.map(|(d, text)| (d.clone(), parse_lock(text))).collect())
    }

    /// The dependencies of the package `name` in the directory `dir`, from
    /// the nearest lock file above it.
    pub fn of_member(&self, dir: &str, name: &str) -> Option<LockedDeps<'_>> {
        let above = |d: &str| {
            d.is_empty() || dir == d || dir.starts_with(d) && dir[d.len()..].starts_with('/')
        };
        let (lock, (_, all)) = (self.0.iter().enumerate())
            .filter(|(_, (d, _))| above(d))
            .max_by_key(|(_, (d, _))| d.len())?;
        let mut hits = all.iter().filter(|p| p.name == name && p.source.is_none());
        let (of, None) = (hits.next()?, hits.next()) else {
            return None;
        };
        Some(LockedDeps { lock, all, of })
    }

    /// The dependencies of the crate with this key.
    fn of_crate(&self, key: &str) -> Option<LockedDeps<'_>> {
        let (lock, id) = key.strip_prefix(MARK)?.split_once('/')?;
        let lock: usize = lock.parse().ok()?;
        let all = &self.0.get(lock)?.1;
        let of = all
            .iter()
            .find(|p| format!("{}-{}", p.name, p.version) == id)?;
        Some(LockedDeps { lock, all, of })
    }
}

impl LockedDeps<'_> {
    /// The key of the one version of `package` that the package depends on.
    /// `None` when there are two, or when it is not from crates.io. Cargo
    /// leaves out an optional dependency that no feature turns on.
    pub fn key(&self, package: &str) -> Option<String> {
        let mut wanted = self.of.deps.iter().filter(|d| d.0 == package);
        if wanted.clone().next().is_none() {
            return Some(OFF.to_string());
        }
        let (version, None) = (&wanted.next()?.1, wanted.next()) else {
            return None;
        };
        let mut hits = (self.all.iter())
            .filter(|p| p.name == package && version.as_ref().is_none_or(|v| *v == p.version));
        let (p, None) = (hits.next()?, hits.next()) else {
            return None;
        };
        let good =
            p.source.as_deref() == Some(CRATES_IO) && is_plain(&p.name) && is_plain(&p.version);
        good.then(|| format!("{MARK}{}/{}-{}", self.lock, p.name, p.version))
    }
}

// The facts of one crate.

/// What one crate version declares.
#[derive(Debug, Clone, PartialEq)]
struct CrateFacts {
    edition: u32,
    macros_only: bool,
    /// True for a large crate that gives no trait: `files` then holds no name.
    no_traits: bool,
    /// The lib root file and the name of the lib.
    lib: String,
    lib_name: String,
    /// Each dependency: its name in the code and its package.
    deps: Vec<(String, String)>,
    files: Vec<(String, Decls)>,
}

pack_struct!(CrateFacts {
    edition,
    macros_only,
    no_traits,
    lib,
    lib_name,
    deps,
    files
});

/// One file while its crate is read.
struct Part {
    path: String,
    /// The directory of its child modules.
    dir: String,
    decls: Decls,
    outline: Outline,
    /// The number of its modules that are read.
    done: HashSet<String>,
}

fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Reads the crate in the directory `root`.
fn read_crate(root: &Path) -> Option<CrateFacts> {
    let mut fixed = Fixed::new();
    if let Some((file, text)) = generated(root) {
        fixed.insert(format!("{GENERATED}{file}"), text);
    }
    let mut out = read_crate_with(root, &fixed)?;
    // A file can call a macro of a file that comes later, so it needs a
    // second read. A macro in the text of a macro can need a third.
    for _ in 0..3 {
        let new = out.1.len();
        if new == 0 || new == fixed.len() {
            break;
        }
        fixed = std::mem::take(&mut out.1);
        out = read_crate_with(root, &fixed)?;
    }
    Some(out.0)
}

type Fixed = BTreeMap<String, String>;

/// The file that the build script of a crate writes, and its items, when they
/// stand in one string of the script. A crate includes such a file. `None`
/// when the script can take the text from another place.
fn generated(root: &Path) -> Option<(String, String)> {
    let manifest = fs::read_to_string(root.join("Cargo.toml")).ok()?;
    let other = manifest.lines().any(|l| {
        let value = l.strip_prefix("build = ");
        l.contains("build-dependencies") || value.is_some_and(|v| v.trim() != "\"build.rs\"")
    });
    let script = fs::read_to_string(root.join("build.rs")).ok()?;
    let parts = [
        "File",
        "OpenOptions",
        "include",
        "format!",
        "write!",
        "writeln!",
        "concat",
        "push",
        "read_",
        "Read",
        "copy",
        "env!",
    ];
    if other || script.matches("fs::write").count() != 1 || parts.iter().any(|p| script.contains(p))
    {
        return None;
    }
    let write = script.split_once("fs::write")?.1.split_once(';')?.0;
    let file = write.split('"').nth(1)?;
    let mut parser = Parser::new();
    let language = tree_sitter_rust::LANGUAGE.into();
    parser.set_language(&language).ok()?;
    let tree = parser.parse(&script, None)?;
    let mut texts = Vec::new();
    let mut open = vec![tree.root_node()];
    while let Some(n) = open.pop() {
        if matches!(n.kind(), "string_literal" | "raw_string_literal") {
            texts.push(&script[n.byte_range()]);
        } else {
            open.extend((0..n.child_count()).filter_map(|i| n.child(i)));
        }
    }
    const ITEMS: [&str; 9] = [
        "use", "mod", "trait", "struct", "enum", "union", "type", "macro", "extern",
    ];
    let word = |c: char| c.is_whitespace() || "\";{}".contains(c);
    texts.retain(|t| t.contains('!') || t.split(word).any(|w| ITEMS.contains(&w)));
    let [text] = texts[..] else { return None };
    let text = text.strip_prefix('"')?.strip_suffix('"')?;
    // The script puts a number in the place of `$$`.
    let text = text.replace("\\\n", "").replace("$$", "0");
    (!text.contains(['\\', '$'])).then(|| (file.to_string(), text))
}

/// Reads the crate once. Gives also the macros without arguments, when a
/// file calls one that it did not know.
fn read_crate_with(root: &Path, fixed: &Fixed) -> Option<(CrateFacts, Fixed)> {
    let text = fs::read_to_string(root.join("Cargo.toml")).ok()?;
    let m = crate_manifest(&text)?;
    let mut out = CrateFacts {
        edition: u32::from(m.edition),
        macros_only: m.macros_only,
        no_traits: false,
        lib: m.lib.clone(),
        lib_name: m.lib_name,
        deps: m.deps,
        files: Vec::new(),
    };
    if out.macros_only {
        // Each name that it exports is a macro.
        out.files.push((m.lib, empty_file()));
        return Some((out, Fixed::new()));
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .ok()?;
    let mut left = MAX_CRATE_BYTES;
    let mut load = |path: &str| -> Option<Option<(Decls, Outline)>> {
        let file = root.join(path);
        let Ok(meta) = fs::metadata(&file) else {
            return Some(None);
        };
        left = left.checked_sub(meta.len())?;
        let source = fs::read_to_string(&file).ok()?;
        let tree = crate::deep::parse(&mut parser, &source)?;
        Some(Some(extract_outline(
            tree.root_node(),
            &source,
            &mut parser,
            fixed,
        )))
    };
    let (decls, outline) = load(&m.lib)??;
    let mut parts = vec![Part {
        dir: dirname(&m.lib).to_string(),
        path: m.lib,
        decls,
        outline,
        done: HashSet::new(),
    }];
    // A macro can hold a `mod` line, and the macro can stand in a file that
    // comes later. So this repeats until nothing is new.
    loop {
        let known = item_macros(&parts);
        for p in &mut parts {
            unwrap_items(p, &known);
        }
        let mut new = Vec::new();
        let mut paths: HashSet<String> = parts.iter().map(|p| p.path.clone()).collect();
        for p in &mut parts {
            for m in module_files(&p.decls, &p.path, &p.dir) {
                for (path, dir) in m.files {
                    if !p.done.insert(path.clone()) || !paths.insert(path.clone()) {
                        continue;
                    }
                    if let Some((decls, outline)) = load(&path)? {
                        new.push(Part {
                            path,
                            dir,
                            decls,
                            outline,
                            done: HashSet::new(),
                        });
                    }
                }
            }
        }
        if new.is_empty() {
            break;
        }
        parts.append(&mut new);
    }
    let mut all = Fixed::new();
    for p in &mut parts {
        all.append(&mut p.outline.fixed);
    }
    let mut unknown = parts.iter().flat_map(|p| &p.outline.unknown);
    if !unknown.any(|n| all.contains_key(n)) {
        all.clear();
    }
    out.files = parts
        .into_iter()
        .map(|p| (p.path, shorten(&p.decls)))
        .collect();
    let scopes = out.files.iter().flat_map(|(_, d)| &d.scopes);
    if scopes.map(|s| s.items.len()).sum::<usize>() > MANY_ITEMS && gives_no_trait(&out) {
        out.no_traits = true;
        out.files = vec![(out.lib.clone(), empty_file())];
    }
    Some((out, all))
}

/// True when no path into the crate can lead to a trait. Then the names of
/// its items tell a lookup nothing.
fn gives_no_trait(facts: &CrateFacts) -> bool {
    const DOUBT: u32 = WORD_USE | WORD_TRAIT | WORD_ANY;
    let defs = facts.files.iter().flat_map(|(_, d)| {
        let names = d.macros.iter().map(|m| m.name);
        names.map(|n| d.names[n as usize].as_str())
    });
    let defs: HashSet<&str> = defs.collect();
    facts.files.iter().all(|(_, d)| {
        let name = |n: &u32| d.names[*n as usize].as_str();
        let outside = |u: &UseDecl| {
            let path: Vec<&str> = u.path.iter().map(name).collect();
            let own = !facts
                .deps
                .iter()
                .any(|(dep, _)| path.contains(&dep.as_str()));
            own && match path[0] {
                "" => false,
                "std" | "core" | "alloc" => table()
                    .find(&path.join("::"))
                    .is_some_and(|(kind, _)| kind == StdKind::Type),
                _ => true,
            }
        };
        let known = |n: &u32| defs.contains(name(n)) || table().is_macro(name(n));
        let calls = d.scopes.iter().flat_map(|s| &s.macros);
        let mut uses = d.scopes.iter().flat_map(|s| &s.uses);
        d.traits.is_empty()
            && d.macros
                .iter()
                .all(|m| m.words & DOUBT == 0 && m.calls.iter().all(known))
            && calls.into_iter().all(|m| {
                let names = m.path.last().into_iter().chain(&m.calls);
                m.words & DOUBT == 0 && names.into_iter().all(known)
            })
            && uses.all(|u| u.vis != Vis::Public || outside(u))
    })
}

fn empty_file() -> Decls {
    let mut parser = Parser::new();
    let _ = parser.set_language(&tree_sitter_rust::LANGUAGE.into());
    parser.parse("", None).map_or_else(Decls::default, |tree| {
        extract_outline(tree.root_node(), "", &mut parser, &Fixed::new()).0
    })
}

/// The macros of a crate that take whole items only, in each definition.
fn item_macros(parts: &[Part]) -> HashSet<String> {
    let mut all: HashMap<&str, bool> = HashMap::new();
    for (name, items) in parts.iter().flat_map(|p| &p.outline.item_macros) {
        *all.entry(name).or_insert(true) &= items;
    }
    let good = all.into_iter().filter(|x| x.1);
    good.map(|x| x.0.to_string()).collect()
}

/// Moves the items in the arguments of a known item macro to the scope of
/// the call. The macro can leave an item out, so each one gets a `cfg`.
fn unwrap_items(p: &mut Part, known: &HashSet<String>) {
    let d = &mut p.decls;
    let waiting = std::mem::take(&mut p.outline.wrapped);
    let mut moved: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut spent: Vec<(u32, u32)> = Vec::new();
    // An outer call comes after the calls inside it.
    for mut w in waiting.into_iter().rev() {
        if let Some((scope, shift)) = moved.get(&w.scope) {
            w.scope = *scope;
            w.call += shift;
        }
        let call = &d.scopes[w.scope as usize].macros[w.call as usize];
        let name = call
            .path
            .last()
            .map_or("", |n| d.names[*n as usize].as_str());
        let branches = name == "cfg_if";
        if !w.sure && !branches && !known.contains(name) {
            p.outline.wrapped.push(w);
            continue;
        }
        if w.sure || branches {
            spent.push((w.scope, w.call));
        } else {
            let call = &mut d.scopes[w.scope as usize].macros[w.call as usize];
            call.words = 0;
            call.calls.clear();
        }
        let empty = crate::types::ScopeDecl {
            parent: Some(w.scope),
            block: false,
            cfg: true,
            uses: Vec::new(),
            files: Vec::new(),
            macros: Vec::new(),
            items: Vec::new(),
            leaks: Vec::new(),
            typed: Vec::new(),
        };
        let mut from = std::mem::replace(&mut d.scopes[w.inner as usize], empty);
        let to = &mut d.scopes[w.scope as usize];
        moved.insert(w.inner, (w.scope, to.macros.len() as u32));
        let files = to.files.len() as u32;
        for i in &mut from.items {
            i.cfg |= !w.sure;
            if let ItemKind::File(n) = &mut i.kind {
                *n += files;
            }
        }
        from.uses.iter_mut().for_each(|u| u.cfg |= !w.sure);
        to.items.append(&mut from.items);
        to.uses.append(&mut from.uses);
        to.files.append(&mut from.files);
        to.macros.append(&mut from.macros);
        to.leaks.append(&mut from.leaks);
        let place = |s: &mut u32| {
            if *s == w.inner {
                *s = w.scope;
            }
        };
        d.scopes
            .iter_mut()
            .flat_map(|s| &mut s.parent)
            .for_each(place);
        d.traits.iter_mut().for_each(place);
        d.fns.iter_mut().for_each(|f| place(&mut f.scope));
        d.macros.iter_mut().for_each(|m| place(&mut m.scope));
    }
    // From the back, so that each place stays right.
    spent.sort_unstable();
    for (scope, call) in spent.into_iter().rev() {
        d.scopes[scope as usize].macros.remove(call as usize);
        for w in &mut p.outline.wrapped {
            if w.scope == scope && w.call > call {
                w.call -= 1;
            }
        }
    }
    p.outline.wrapped.reverse();
}

/// True for a name such as `SIG_IGN`. By convention it is no type and no
/// module, and no lookup needs it.
fn is_constant(name: &str) -> bool {
    name.contains('_') && !name.contains(|c: char| c.is_lowercase())
}

/// Keeps only the parts of a file that a lookup of a type or a trait reads.
fn shorten(d: &Decls) -> Decls {
    let mut names = Interner::default();
    let keep = |n: &u32| !is_constant(&d.names[*n as usize]);
    // A lower-case value is never taken for a trait.
    let upper = |n: &u32| d.names[*n as usize].starts_with(|c: char| c.is_uppercase());
    let mut name = |n: &u32| names.get(&d.names[*n as usize]);
    let mut out = Decls {
        exports: d.exports,
        traits: d.traits.clone(),
        ..Decls::default()
    };
    for s in &d.scopes {
        let mut s = s.clone();
        s.typed.clear();
        s.leaks.iter_mut().for_each(|n| *n = name(n));
        s.files.iter_mut().for_each(|f| f.0 = name(&f.0));
        for u in &mut s.uses {
            u.path.iter_mut().for_each(|n| *n = name(n));
            u.local = name(&u.local);
        }
        for m in &mut s.macros {
            m.path.iter_mut().for_each(|n| *n = name(n));
            m.calls.iter_mut().for_each(|n| *n = name(n));
            m.names.retain(keep);
            m.names.iter_mut().for_each(|n| *n = name(n));
        }
        let items = s.items.iter().filter(|i| match i.kind {
            ItemKind::Fn(_) | ItemKind::Const(_) => keep(&i.name) && upper(&i.name),
            _ => true,
        });
        let items = items.map(|i| {
            let kind = match i.kind {
                ItemKind::Fn(_) | ItemKind::Const(_) => ItemKind::Value,
                ItemKind::Adt(_) | ItemKind::Alias(_) => ItemKind::Type,
                kind => kind,
            };
            Item {
                name: name(&i.name),
                kind,
                ..i.clone()
            }
        });
        s.items = items.collect();
        out.scopes.push(s);
    }
    for f in d.fns.iter().filter(|f| matches!(f.owner, Owner::Trait(_))) {
        let mut f = f.clone();
        f.name = name(&f.name);
        (f.generics, f.params, f.ret) = (Vec::new(), Vec::new(), None);
        out.fns.push(f);
    }
    for m in &d.macros {
        let mut m = m.clone();
        m.name = name(&m.name);
        m.calls.iter_mut().for_each(|n| *n = name(n));
        m.inner.iter_mut().for_each(|n| *n = name(n));
        m.names.retain(keep);
        m.names.iter_mut().for_each(|n| *n = name(n));
        m.heads.iter_mut().for_each(|n| *n = name(n));
        out.macros.push(m);
    }
    out.names = names.names;
    out
}

// The store.

/// Where the crate sources are, and which versions the repo takes.
pub struct CrateSource {
    /// The directories that hold one directory for each crate version.
    registries: Vec<PathBuf>,
    pub locks: Locks,
    /// The file that keeps the facts of the crates.
    cache: Option<PathBuf>,
    /// True when this run can write the cache file.
    write: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    stamp: String,
    crates: BTreeMap<String, String>,
}

type Memo = Mutex<HashMap<(PathBuf, String), Arc<CrateFacts>>>;

/// The facts of this process, for a server that links again and again.
fn memo() -> &'static Memo {
    static MEMO: OnceLock<Memo> = OnceLock::new();
    MEMO.get_or_init(Memo::default)
}

/// The registry directories of this machine. None when the user turns the
/// reading off.
fn registries() -> Vec<PathBuf> {
    let off = std::env::var_os(sieve_core::product().env_var("NO_CRATES"));
    if off.is_some_and(|v| !v.is_empty() && v != "0") {
        return Vec::new();
    }
    let home = std::env::var_os("CARGO_HOME").filter(|v| !v.is_empty());
    let home = home.map(PathBuf::from).or_else(|| {
        let user = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        Some(PathBuf::from(user?).join(".cargo"))
    });
    let Some(all) = home.and_then(|h| fs::read_dir(h.join("registry").join("src")).ok()) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = all
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            // The names of the crates.io index, new and old.
            name.starts_with("index.crates.io-") || name.starts_with("github.com-")
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// The crates that a build read, ready for the world of the link step.
#[derive(Default)]
pub struct FarCrates {
    /// Each file with the key of its crate before its path.
    pub files: Vec<(String, Decls)>,
    pub crates: Vec<FarCrate>,
}

/// One crate that is not in the repo.
pub struct FarCrate {
    /// Its directory is the key of the crate.
    pub package: RustPackage,
    pub macros_only: bool,
    pub no_traits: bool,
}

impl CrateSource {
    /// The sources of this machine. `cache_dir` holds the cache file.
    pub fn of_machine(locks: Locks, cache_dir: Option<&Path>, write: bool) -> Self {
        let registries = if locks.0.is_empty() {
            Vec::new()
        } else {
            registries()
        };
        Self::new(locks, registries, cache_dir, write)
    }

    pub fn new(
        locks: Locks,
        registries: Vec<PathBuf>,
        cache_dir: Option<&Path>,
        write: bool,
    ) -> Self {
        let stamp = crate::extractor_stamp();
        CrateSource {
            registries,
            locks,
            cache: cache_dir.map(|d| d.join(format!("crates.{stamp}.json"))),
            write,
        }
    }

    /// Reads each crate that a file of the repo names, and each crate that
    /// one of those gives on. `named` tells if a name is in the repo.
    pub fn load(&self, packages: &[RustPackage], named: impl Fn(&str) -> bool) -> FarCrates {
        let mut out = FarCrates::default();
        if self.registries.is_empty() {
            return out;
        }
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let externs = packages
            .iter()
            .flat_map(|p| p.externs.values().chain([&p.dev_externs]));
        let mut next: VecDeque<String> = VecDeque::new();
        for (name, key) in externs.flatten() {
            let key = key
                .as_ref()
                .filter(|k| k.starts_with(MARK) && *k != OFF && named(name));
            if let Some(key) = key.filter(|k| seen.insert((*k).clone())) {
                next.push_back(key.clone());
            }
        }
        let mut store = Store::open(self);
        while !next.is_empty() && out.crates.len() < MAX_CRATES {
            let keys: Vec<String> = next.drain(..).collect();
            for (key, facts) in keys.iter().zip(store.get(&keys)) {
                let Some(facts) = facts else { continue };
                let deps = self.externs(key, &facts);
                let given: BTreeSet<&str> = given_on(&facts);
                for (_, dep) in deps.iter().filter(|(n, _)| given.contains(n.as_str())) {
                    if let Some(dep) =
                        (dep.as_ref()).filter(|k| *k != OFF && seen.insert((*k).clone()))
                    {
                        next.push_back(dep.clone());
                    }
                }
                let root = format!("{key}/{}", facts.lib);
                let files = facts.files.iter();
                out.files
                    .extend(files.map(|(p, d)| (format!("{key}/{p}"), d.clone())));
                out.crates.push(FarCrate {
                    package: RustPackage {
                        dir: key.clone(),
                        name: facts.lib_name.clone(),
                        edition: facts.edition as u16,
                        roots: vec![root.clone()],
                        externs: BTreeMap::from([(root, deps)]),
                        dev_externs: BTreeMap::new(),
                    },
                    macros_only: facts.macros_only,
                    no_traits: facts.no_traits,
                });
            }
        }
        store.save();
        out
    }

    /// The crates that the crate `key` sees by name.
    fn externs(&self, key: &str, facts: &CrateFacts) -> BTreeMap<String, Option<String>> {
        let locked = self.locks.of_crate(key);
        let mut out: BTreeMap<String, Option<String>> = BTreeMap::new();
        for (name, package) in &facts.deps {
            let dep = locked.as_ref().and_then(|l| l.key(package));
            out.entry(name.clone())
                .and_modify(|old| {
                    if *old != dep {
                        *old = None;
                    }
                })
                .or_insert(dep);
        }
        out
    }
}

/// The names that can start a path which the crate gives on to its users, or
/// the path of a macro that makes items.
fn given_on(facts: &CrateFacts) -> BTreeSet<&str> {
    let mut out = BTreeSet::new();
    let mut called = HashSet::new();
    for (_, d) in &facts.files {
        let uses = d.scopes.iter().flat_map(|s| &s.macros);
        let uses = uses.flat_map(|m| m.path.iter().chain(&m.calls));
        let defs = d.macros.iter();
        let defs = defs.flat_map(|m| m.calls.iter().chain(&m.inner));
        called.extend(uses.chain(defs).map(|n| d.names[*n as usize].as_str()));
    }
    for (_, d) in &facts.files {
        for u in d.scopes.iter().flat_map(|s| &s.uses) {
            let last = u.path.last().map(|n| d.names[*n as usize].as_str());
            if last.is_some_and(|n| called.contains(n)) {
                out.insert(d.names[u.path[0] as usize].as_str());
            }
        }
    }
    out.extend(called);
    for (_, d) in &facts.files {
        let uses = d.scopes.iter().flat_map(|s| &s.uses);
        for u in uses.filter(|u| u.vis != Vis::Private || d.names[u.path[0] as usize].is_empty()) {
            let start = u.path.iter().map(|n| d.names[*n as usize].as_str());
            out.extend(start.take(2));
        }
    }
    out
}

/// The facts of the crates of one run: the memory of the process, then the
/// cache file, then the source.
struct Store<'s> {
    source: &'s CrateSource,
    file: Option<CacheFile>,
    used: BTreeSet<String>,
    changed: bool,
}

impl<'s> Store<'s> {
    fn open(source: &'s CrateSource) -> Self {
        Store {
            source,
            file: None,
            used: BTreeSet::new(),
            changed: false,
        }
    }

    fn file(&mut self) -> &mut CacheFile {
        self.file.get_or_insert_with(|| {
            let stamp = crate::extractor_stamp();
            let text = self.source.cache.as_ref().and_then(|p| fs::read(p).ok());
            let file = text.and_then(|t| serde_json::from_slice::<CacheFile>(&t).ok());
            let file = file.filter(|f| f.stamp == stamp);
            file.unwrap_or(CacheFile {
                stamp,
                crates: BTreeMap::new(),
            })
        })
    }

    fn get(&mut self, keys: &[String]) -> Vec<Option<Arc<CrateFacts>>> {
        let ids: Vec<&str> = keys
            .iter()
            .map(|k| k.split_once('/').map_or("", |x| x.1))
            .collect();
        let roots = |id: &str| {
            let dirs = self.source.registries.iter().map(|r| r.join(id));
            dirs.into_iter().find(|d| d.is_dir())
        };
        let places: Vec<Option<PathBuf>> = ids.iter().map(|id| roots(id)).collect();
        let mut out: Vec<Option<Arc<CrateFacts>>> = vec![None; keys.len()];
        let mut open = Vec::new();
        for (i, id) in ids.iter().enumerate() {
            let Some(place) = &places[i] else { continue };
            self.used.insert((*id).to_string());
            let memo_key = (place.clone(), (*id).to_string());
            let known = memo().lock().ok().and_then(|m| m.get(&memo_key).cloned());
            out[i] = known.or_else(|| {
                let facts = from_text::<CrateFacts>(self.file().crates.get(*id)?)?;
                Some(Arc::new(facts))
            });
            if out[i].is_none() {
                open.push(i);
            }
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let queue = Mutex::new(open.iter());
        let read: Mutex<Vec<(usize, Option<CrateFacts>)>> = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..threads.min(open.len()) {
                scope.spawn(|| {
                    crate::deep::with_stack(|| loop {
                        let Some(i) = queue.lock().ok().and_then(|mut q| q.next()) else {
                            return;
                        };
                        let facts = places[*i].as_ref().and_then(|p| read_crate(p));
                        if let Ok(mut r) = read.lock() {
                            r.push((*i, facts));
                        }
                    });
                });
            }
        });
        for (i, facts) in read.into_inner().unwrap_or_default() {
            let Some(facts) = facts else { continue };
            self.file()
                .crates
                .insert(ids[i].to_string(), to_text(&facts));
            self.changed = true;
            out[i] = Some(Arc::new(facts));
        }
        if let Ok(mut m) = memo().lock() {
            for (i, facts) in out.iter().enumerate() {
                if let (Some(f), Some(place)) = (facts, &places[i]) {
                    m.insert((place.clone(), ids[i].to_string()), Arc::clone(f));
                }
            }
        }
        out
    }

    /// Writes the cache file when this run read a new crate. A failure only
    /// makes the next run read the crate again.
    fn save(self) {
        let (Some(path), Some(mut file), true) = (
            &self.source.cache,
            self.file,
            self.changed && self.source.write,
        ) else {
            return;
        };
        file.crates.retain(|id, _| self.used.contains(id));
        let Some(dir) = path.parent() else { return };
        let tmp = dir.join(format!(".crates-tmp-{}", std::process::id()));
        let done = fs::create_dir_all(dir).is_ok()
            && serde_json::to_vec(&file).is_ok_and(|t| fs::write(&tmp, t).is_ok())
            && fs::rename(&tmp, path).is_ok();
        if done {
            let _ = crate::cache::prune(dir, "crates.");
        }
    }
}

#[cfg(test)]
#[path = "rust_crates_tests.rs"]
mod tests;
