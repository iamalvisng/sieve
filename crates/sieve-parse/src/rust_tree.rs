//! Reads the Cargo manifests: the packages of a repo, their target root
//! files, and the crates that each root file sees by name.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::rust_crates::Locks;

/// One Cargo package: its directory, its name, its edition and its target
/// root files, all relative to the repo root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustPackage {
    /// The package directory (posix, `""` for the repo root).
    pub dir: String,
    /// The `[package] name`.
    pub name: String,
    /// The edition year; 2015 when the manifest names none.
    pub edition: u16,
    /// The target root files (`src/lib.rs`, `src/bin/*.rs`, `tests/*.rs`, ...).
    pub roots: Vec<String>,
    /// The crates each root file sees by name: the lib root file of the
    /// crate, the key of a locked crate version (see `rust_crates.rs`), or
    /// `None` when the name is blocked.
    pub externs: BTreeMap<String, BTreeMap<String, Option<String>>>,
    /// The crates of `[dev-dependencies]`. In a library, only its test
    /// code can name them.
    pub dev_externs: BTreeMap<String, Option<String>>,
}

/// Which table of a manifest holds a dependency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DepScope {
    Normal,
    Dev,
    Build,
    Workspace,
}

/// One dependency entry as the line scanner reads it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Dep {
    scope: DepScope,
    key: String,
    path: Option<String>,
    workspace: bool,
    /// A rename, a target table, or an entry the scanner cannot read.
    blocked: bool,
    /// An entry the scanner cannot read.
    unreadable: bool,
    /// The name of the package, when the key is another one.
    package: Option<String>,
}

impl Dep {
    /// The name in the code and the name of the package.
    fn names(&self) -> (String, &str) {
        let name = self.package.as_deref().unwrap_or(&self.key);
        (self.key.replace('-', "_"), name)
    }
}

/// What the line scanner reads from one `Cargo.toml`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Manifest {
    is_package: bool,
    name: Option<String>,
    edition: EditionSpec,
    paths: Vec<String>,
    /// Each declared target path with its kind.
    path_kinds: Vec<(String, &'static str)>,
    lib_name: Option<String>,
    /// True for a crate of procedural macros. It exports nothing else.
    macros_only: bool,
    /// True when the manifest has a `[workspace]` table.
    is_workspace: bool,
    deps: Vec<Dep>,
    default_build: bool,
    /// Target kinds whose auto-discovery the manifest turns off.
    auto_off: Vec<&'static str>,
    ws_edition: Option<u16>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum EditionSpec {
    #[default]
    Unset,
    Year(u16),
    Workspace,
}

/// Cuts the comment off one line. Gives the text and its net bracket depth,
/// or `None` for a string that does not close on the line.
fn scan_line(line: &str) -> Option<(String, i32)> {
    let mut out = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut depth = 0;
    for c in line.chars() {
        if let Some(q) = quote {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' && q == '"' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                out.push(c);
            }
            '#' => break,
            '[' | '{' => {
                depth += 1;
                out.push(c);
            }
            ']' | '}' => {
                depth -= 1;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    quote.is_none().then_some((out, depth))
}

fn string_value(v: &str) -> Option<String> {
    let v = v.trim();
    let quoted = v.len() >= 2
        && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')));
    quoted.then(|| v[1..v.len() - 1].to_string())
}

/// Reads one `Cargo.toml`. Gives `None` when a line is unreadable, which
/// voids the package.
pub(crate) fn parse_manifest(text: &str) -> Option<Manifest> {
    let mut m = Manifest {
        default_build: true,
        ..Manifest::default()
    };
    let mut section = String::new();
    let mut open = 0;
    let mut multi: Option<&str> = None;
    for line in text.lines() {
        if let Some(delim) = multi {
            if line.contains(delim) {
                multi = None;
            }
            continue;
        }
        // A multi-line string holds no key this scanner needs.
        let triple = ["\"\"\"", "'''"].into_iter().find(|d| line.contains(*d));
        if let Some(delim) = triple {
            if line.matches(delim).count() % 2 == 1 {
                multi = Some(delim);
            }
            continue;
        }
        let (line, delta) = scan_line(line)?;
        if open > 0 {
            open += delta;
            continue;
        }
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('[') {
            if !t.ends_with(']') || delta != 0 {
                return None;
            }
            section = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            m.is_package |= section == "package";
            m.is_workspace |= section == "workspace";
            continue;
        }
        let (key, value) = t.split_once('=')?;
        let (key, value) = (key.trim(), value.trim());
        open = delta;
        if open < 0 {
            return None;
        }
        read_entry(&mut m, &section, key, value)?;
    }
    Some(m)
}

fn read_entry(m: &mut Manifest, section: &str, key: &str, value: &str) -> Option<()> {
    match section {
        "" => return None,
        "package" => match key {
            "name" => m.name = Some(string_value(value)?),
            "edition" => {
                let compact: String = value.chars().filter(|c| !c.is_whitespace()).collect();
                m.edition = if compact == "{workspace=true}" {
                    EditionSpec::Workspace
                } else {
                    EditionSpec::Year(string_value(value)?.parse().ok()?)
                };
            }
            "edition.workspace" => m.edition = EditionSpec::Workspace,
            "build" if value == "false" => m.default_build = false,
            "build" => {
                m.default_build = false;
                let p = string_value(value)?;
                m.paths.push(p.clone());
                m.path_kinds.push((p, "build"));
            }
            "autolib" | "autobins" | "autotests" | "autoexamples" | "autobenches"
                if value == "false" =>
            {
                m.auto_off.push(match key {
                    "autolib" => "lib",
                    "autobins" => "bin",
                    "autotests" => "test",
                    "autoexamples" => "example",
                    _ => "bench",
                });
            }
            _ => {}
        },
        "lib" | "bin" | "test" | "example" | "bench" if key == "path" => {
            let p = string_value(value)?;
            m.paths.push(p.clone());
            let kind = match section {
                "lib" => "lib",
                "bin" => "bin",
                "test" => "test",
                "example" => "example",
                _ => "bench",
            };
            m.path_kinds.push((p, kind));
        }
        "lib" if matches!(key, "proc-macro" | "proc_macro") => m.macros_only = value == "true",
        "lib" if key == "name" => m.lib_name = Some(string_value(value)?),
        "workspace.package" if key == "edition" => m.ws_edition = string_value(value)?.parse().ok(),
        _ => {
            if let Some((scope, in_name, target)) = dep_section(section) {
                read_dep(m, scope, in_name, target, key, value);
            }
        }
    }
    Some(())
}

/// Reads a dependency table name. Gives its scope, the dependency key when
/// the name is `<table>.<key>`, and whether it is a `target.` table.
fn dep_section(section: &str) -> Option<(DepScope, Option<&str>, bool)> {
    const TABLES: [(&str, DepScope); 4] = [
        ("dependencies", DepScope::Normal),
        ("dev-dependencies", DepScope::Dev),
        ("build-dependencies", DepScope::Build),
        ("workspace.dependencies", DepScope::Workspace),
    ];
    let target = section.starts_with("target.");
    for (name, scope) in TABLES {
        let rest = if target {
            let dotted = format!(".{name}");
            match section.rfind(&dotted) {
                Some(at) if scope != DepScope::Workspace => &section[at + dotted.len()..],
                _ => continue,
            }
        } else {
            match section.strip_prefix(name) {
                Some(rest) => rest,
                None => continue,
            }
        };
        if rest.is_empty() {
            return Some((scope, None, target));
        }
        if let Some(k) = rest.strip_prefix('.') {
            return Some((scope, Some(unquote(k)), target));
        }
    }
    None
}

fn unquote(k: &str) -> &str {
    k.trim().trim_matches(|c| c == '"' || c == '\'')
}

/// Splits an inline table body at the commas outside quotes and brackets.
fn split_top(body: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0, 0);
    let mut quote: Option<char> = None;
    for (i, c) in body.char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth -= 1,
            (None, ',') if depth == 0 => {
                out.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&body[start..]);
    out
}

/// Records one line of a dependency table. A shape the scanner cannot
/// read blocks the dependency, which only loses an edge.
fn read_dep(
    m: &mut Manifest,
    scope: DepScope,
    in_name: Option<&str>,
    target: bool,
    key: &str,
    value: &str,
) {
    let (name, attr) = match in_name {
        Some(n) => (n, Some(key)),
        None => match key.split_once('.') {
            Some((n, a)) => (unquote(n), Some(a.trim())),
            None => (unquote(key), None),
        },
    };
    let at = match m
        .deps
        .iter()
        .position(|d| d.scope == scope && d.key == name)
    {
        Some(at) => at,
        None => {
            m.deps.push(Dep {
                scope,
                key: name.to_string(),
                path: None,
                workspace: false,
                blocked: target,
                unreadable: false,
                package: None,
            });
            m.deps.len() - 1
        }
    };
    if target {
        m.deps[at].blocked = true;
    }
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    match attr {
        Some(a) => pairs.push((a, value)),
        None if value.starts_with('{') && value.ends_with('}') => {
            let body = &value[1..value.len() - 1];
            for part in split_top(body).into_iter().filter(|p| !p.trim().is_empty()) {
                match part.split_once('=') {
                    Some((k, v)) => pairs.push((k.trim(), v.trim())),
                    None => m.deps[at].unreadable = true,
                }
            }
        }
        None if value.starts_with('{') => m.deps[at].unreadable = true,
        None => {}
    }
    let dep = &mut m.deps[at];
    for (k, v) in pairs {
        match k {
            "path" => match string_value(v) {
                Some(p) => dep.path = Some(p),
                None => dep.unreadable = true,
            },
            "workspace" => dep.workspace = v == "true",
            "package" => {
                dep.blocked = true;
                dep.package = string_value(v);
                dep.unreadable |= dep.package.is_none();
            }
            _ => {}
        }
    }
    dep.blocked |= dep.unreadable;
}

/// Joins two posix paths; an empty left side gives the right side.
fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_string()
    } else {
        format!("{a}/{b}")
    }
}

/// Removes `.` and `..` segments; `None` when the path leaves the repo.
fn normalize(path: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            s => out.push(s),
        }
    }
    Some(out.join("/"))
}

/// The package directories whose target root pattern matches file `f`,
/// each with the target kind.
fn target_dirs(f: &str) -> Vec<(String, &'static str)> {
    let parts: Vec<&str> = f.split('/').collect();
    let n = parts.len();
    let dir = |k: usize| parts[..n - k].join("/");
    let last = parts[n - 1];
    let mut out = Vec::new();
    if n >= 2 && parts[n - 2] == "src" && (last == "lib.rs" || last == "main.rs") {
        out.push((dir(2), if last == "lib.rs" { "lib" } else { "bin" }));
    }
    if n >= 3 && parts[n - 3] == "src" && parts[n - 2] == "bin" {
        out.push((dir(3), "bin"));
    }
    if n >= 4 && parts[n - 4] == "src" && parts[n - 3] == "bin" && last == "main.rs" {
        out.push((dir(4), "bin"));
    }
    for (t, kind) in [
        ("tests", "test"),
        ("examples", "example"),
        ("benches", "bench"),
    ] {
        if n >= 2 && parts[n - 2] == t {
            out.push((dir(2), kind));
        }
        if n >= 3 && parts[n - 3] == t && last == "main.rs" {
            out.push((dir(3), kind));
        }
    }
    if last == "build.rs" {
        out.push((dir(1), "build"));
    }
    out
}

/// Builds the crate table from every `Cargo.toml` text (given with its
/// directory) and the repo file list. A manifest with an unreadable line, or
/// with no `[package]`, gives no package.
///
/// `locks` tells the version of each crate that is not in the repo.
pub fn packages(
    manifests: &[(String, String)],
    files: &[String],
    locks: &Locks,
) -> Vec<RustPackage> {
    let parsed: Vec<(&str, Manifest)> = manifests
        .iter()
        .filter_map(|(dir, text)| parse_manifest(text).map(|m| (dir.as_str(), m)))
        .collect();
    let file_set: HashSet<&str> = files.iter().map(String::as_str).collect();
    let mut pkgs: PkgMap = HashMap::new();
    for (dir, m) in &parsed {
        let (true, Some(name)) = (m.is_package, m.name.clone()) else {
            continue;
        };
        let edition = match m.edition {
            EditionSpec::Year(y) => y,
            EditionSpec::Unset => 2015,
            EditionSpec::Workspace => parsed
                .iter()
                .filter(|(d, w)| {
                    w.ws_edition.is_some()
                        && (d.is_empty() || *dir == *d || dir.starts_with(&format!("{d}/")))
                })
                .max_by_key(|(d, _)| d.len())
                .and_then(|(_, w)| w.ws_edition)
                .unwrap_or(2015),
        };
        let mut roots = BTreeMap::new();
        for (p, kind) in &m.path_kinds {
            if let Some(f) = normalize(&join(dir, p)).filter(|f| file_set.contains(f.as_str())) {
                roots.entry(f).or_insert(*kind);
            }
        }
        let pkg = RustPackage {
            dir: (*dir).to_string(),
            name,
            edition,
            roots: Vec::new(),
            externs: BTreeMap::new(),
            dev_externs: BTreeMap::new(),
        };
        pkgs.insert(dir, (pkg, m, roots));
    }
    for f in files.iter().filter(|f| f.ends_with(".rs")) {
        for (d, kind) in target_dirs(f) {
            if let Some((_, m, roots)) = pkgs.get_mut(d.as_str()) {
                let off = m.auto_off.contains(&kind) || (kind == "build" && !m.default_build);
                if !off {
                    roots.entry(f.clone()).or_insert(kind);
                }
            }
        }
    }
    let libs = lib_table(&pkgs);
    let mut out: Vec<RustPackage> = pkgs
        .iter()
        .map(|(dir, (pkg, m, roots))| {
            let mut pkg = pkg.clone();
            pkg.roots = roots.keys().cloned().collect();
            let deps = locks.of_member(dir, &pkg.name);
            let deps = |name: &str| deps.as_ref()?.key(name);
            pkg.dev_externs = externs_of(dir, m, "test", &libs, &parsed, &deps);
            for (root, kind) in roots {
                let seen = externs_of(dir, m, kind, &libs, &parsed, &deps);
                pkg.externs.insert(root.clone(), seen);
            }
            pkg
        })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

/// Each package with a lib target: its directory, lib name and lib root.
type LibTable = Vec<(String, String, String)>;

type PkgMap<'a> = HashMap<&'a str, (RustPackage, &'a Manifest, BTreeMap<String, &'static str>)>;

fn lib_table(pkgs: &PkgMap) -> LibTable {
    let mut libs = Vec::new();
    for (dir, (pkg, m, roots)) in pkgs {
        let root = roots.iter().find(|(_, k)| **k == "lib").map(|(f, _)| f);
        let Some(root) = root else { continue };
        let name = m
            .lib_name
            .clone()
            .unwrap_or_else(|| pkg.name.replace('-', "_"));
        libs.push(((*dir).to_string(), name, root.clone()));
    }
    libs
}

/// The crates a target root of package `dir` sees by name. A name maps
/// to `None` when it is blocked: a rename, a registry crate, or no single
/// in-repo package with that lib name.
fn externs_of(
    dir: &str,
    m: &Manifest,
    kind: &str,
    libs: &LibTable,
    parsed: &[(&str, Manifest)],
    locked: &dyn Fn(&str) -> Option<String>,
) -> BTreeMap<String, Option<String>> {
    let allowed: &[DepScope] = match kind {
        "lib" | "bin" => &[DepScope::Normal],
        "build" => &[DepScope::Build],
        _ => &[DepScope::Normal, DepScope::Dev],
    };
    let mut seen: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut add = |name: String, root: Option<String>| {
        seen.entry(name)
            .and_modify(|old| {
                if *old != root {
                    *old = None;
                }
            })
            .or_insert(root);
    };
    for d in m.deps.iter().filter(|d| allowed.contains(&d.scope)) {
        let root = dep_root(dir, d, libs, parsed);
        let root = root.or_else(|| locked(outside_name(dir, d, parsed)?));
        add(d.names().0, root);
    }
    if matches!(kind, "bin" | "test" | "example" | "bench") {
        if let Some((_, name, root)) = libs.iter().find(|(d, _, _)| d == dir) {
            add(name.clone(), Some(root.clone()));
        }
    }
    seen
}

/// The entry of the workspace table that dependency `d` of package `dir`
/// takes, with the directory of the workspace.
fn workspace_dep<'m>(
    dir: &str,
    d: &Dep,
    parsed: &'m [(&'m str, Manifest)],
) -> Option<(&'m str, &'m Dep)> {
    parsed
        .iter()
        .filter(|(_, w)| w.is_workspace)
        .filter(|(wd, _)| wd.is_empty() || dir == *wd || dir.starts_with(&format!("{wd}/")))
        .filter_map(|(wd, w)| {
            let mut deps = w.deps.iter();
            let dep = deps.find(|x| x.scope == DepScope::Workspace && x.key == d.key)?;
            Some((*wd, dep))
        })
        .max_by_key(|(wd, _)| wd.len())
}

/// The package name of a dependency that is not in the repo.
fn outside_name<'m>(dir: &str, d: &'m Dep, parsed: &'m [(&'m str, Manifest)]) -> Option<&'m str> {
    let from = if d.workspace {
        workspace_dep(dir, d, parsed)?.1
    } else {
        d
    };
    (!d.unreadable && !from.unreadable && from.path.is_none()).then(|| from.names().1)
}

/// What the manifest of a crate in the registry says.
pub struct CrateManifest {
    pub edition: u16,
    pub macros_only: bool,
    /// The path of the lib root file and the name of the lib.
    pub lib: String,
    pub lib_name: String,
    /// Each dependency of the library: its name in the code and its package.
    pub deps: Vec<(String, String)>,
}

/// Reads the manifest of a crate in the registry.
pub fn crate_manifest(text: &str) -> Option<CrateManifest> {
    let m = parse_manifest(text)?;
    let lib = m.path_kinds.iter().find(|(_, kind)| *kind == "lib");
    let deps = m.deps.iter();
    let deps = deps.filter(|d| d.scope == DepScope::Normal && !d.unreadable);
    let mut deps: Vec<(String, String)> = deps
        .map(|d| (d.names().0, d.names().1.to_string()))
        .collect();
    deps.sort();
    deps.dedup();
    Some(CrateManifest {
        edition: match m.edition {
            EditionSpec::Year(y) => y,
            EditionSpec::Unset => 2015,
            EditionSpec::Workspace => return None,
        },
        macros_only: m.macros_only,
        lib: normalize(lib.map_or("src/lib.rs", |(p, _)| p))?,
        lib_name: m.lib_name.or(m.name)?.replace('-', "_"),
        deps,
    })
}

/// The lib root file that dependency `d` of package `dir` names, if exactly
/// one in-repo package with that lib name sits at the `path`.
fn dep_root(dir: &str, d: &Dep, libs: &LibTable, parsed: &[(&str, Manifest)]) -> Option<String> {
    if d.blocked {
        return None;
    }
    let (base, path) = if d.workspace {
        let (wdir, w) = workspace_dep(dir, d, parsed)?;
        if w.blocked {
            return None;
        }
        (wdir, w.path.as_ref()?)
    } else {
        (dir, d.path.as_ref()?)
    };
    let target = normalize(&join(base, path))?;
    let name = d.key.replace('-', "_");
    let mut named = libs.iter().filter(|(_, n, _)| *n == name);
    match (named.next(), named.next()) {
        (Some((ldir, _, root)), None) if *ldir == target => Some(root.clone()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "rust_tree_tests.rs"]
mod tests;
