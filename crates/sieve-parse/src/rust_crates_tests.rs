//! Each test writes a small registry and asks what one call of a repo links
//! to. The compiler rules say what is right; a doubt must give no exact link.

use super::*;
use crate::generic::GenericExtractor;
use crate::rust_link::sites;
use crate::rust_tree::packages;
use std::sync::atomic::{AtomicU64, Ordering};

/// A folder that goes away with the test.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let name = format!("sieve-crates-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn put(&self, path: &str, text: &str) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One crate of the registry: its name, its dependencies, and its files.
type Krate<'t> = (&'t str, &'t [&'t str], &'t [(&'t str, &'t str)]);

fn entry(name: &str, version: &str, source: Option<&str>, deps: &[&str]) -> String {
    let mut out = format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n");
    if let Some(s) = source {
        out += &format!("source = \"{s}\"\n");
    }
    if !deps.is_empty() {
        let list: Vec<String> = deps.iter().map(|d| format!(" \"{d}\",\n")).collect();
        out += &format!("dependencies = [\n{}]\n", list.concat());
    }
    out + "\n"
}

fn table_of(deps: &[&str]) -> String {
    let lines = deps.iter().map(|d| format!("{d} = \"1\"\n"));
    format!("[dependencies]\n{}", lines.collect::<String>())
}

struct Setup {
    dir: Dir,
    manifest: String,
    lock: String,
}

/// A repo with the package `app`, which depends on each of `krates`.
fn setup(krates: &[Krate]) -> Setup {
    let dir = Dir::new();
    let names: Vec<&str> = krates.iter().map(|k| k.0).collect();
    let mut lock = entry("app", "0.1.0", None, &names);
    for (name, deps, files) in krates {
        lock += &entry(name, "1.0.0", Some(CRATES_IO), deps);
        let head = format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n");
        dir.put(
            &format!("{name}-1.0.0/Cargo.toml"),
            &(head + &table_of(deps)),
        );
        for (path, text) in *files {
            dir.put(&format!("{name}-1.0.0/{path}"), text);
        }
    }
    let head = "[package]\nname = \"app\"\nedition = \"2021\"\n";
    Setup {
        manifest: head.to_string() + &table_of(&names),
        lock,
        dir,
    }
}

impl Setup {
    fn source(&self, cache: Option<&Path>, write: bool) -> CrateSource {
        let locks = Locks::new(&[(String::new(), self.lock.clone())]);
        CrateSource::new(locks, vec![self.dir.0.clone()], cache, write)
    }

    /// True when the call `x.f()` of `text` gets the link to `S::f`.
    fn links_with(&self, text: &str, source: &CrateSource) -> bool {
        let text = format!("{S}{text}\nfn t(x: S) {{ x.f(); }}\n");
        let mut ex = GenericExtractor::new().unwrap();
        let raw = ex.extract_file("src/lib.rs", &text, "rust").1;
        let manifests = [(String::new(), self.manifest.clone())];
        let packages = packages(&manifests, &["src/lib.rs".to_string()], &source.locks);
        let all = sites(&raw, &packages, Some(source));
        let mut calls = all.into_iter().filter(|s| s.name == "f");
        let call = calls.next().expect("the program has no call to `f`");
        call.target.is_ok_and(|t| t == "src/lib.rs#f")
    }

    fn links(&self, text: &str) -> bool {
        self.links_with(text, &self.source(None, false))
    }
}

const S: &str = "pub struct S;\nimpl S { pub fn f(&self) {} }\n";

/// The same with one crate `ext` that has only a root file.
fn links(ext: &str, text: &str) -> bool {
    setup(&[("ext", &[], &[("src/lib.rs", ext)])]).links(text)
}

#[test]
fn a_trait_of_another_crate_counts_by_its_methods() {
    let user = "use ext::Ext;";
    assert!(links("pub trait Ext { fn g(self); }", user));
    // The method takes the value, so it comes before `S::f`.
    assert!(!links("pub trait Ext { fn f(self); }", user));
    assert!(links("pub trait Ext { fn f(&mut self); }", user));
    // This pass does not know what the attribute or the macro adds.
    assert!(!links("#[magic] pub trait Ext { fn g(self); }", user));
    assert!(!links("pub trait Ext { magic!{} }", user));
    // An unknown supertrait is not in scope by itself.
    assert!(links(
        "pub trait Up { fn f(self); } pub trait Ext: Up {}",
        user
    ));
}

#[test]
fn a_name_that_is_no_trait_changes_nothing() {
    for ext in [
        "pub struct Ext;",
        "pub enum Ext { A }",
        "pub type Ext = u8;",
        "pub use std::string::String as Ext;",
        "#[allow(non_snake_case)] pub fn Ext() {}",
        "#[macro_export] macro_rules! Ext { () => {} }",
        "macro_rules! make { ($n:ident) => { pub struct $n; } } make!(Ext);",
        "mod a { pub struct Ext; } pub use a::*;",
        "mod a { pub mod b { pub struct Ext; } } pub use a::b::Ext;",
    ] {
        assert!(links(ext, "use ext::Ext;"), "{ext}");
    }
}

#[test]
fn a_name_that_can_be_a_trait_gives_no_link() {
    for ext in [
        // Nothing here has the name.
        "",
        "magic!(Ext);",
        "macro_rules! make { ($n:ident) => { pub trait $n { fn f(self); } } } make!(Ext);",
        "macro_rules! make { () => { pub trait Ext { fn f(self); } } } make!();",
        "macro_rules! make { ($t:ty) => { pub trait Ext { fn f(self); } } } make!(u8);",
        "macro_rules! a { ($n:ident) => { b!($n); } } macro_rules! b { ($n:ident) => \
         { pub trait $n { fn f(self); } } } a!(Ext);",
        "mod a { pub trait Ext { fn f(self); } } pub use a::*;",
        "mod a { pub trait Other { fn f(self); } } pub use a::Other as Ext;",
        "pub use gone::Ext;",
        "pub use gone::*;",
        "#[cfg(unix)] mod a { pub trait Ext { fn f(self); } } \
         #[cfg(windows)] mod a { pub struct Ext; } pub use a::Ext;",
        "#[cfg(unix)] mod a { pub trait Ext { fn f(self); } } \
         #[cfg(windows)] mod a { pub struct Ext; } pub use a::*;",
    ] {
        assert!(!links(ext, "use ext::Ext;"), "{ext}");
    }
}

#[test]
fn modules_that_a_cfg_picks_count_together() {
    let two = "#[cfg(unix)] mod a { pub struct Ext; } #[cfg(windows)] mod a { pub struct Ext; } ";
    assert!(links(&format!("{two} pub use a::Ext;"), "use ext::Ext;"));
    let far = "mod b { pub struct Ext; } pub use b::*; ";
    let one = "#[cfg(unix)] mod a { pub struct X; } #[cfg(windows)] mod a { } pub use a::*;";
    assert!(links(&format!("{far}{one}"), "use ext::Ext;"));
}

#[test]
fn a_glob_brings_each_trait() {
    assert!(links("pub trait Ext { fn g(self); }", "use ext::*;"));
    assert!(!links("pub trait Ext { fn f(self); }", "use ext::*;"));
    let deep = "pub mod prelude { pub use crate::a::Ext as _; } pub mod a { pub trait Ext { fn f(self); } }";
    assert!(!links(deep, "use ext::prelude::*;"));
    assert!(links("magic!{}", "use ext::S as _;") == links("magic!{}", "use ext::*;"));
}

#[test]
fn items_in_the_arguments_of_a_macro_count() {
    let feature = "macro_rules! feature { (#![$m:meta] $($i:item)*) => { $(#[cfg($m)] $i)* } }\n";
    let body = |item: &str| format!("{feature}feature! {{ #![feature = \"a\"] {item} }}");
    assert!(links(&body("pub struct Ext;"), "use ext::Ext;"));
    assert!(!links(
        &body("pub trait Ext { fn f(self); }"),
        "use ext::Ext;"
    ));
    let cfg = |a: &str, b: &str| {
        format!("cfg_if::cfg_if! {{ if #[cfg(unix)] {{ {a} }} else {{ {b} }} }}")
    };
    assert!(links(
        &cfg("pub struct Ext;", "pub struct Other;"),
        "use ext::Ext;"
    ));
    let mixed = cfg("pub struct Ext;", "pub trait Ext { fn f(self); }");
    assert!(!links(&mixed, "use ext::Ext;"));
}

#[test]
fn a_macro_without_arguments_gives_its_items() {
    let files = [
        ("src/lib.rs", "#[macro_use] mod root;\nroot!();"),
        (
            "src/root.rs",
            "macro_rules! root { () => { pub mod de; pub use crate::de::Ext; } }",
        ),
        ("src/de.rs", "pub trait Ext { fn g(self); }"),
    ];
    assert!(setup(&[("ext", &[], &files)]).links("use ext::Ext;"));
    let mut bad = files;
    bad[2].1 = "pub trait Ext { fn f(self); }";
    assert!(!setup(&[("ext", &[], &bad)]).links("use ext::Ext;"));
}

#[test]
fn a_path_leads_into_the_next_crate() {
    let core = |text: &'static str| [("src/lib.rs", text)];
    let ext = [("src/lib.rs", "pub use core_ext::Ext;")];
    for (text, want) in [
        ("pub trait Ext { fn g(self); }", true),
        ("pub trait Ext { fn f(self); }", false),
    ] {
        let s = setup(&[("ext", &["core_ext"], &ext), ("core_ext", &[], &core(text))]);
        assert_eq!(s.links("use ext::Ext;"), want, "{text}");
        let glob = [("src/lib.rs", "pub use core_ext::*;")];
        let s = setup(&[
            ("ext", &["core_ext"], &glob),
            ("core_ext", &[], &core(text)),
        ]);
        assert_eq!(s.links("use ext::Ext;"), want, "{text}");
    }
}

#[test]
fn a_crate_of_procedural_macros_gives_no_trait() {
    let s = setup(&[(
        "ext",
        &["ext_derive"],
        &[("src/lib.rs", "pub use ext_derive::*;")],
    )]);
    assert!(!s.links("use ext::Ext;"), "the second crate is not there");
    let s = setup(&[
        (
            "ext",
            &["ext_derive"],
            &[("src/lib.rs", "pub use ext_derive::*;")],
        ),
        ("ext_derive", &[], &[("src/lib.rs", "")]),
    ]);
    let manifest = "[package]\nname = \"ext_derive\"\n[lib]\nproc-macro = true\n";
    s.dir.put("ext_derive-1.0.0/Cargo.toml", manifest);
    assert!(s.links("use ext::Ext;"));
}

#[test]
fn a_dependency_that_is_off_is_not_there() {
    // The lock file has no `serde` for `ext`, so its feature is off.
    let ext = "pub struct Ext; #[cfg(feature = \"serde\")] pub use serde::Ext;";
    let s = setup(&[("ext", &[], &[("src/lib.rs", ext)])]);
    let manifest = "[package]\nname = \"ext\"\nedition = \"2021\"\n\
                    [dependencies]\nserde = { version = \"1\", optional = true }\n";
    s.dir.put("ext-1.0.0/Cargo.toml", manifest);
    assert!(s.links("use ext::Ext;"));
}

#[test]
fn an_old_crate_starts_its_paths_at_the_root() {
    let old = "[package]\nname = \"ext\"\n";
    for (text, want) in [
        (
            "mod a { pub struct Ext; } mod b { pub use a::Ext; } pub use b::Ext;",
            true,
        ),
        (
            "mod a { pub trait Ext { fn f(self); } } pub use a::Ext;",
            false,
        ),
    ] {
        let s = setup(&[("ext", &[], &[("src/lib.rs", text)])]);
        s.dir.put("ext-1.0.0/Cargo.toml", old);
        assert_eq!(s.links("use ext::Ext;"), want, "{text}");
    }
}

#[test]
fn only_a_clear_version_is_read() {
    let ext = [("src/lib.rs", "pub struct Ext;")];
    let user = "use ext::Ext;";
    let clear = setup(&[("ext", &[], &ext)]);
    assert!(clear.links(user));

    let mut git = setup(&[("ext", &[], &ext)]);
    git.lock = git.lock.replace(CRATES_IO, "git+https://example.com/ext");
    assert!(!git.links(user));

    let mut two = setup(&[("ext", &[], &ext)]);
    two.lock += &entry("ext", "2.0.0", Some(CRATES_IO), &[]);
    assert!(
        !two.links(user),
        "the lock entry must tell the version then"
    );
    two.lock = two.lock.replace(" \"ext\",", " \"ext 1.0.0\",");
    assert!(two.links(user));

    let mut path = setup(&[("ext", &[], &ext)]);
    path.lock = path
        .lock
        .replace("version = \"1.0.0\"", "version = \"../ext-1.0.0\"");
    assert!(!path.links(user), "a version is never a path");

    let mut renamed = setup(&[("ext", &[], &ext)]);
    let old = "ext = \"1\"";
    let new = "other = { version = \"1\", package = \"ext\" }";
    renamed.manifest = renamed.manifest.replace(old, new);
    assert!(renamed.links("use other::Ext;"));

    let mut none = setup(&[("ext", &[], &ext)]);
    none.lock.clear();
    assert!(!none.links(user));
}

#[test]
fn a_large_crate_without_a_trait_keeps_one_fact() {
    let items: String = (0..=MANY_ITEMS)
        .map(|i| format!("pub const C{i}: u8 = 0;\n"))
        .collect();
    let load = |text: &str| {
        let s = setup(&[("ext", &[], &[("src/lib.rs", text)])]);
        let facts = read_crate(&s.dir.0.join("ext-1.0.0")).unwrap();
        (facts.no_traits, s.links("use ext::Ext;"))
    };
    assert_eq!(load(&format!("{items}pub struct Ext;")), (true, true));
    let far = format!("{items}pub trait Ext {{ fn f(self); }}");
    assert_eq!(load(&far), (false, false));
    let given = format!("{items}pub use std::fmt::Write as Ext;");
    assert!(!load(&given).0);
    let made = format!("{items}magic!(Ext);");
    assert_eq!(load(&made), (false, false));
}

#[test]
fn the_cache_file_gives_the_same_facts() {
    let s = setup(&[("ext", &[], &[("src/lib.rs", "pub struct Ext;")])]);
    let cache = Dir::new();
    let user = "use ext::Ext;";
    let files = || fs::read_dir(&cache.0).unwrap().count();
    assert!(s.links_with(user, &s.source(Some(&cache.0), false)));
    assert_eq!(files(), 0, "a run that only reads writes no file");
    memo().lock().unwrap().clear();
    let source = s.source(Some(&cache.0), true);
    assert!(s.links_with(user, &source));
    assert_eq!(files(), 1);

    // The facts now come from the file: the source says another thing.
    s.dir
        .put("ext-1.0.0/src/lib.rs", "pub trait Ext { fn f(self); }");
    memo().lock().unwrap().clear();
    assert!(s.links_with(user, &source));

    // A damaged file only costs a new read.
    fs::write(source.cache.as_ref().unwrap(), "{").unwrap();
    memo().lock().unwrap().clear();
    assert!(!s.links_with(user, &source));
}

#[test]
fn a_module_file_can_have_more_than_one_path() {
    let lib = "#[cfg_attr(docs, path = \"docs/a.rs\")] mod a; pub use a::Ext;";
    let own = ("src/a.rs", "pub struct Ext;");
    let s = setup(&[("ext", &[], &[("src/lib.rs", lib), own])]);
    assert!(s.links("use ext::Ext;"));
    let docs = ("src/docs/a.rs", "pub trait Ext { fn f(self); }");
    let s = setup(&[("ext", &[], &[("src/lib.rs", lib), own, docs])]);
    assert!(!s.links("use ext::Ext;"));
}

#[test]
fn a_path_never_leaves_the_folder_of_the_crate() {
    let lib = "#[path = \"../../other/a.rs\"] mod a; pub use a::Ext;";
    let s = setup(&[("ext", &[], &[("src/lib.rs", lib)])]);
    s.dir.put("other/a.rs", "pub struct Ext;");
    assert!(!s.links("use ext::Ext;"));
}

#[test]
fn a_file_that_the_build_script_writes_gives_its_items() {
    let lib = "mod a { pub struct Ext; } pub use a::*;\n\
               include!(concat!(env!(\"OUT_DIR\"), \"/private.rs\"));";
    let script = |text: &str| {
        format!(
            "use std::fs;\nconst T: &str = \"\\\n{text}\n\";\nfn main() {{\n    \
             println!(\"cargo:rerun-if-changed=build.rs\");\n    \
             fs::write(out.join(\"private.rs\"), T.replace(\"$$\", &patch)).unwrap();\n}}\n"
        )
    };
    let links = |build: Option<String>, manifest: &str| {
        let s = setup(&[("ext", &[], &[("src/lib.rs", lib)])]);
        let head = "[package]\nname = \"ext\"\nedition = \"2021\"\n";
        s.dir
            .put("ext-1.0.0/Cargo.toml", &format!("{head}{manifest}"));
        if let Some(b) = build {
            s.dir.put("ext-1.0.0/build.rs", &b);
        }
        s.links("use ext::Ext;")
    };
    let module = script("#[doc(hidden)]\npub mod __private$$ { pub use crate::a::*; }");
    assert!(links(Some(module.clone()), "build = \"build.rs\"\n"));
    // Each of these can give the crate a trait `Ext`.
    assert!(!links(None, ""));
    assert!(!links(Some(script("pub trait Ext { fn f(self); }")), ""));
    assert!(!links(Some(script("magic!();")), ""));
    assert!(!links(
        Some(module.clone()),
        "[build-dependencies]\nx = \"1\"\n"
    ));
    assert!(!links(Some(module.clone()), "build = \"other.rs\"\n"));
    let other = module.replace("join(\"private.rs\")", "join(\"other.rs\")");
    assert!(!links(Some(other), ""));
    let two = module.replace("fn main() {", "fn main() { fs::write(p, q);");
    assert!(!links(Some(two), ""));
    let read = module.replace("T.replace", "fs::read_to_string(p).unwrap().replace");
    assert!(!links(Some(read), ""));
}
