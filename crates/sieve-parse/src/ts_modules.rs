//! The repo file that a non-relative TS or JS import names: `paths` and
//! `baseUrl` of the nearest `tsconfig.json`, the `imports` of the nearest
//! `package.json`, and the packages of the workspace.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::rename::parse_jsonc;

/// How deep an `extends` chain may go.
const MAX_EXTENDS: usize = 16;

/// The module options of one config file.
#[derive(Debug, Clone, Default, PartialEq)]
struct Options {
    /// The directory of `baseUrl`, relative to the repo root.
    base: Option<String>,
    /// The `paths` patterns, each with its directories to try in order.
    paths: Option<Paths>,
}

/// One `paths` object, and the directory of the file that holds it.
#[derive(Debug, Clone, PartialEq)]
struct Paths {
    dir: String,
    patterns: Vec<(String, Vec<String>)>,
}

/// One `package.json`.
#[derive(Debug, Clone, Default)]
struct Package {
    dir: String,
    value: Value,
    /// The workspace config of the root names this package.
    member: bool,
}

/// The module facts of the TS and JS files of one repo.
#[derive(Debug, Default)]
pub struct TsModules {
    /// Directory to the options of the config file in it.
    configs: HashMap<String, Options>,
    /// Directory to the `package.json` in it.
    packages: HashMap<String, Package>,
    /// Package name to its directory. A name of 2 packages gives `None`.
    names: HashMap<String, Option<String>>,
}

/// Whether [`TsModules`] reads `rel`: an edit to it can change a link.
pub(crate) fn is_ts_config(rel: &str) -> bool {
    rel.ends_with(".json") && (rel.contains("tsconfig") || rel.contains("jsconfig"))
}

impl TsModules {
    /// Reads the config files under `files`. `globs` is the workspace config
    /// of the root.
    pub fn read(root: &Path, files: &[PathBuf], globs: Option<&[String]>) -> TsModules {
        let rels: Vec<String> = files.iter().map(|f| slash(f)).collect();
        let is_ts = |f: &String| {
            sieve_core::lang::lang_for_path(Path::new(f))
                .is_some_and(|l| matches!(l.grammar, "typescript" | "tsx"))
        };
        if !rels.iter().any(is_ts) {
            return TsModules::default();
        }
        let texts = rels
            .iter()
            .filter(|rel| is_ts_config(rel) || base_name(rel) == "package.json")
            .filter_map(|rel| Some((rel.clone(), fs::read_to_string(root.join(rel)).ok()?)))
            .collect();
        TsModules::build(texts, globs)
    }

    /// Builds the facts from the config files, as `(path, text)`.
    pub(crate) fn build(texts: Vec<(String, String)>, globs: Option<&[String]>) -> TsModules {
        let mut out = TsModules::default();
        let mut files: HashMap<String, Value> = HashMap::new();
        for (rel, text) in texts {
            let Some(value) = parse_jsonc(&text) else {
                continue;
            };
            if base_name(&rel) != "package.json" {
                files.insert(rel, value);
                continue;
            }
            let dir = dir_of(&rel).to_string();
            if let Some(name) = value.get("name").and_then(Value::as_str) {
                out.names
                    .entry(name.to_string())
                    .and_modify(|d| *d = None)
                    .or_insert_with(|| Some(dir.clone()));
            }
            let member = globs.is_some_and(|g| is_member(g, &dir));
            let package = Package {
                dir: dir.clone(),
                value,
                member,
            };
            out.packages.insert(dir, package);
        }
        let mut dirs: HashSet<&str> = HashSet::new();
        for rel in files.keys() {
            if matches!(base_name(rel), "tsconfig.json" | "jsconfig.json") {
                dirs.insert(dir_of(rel));
            }
        }
        for dir in dirs {
            let rel = ["tsconfig.json", "jsconfig.json"]
                .iter()
                .map(|name| join(dir, name).unwrap_or_default())
                .find(|rel| files.contains_key(rel));
            if let Some(rel) = rel {
                let options = out.options_of(&files, &rel, dir);
                out.configs.insert(dir.to_string(), options);
            }
        }
        out
    }

    /// The options of the config `rel`. A config with no paths of its own that
    /// only refers to other configs takes theirs, when they agree.
    fn options_of(&self, files: &HashMap<String, Value>, rel: &str, leaf: &str) -> Options {
        let own = self.load(files, rel, leaf, 0);
        if own != Options::default() {
            return own;
        }
        let refs = files.get(rel).and_then(|v| v.get("references"));
        let mut found: Vec<Options> = Vec::new();
        for item in refs.and_then(Value::as_array).into_iter().flatten() {
            let Some(path) = item.get("path").and_then(Value::as_str) else {
                continue;
            };
            let Some(path) = join(leaf, path) else {
                continue;
            };
            let file = [path.clone(), format!("{path}/tsconfig.json")]
                .into_iter()
                .find(|f| files.contains_key(f));
            // A folder of its own has its own config for its files.
            let Some(file) = file.filter(|f| dir_of(f) == leaf) else {
                continue;
            };
            let options = self.load(files, &file, leaf, 0);
            if options != Options::default() && !found.contains(&options) {
                found.push(options);
            }
        }
        match found.len() {
            1 => found.remove(0),
            _ => Options::default(),
        }
    }

    /// Reads `rel` and each config that it extends. `leaf` is the directory
    /// that `${configDir}` names.
    fn load(&self, files: &HashMap<String, Value>, rel: &str, leaf: &str, depth: usize) -> Options {
        let mut out = Options::default();
        let Some(value) = files.get(rel).filter(|_| depth <= MAX_EXTENDS) else {
            return out;
        };
        let dir = dir_of(rel);
        let parents: Vec<&str> = match value.get("extends") {
            Some(Value::String(one)) => vec![one.as_str()],
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        for parent in parents {
            let Some(file) = self.extended(files, dir, parent) else {
                continue;
            };
            let from = self.load(files, &file, leaf, depth + 1);
            out.base = from.base.or(out.base);
            out.paths = from.paths.or(out.paths);
        }
        let Some(options) = value.get("compilerOptions") else {
            return out;
        };
        if let Some(base) = options.get("baseUrl").and_then(Value::as_str) {
            out.base = place(dir, leaf, base);
        }
        if let Some(map) = options.get("paths").and_then(Value::as_object) {
            let patterns = map
                .iter()
                .map(|(key, dirs)| {
                    let dirs = dirs.as_array().into_iter().flatten();
                    let dirs = dirs.filter_map(Value::as_str).map(|d| {
                        match d.strip_prefix("${configDir}/") {
                            // From the root, so a base directory does not count.
                            Some(rest) => format!("/{}", join(leaf, rest).unwrap_or_default()),
                            None => d.to_string(),
                        }
                    });
                    (key.clone(), dirs.collect())
                })
                .collect();
            out.paths = Some(Paths {
                dir: dir.to_string(),
                patterns,
            });
        }
        out
    }

    /// The config file that `extends` names from the directory `dir`.
    fn extended(&self, files: &HashMap<String, Value>, dir: &str, name: &str) -> Option<String> {
        let path = if name.starts_with('.') {
            join(dir, name)?
        } else {
            let (package, rest) = split_package(name);
            let home = self.names.get(package)?.as_ref()?;
            join(home, rest)?
        };
        [
            path.clone(),
            format!("{path}.json"),
            join(&path, "tsconfig.json")?,
        ]
        .into_iter()
        .find(|f| files.contains_key(f))
    }

    /// The repo file that the import `spec` in the file `from` names. `probe`
    /// gives the file for a path with no extension.
    pub(crate) fn resolve(
        &self,
        from: &str,
        spec: &str,
        probe: &dyn Fn(&str) -> Option<String>,
    ) -> Option<String> {
        if spec.starts_with(['.', '/']) || spec.contains(':') {
            return None;
        }
        let config = ancestors(from).find_map(|d| self.configs.get(d));
        if let Some(config) = config {
            if let Some(hit) = config.resolve(spec, probe) {
                return Some(hit);
            }
        }
        let home = ancestors(from).find_map(|d| self.packages.get(d))?;
        if spec.starts_with('#') {
            let targets = map_targets(home.value.get("imports")?, spec);
            return one_file(&home.dir, &targets, probe);
        }
        let (name, rest) = split_package(spec);
        let package = self.packages.get(self.names.get(name)?.as_ref()?)?;
        // A package outside the workspace comes from the registry, so its
        // folder in the repo is not proven to be the same code.
        let inside = |p: &Package| p.member || p.dir.is_empty();
        if !package.member || !inside(home) {
            return None;
        }
        package.entry(rest, probe)
    }
}

impl Options {
    fn resolve(&self, spec: &str, probe: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        if let Some(paths) = &self.paths {
            let from = self.base.as_deref().unwrap_or(&paths.dir);
            // An exact key wins, else the key with the longest prefix.
            let best = paths
                .patterns
                .iter()
                .filter_map(|(key, dirs)| Some((star(key, spec)?, key, dirs)))
                .max_by_key(|(_, key, _)| match key.find('*') {
                    None => usize::MAX,
                    Some(at) => at,
                });
            if let Some((rest, _, dirs)) = best {
                for dir in dirs {
                    let dir = dir.replacen('*', rest, 1);
                    let path = match dir.strip_prefix('/') {
                        Some(path) => join("", path),
                        None => join(from, &dir),
                    };
                    if let Some(hit) = path.and_then(|p| probe(&p)) {
                        return Some(hit);
                    }
                }
            }
        }
        probe(&join(self.base.as_deref()?, spec)?)
    }
}

impl Package {
    /// The file for the path `rest` inside the package. A path that only a
    /// build makes (`dist/`) gives nothing.
    fn entry(&self, rest: &str, probe: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        if let Some(exports) = self.value.get("exports").filter(|v| !v.is_null()) {
            let key = match rest {
                "" => ".".to_string(),
                rest => format!("./{rest}"),
            };
            let has_paths = exports
                .as_object()
                .is_some_and(|m| m.keys().any(|k| k.starts_with('.')));
            let mut targets = Vec::new();
            if has_paths {
                targets = map_targets(exports, &key);
            } else if rest.is_empty() {
                leaves(exports, "", &mut targets);
            }
            return one_file(&self.dir, &targets, probe);
        }
        if !rest.is_empty() {
            return probe(&join(&self.dir, rest)?);
        }
        ["types", "typings", "module", "main"]
            .iter()
            .filter_map(|k| self.value.get(*k).and_then(Value::as_str))
            .chain(["index"])
            .find_map(|p| probe(&join(&self.dir, p)?))
    }
}

/// The one file that `targets` name. The conditions of an entry (`types`,
/// `import`) can name build output and source. Two source files give nothing.
fn one_file(
    dir: &str,
    targets: &[String],
    probe: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let files: HashSet<String> = targets
        .iter()
        .filter_map(|t| probe(&join(dir, t)?))
        .collect();
    (files.len() == 1).then(|| files.into_iter().next())?
}

/// The targets of `key` in an `exports` or `imports` object: the exact key,
/// else the pattern with the longest prefix.
fn map_targets(map: &Value, key: &str) -> Vec<String> {
    let best = map.as_object().and_then(|m| {
        m.iter()
            .filter_map(|(k, v)| Some((star(k, key)?, k, v)))
            .max_by_key(|(_, k, _)| k.find('*').unwrap_or(usize::MAX))
    });
    let mut out = Vec::new();
    if let Some((rest, _, value)) = best {
        leaves(value, rest, &mut out);
    }
    out
}

/// The conditions of `exports` that name the code of one platform only.
const PLATFORMS: [&str; 9] = [
    "bun",
    "deno",
    "edge-light",
    "electron",
    "react-native",
    "react-server",
    "worker",
    "workerd",
    "worklet",
];

/// Each path under `value`, with `rest` in place of `*`. The code of one
/// platform says nothing about the code that an importer gets.
fn leaves(value: &Value, rest: &str, out: &mut Vec<String>) {
    match value {
        Value::String(path) => out.push(path.replace('*', rest)),
        Value::Array(items) => items.iter().for_each(|v| leaves(v, rest, out)),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !PLATFORMS.contains(&key.as_str()))
            .for_each(|(_, v)| leaves(v, rest, out)),
        _ => {}
    }
}

/// The text that `*` in `pattern` stands for in `text`. A pattern with no `*`
/// must be equal to `text`.
fn star<'a>(pattern: &str, text: &'a str) -> Option<&'a str> {
    match pattern.split_once('*') {
        None => (pattern == text).then_some(""),
        Some((head, tail)) => text.strip_prefix(head)?.strip_suffix(tail),
    }
}

/// The package name of a bare import, and the path after it.
fn split_package(spec: &str) -> (&str, &str) {
    let mut cuts = spec.match_indices('/').map(|(i, _)| i);
    let cut = match spec.starts_with('@') {
        true => cuts.nth(1),
        false => cuts.next(),
    };
    cut.map_or((spec, ""), |i| (&spec[..i], &spec[i + 1..]))
}

/// Whether the workspace `globs` name the directory `dir`.
fn is_member(globs: &[String], dir: &str) -> bool {
    let hit = |glob: &str| {
        let glob = glob.trim_start_matches("./").trim_end_matches('/');
        let glob: Vec<&str> = glob.split('/').collect();
        segments_match(&glob, &dir.split('/').collect::<Vec<_>>())
    };
    !dir.is_empty()
        && globs.iter().any(|g| !g.starts_with('!') && hit(g))
        && !globs.iter().any(|g| g.strip_prefix('!').is_some_and(hit))
}

fn segments_match(glob: &[&str], dir: &[&str]) -> bool {
    match (glob.split_first(), dir.split_first()) {
        (None, None) => true,
        (Some((&"**", rest)), None) => segments_match(rest, dir),
        (Some((&"**", rest)), Some((_, tail))) => {
            segments_match(rest, dir) || segments_match(glob, tail)
        }
        (Some((g, rest)), Some((d, tail))) => star(g, d).is_some() && segments_match(rest, tail),
        _ => false,
    }
}

/// `path` from the config directory `dir`, with `${configDir}` as `leaf`.
fn place(dir: &str, leaf: &str, path: &str) -> Option<String> {
    match path.strip_prefix("${configDir}") {
        Some(rest) => join(leaf, rest.trim_start_matches('/')),
        None => join(dir, path),
    }
}

/// Joins two posix paths. `None` for a path outside the repo.
fn join(dir: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in dir.split('/').chain(path.split('/')) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// The directory of `path` and each directory above it, the root last.
fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    let mut at = Some(dir_of(path));
    std::iter::from_fn(move || {
        let dir = at?;
        at = (!dir.is_empty()).then(|| dir_of(dir));
        Some(dir)
    })
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
#[path = "jsx_tests.rs"]
mod jsx_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn modules(texts: &[(&str, &str)], globs: &[&str]) -> TsModules {
        let own = |s: &&str| s.to_string();
        let texts = texts.iter().map(|(p, t)| (own(p), own(t))).collect();
        let globs: Vec<String> = globs.iter().map(own).collect();
        TsModules::build(texts, Some(&globs))
    }

    /// The file that `spec` names from `from`, when only `files` exist.
    fn find(m: &TsModules, files: &[&str], from: &str, spec: &str) -> Option<String> {
        let ids: HashSet<&str> = files.iter().copied().collect();
        m.resolve(from, spec, &|p| crate::resolve::probe_file(&ids, p))
    }

    #[test]
    fn paths_of_the_nearest_config_win() {
        let m = modules(
            &[
                (
                    "tsconfig.json",
                    r#"{"compilerOptions": {"paths": {"@/*": ["./lib/*"]}}}"#,
                ),
                (
                    "app/tsconfig.json",
                    "{ // a comment\n\"compilerOptions\": {\"paths\": {\"@/*\": [\"./src/*\"], \"@/ui\": [\"./ui.ts\"],}}}",
                ),
            ],
            &[],
        );
        let files = ["lib/a.ts", "app/src/a.tsx", "app/ui.ts"];
        let at = |from, spec| find(&m, &files, from, spec);
        assert_eq!(at("x.ts", "@/a").as_deref(), Some("lib/a.ts"));
        assert_eq!(at("app/x.ts", "@/a").as_deref(), Some("app/src/a.tsx"));
        assert_eq!(at("app/x.ts", "@/ui").as_deref(), Some("app/ui.ts"));
        assert_eq!(at("app/x.ts", "@/b"), None);
        assert_eq!(at("app/x.ts", "react"), None);
    }

    #[test]
    fn paths_come_from_an_extended_config_and_count_from_its_folder() {
        let m = modules(
            &[
                (
                    "packages/tsconfig/base.json",
                    r#"{"compilerOptions": {"paths": {"~/*": ["${configDir}/src/*"], "%/*": ["./*"]}}}"#,
                ),
                (
                    "packages/tsconfig/package.json",
                    r#"{"name": "@acme/tsconfig"}"#,
                ),
                (
                    "app/tsconfig.json",
                    r#"{"extends": "@acme/tsconfig/base.json"}"#,
                ),
                (
                    "web/tsconfig.json",
                    r#"{"extends": ["../packages/tsconfig/base"], "compilerOptions": {"baseUrl": "code"}}"#,
                ),
            ],
            &[],
        );
        let files = ["app/src/a.ts", "packages/tsconfig/b.ts", "web/code/c.ts"];
        let at = |from, spec| find(&m, &files, from, spec);
        assert_eq!(at("app/x.ts", "~/a").as_deref(), Some("app/src/a.ts"));
        assert_eq!(
            at("app/x.ts", "%/b").as_deref(),
            Some("packages/tsconfig/b.ts")
        );
        assert_eq!(at("web/x.ts", "%/c").as_deref(), Some("web/code/c.ts"));
        assert_eq!(at("web/x.ts", "c").as_deref(), Some("web/code/c.ts"));
    }

    #[test]
    fn a_config_with_only_references_takes_their_paths_when_they_agree() {
        let paths =
            |dir: &str| format!(r#"{{"compilerOptions": {{"paths": {{"@/*": ["{dir}/*"]}}}}}}"#);
        let root = r#"{"files": [], "references": [{"path": "./tsconfig.app.json"}, {"path": "./tsconfig.node.json"}]}"#;
        let (src, other) = (paths("./src"), paths("./other"));
        let with = |node: &str| {
            modules(
                &[
                    ("tsconfig.json", root),
                    ("tsconfig.app.json", &src),
                    ("tsconfig.node.json", node),
                ],
                &[],
            )
        };
        let files = ["src/a.ts", "other/a.ts"];
        let hit = find(&with("{}"), &files, "src/x.ts", "@/a");
        assert_eq!(hit.as_deref(), Some("src/a.ts"));
        assert_eq!(find(&with(&other), &files, "src/x.ts", "@/a"), None);
    }

    #[test]
    fn a_package_links_only_inside_the_workspace() {
        let texts = [
            ("package.json", r#"{"name": "root"}"#),
            (
                "apps/web/package.json",
                r##"{"name": "web", "imports": {"#/*": "./src/*"}}"##,
            ),
            ("examples/x/package.json", r#"{"name": "x"}"#),
            ("packages/ui/package.json", r#"{"name": "@acme/ui"}"#),
            (
                "packages/kit/package.json",
                r#"{"name": "kit", "exports": {".": {"types": "./dist/i.d.ts", "import": "./src/i.ts"}, "./*": "./src/parts/*.tsx", "./both": {"a": "./src/i.ts", "b": "./src/j.ts"}}}"#,
            ),
            (
                "packages/old/package.json",
                r#"{"name": "old", "main": "./dist/i.js"}"#,
            ),
            ("packages/one/package.json", r#"{"name": "twice"}"#),
            ("packages/two/package.json", r#"{"name": "twice"}"#),
        ];
        let m = modules(&texts, &["apps/*", "packages/**", "!packages/none"]);
        let files = [
            "packages/ui/button.tsx",
            "packages/ui/index.ts",
            "packages/kit/src/i.ts",
            "packages/kit/src/j.ts",
            "packages/kit/src/parts/tab.tsx",
            "packages/one/index.ts",
            "apps/web/src/a.ts",
        ];
        let at = |spec| find(&m, &files, "apps/web/src/x.ts", spec);
        assert_eq!(at("@acme/ui").as_deref(), Some("packages/ui/index.ts"));
        assert_eq!(
            at("@acme/ui/button").as_deref(),
            Some("packages/ui/button.tsx")
        );
        assert_eq!(at("kit").as_deref(), Some("packages/kit/src/i.ts"));
        assert_eq!(
            at("kit/tab").as_deref(),
            Some("packages/kit/src/parts/tab.tsx")
        );
        assert_eq!(at("#/a").as_deref(), Some("apps/web/src/a.ts"));
        for spec in ["kit/both", "kit/src/i", "old", "twice", "./a", "node:fs"] {
            assert_eq!(at(spec), None, "{spec}");
        }
        assert_eq!(find(&m, &files, "examples/x/a.ts", "@acme/ui"), None);
    }
}
