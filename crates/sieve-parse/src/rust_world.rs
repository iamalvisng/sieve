//! The module trees of a repo's Rust crates, built from the facts of each
//! file, with the lookup of names, traits in scope and macros.
//!
//! A lookup that is not certain gives `Def::Opaque`. Nothing exact comes
//! from an opaque name. A file that two crate roots reach has one instance
//! for each root, because each root is its own crate.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use crate::rust_crates::{FarCrates, OFF};
use crate::rust_facts::{
    from_body, ANY_METHOD, WORD_ANY, WORD_GLOB, WORD_MOD, WORD_TRAIT, WORD_TYPE, WORD_USE,
    WORD_VALUE,
};
use crate::rust_std::{table, StdKind};
use crate::rust_tree::RustPackage;
use crate::types::{Decls, FnDecl, Form, Interner, ItemKind, MacroUse, Owner, Vis};

/// What a name means. Each number is an index into a list of [`World`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Def {
    Scope(u32),
    Adt(u32),
    Trait(u32),
    Alias(u32),
    Fn(u32),
    /// An enum and the place of the variant.
    Variant(u32, u32),
    Const(u32),
    Std(StdKind, &'static str),
    /// A type of a crate outside the repo.
    FarType,
    /// A name of a crate outside the repo that is a macro or a value, and
    /// no type, trait or module.
    NoType,
    /// Something this index cannot see: an external crate, or a doubt.
    Opaque,
}

/// One instance of a file: the crate, and where its lists start.
pub struct Inst {
    pub file: u32,
    pub scopes: u32,
    pub fns: u32,
    pub adts: u32,
    pub traits: u32,
    pub aliases: u32,
    pub consts: u32,
    pub impls: u32,
}

pub struct File<'a> {
    pub path: &'a str,
    pub decls: &'a Decls,
    /// The repo-wide number of each name of `decls`.
    pub names: Vec<u32>,
}

struct Use {
    path: Vec<u32>,
    local: u32,
    vis: Vis,
    cfg: bool,
}

pub struct Scope {
    pub parent: Option<u32>,
    /// True when the macros of this module are in scope after it.
    leaks: bool,
    pub block: bool,
    pub krate: u32,
    /// The nearest scope, this one included, with a `cfg` attribute.
    pub cfg: Option<u32>,
    items: HashMap<u32, Vec<(Vis, bool, Def)>>,
    uses: Vec<Use>,
    typed: HashSet<u32>,
    macros: Vec<(Vec<u32>, u32)>,
    /// The names in the arguments of each of `macros`, outside the repo.
    macro_names: Vec<Vec<u32>>,
    /// The macros in the arguments of one of `macros`.
    calls: Vec<(usize, u32)>,
}

pub struct Crate<'a> {
    /// The scope of the root file.
    pub root: u32,
    pub edition: u16,
    /// True for a crate outside the repo.
    pub far: bool,
    /// True for a crate of procedural macros outside the repo.
    macros_only: bool,
    /// True for a crate outside the repo that gives no trait and whose names
    /// are not known.
    no_traits: bool,
    package: &'a RustPackage,
    externs: Option<&'a std::collections::BTreeMap<String, Option<String>>>,
}

/// The names with a fixed meaning.
pub struct Words {
    pub empty: u32,
    pub krate: u32,
    pub this: u32,
    pub up: u32,
    pub self_ty: u32,
    pub star: u32,
}

/// All macros of the repo with one name.
struct Macro {
    words: u32,
    plain: bool,
    crates: HashSet<u32>,
    /// The scopes that define it.
    homes: Vec<u32>,
    /// True when it can be in scope outside its module.
    far: bool,
}

/// One macro name of a crate outside the repo.
#[derive(Default)]
struct FarMacro {
    /// What its text can declare, and with which names.
    words: u32,
    names: HashSet<u32>,
    /// The first names of its `use` lines.
    heads: HashSet<u32>,
    /// True when other crates can call it.
    exported: bool,
}

pub struct World<'a> {
    pub files: Vec<File<'a>>,
    pub names: Interner,
    pub words: Words,
    pub crates: Vec<Crate<'a>>,
    pub insts: Vec<Inst>,
    pub scopes: Vec<Scope>,
    /// The instance of each function, type, trait, alias, constant, `impl`.
    pub fns: Vec<u32>,
    pub adts: Vec<u32>,
    pub traits: Vec<u32>,
    pub aliases: Vec<u32>,
    pub consts: Vec<u32>,
    pub impls: Vec<u32>,
    /// The functions of each trait.
    pub trait_fns: Vec<Vec<u32>>,
    /// The crate of each library root file.
    by_root: HashMap<&'a str, u32>,
    /// Each macro name: what its body can declare, whether each argument is
    /// a whole expression, and the crates that define it.
    macros: HashMap<u32, Macro>,
    /// The macros of the crates outside the repo, by crate and name.
    far_macros: HashMap<(u32, u32), FarMacro>,
    /// The name of methods that a trait can have and this index cannot list.
    any_method: u32,
    /// The outside paths that stand in a type position, for each package.
    typed: HashSet<(&'a str, Vec<u32>)>,
}

/// The edition of a file that no crate holds.
const NO_EDITION: u16 = 0;

static ALONE: RustPackage = RustPackage {
    dir: String::new(),
    name: String::new(),
    edition: NO_EDITION,
    roots: Vec::new(),
    externs: BTreeMap::new(),
    dev_externs: BTreeMap::new(),
};

/// The most instances of one file, and the depth of a module tree.
const MAX_INSTANCES: u32 = 256;
const MAX_DEPTH: u32 = 32;

fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_string()
    } else {
        format!("{a}/{b}")
    }
}

fn dirname(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

impl<'a> World<'a> {
    /// Builds the module tree of each target root of `packages`.
    /// `bodies` holds the names that the bodies of each file use.
    /// `far` holds the crates outside the repo; their files come after the
    /// files of the repo.
    pub fn build<'n>(
        facts: &'a [(&'a str, Decls)],
        packages: &'a [RustPackage],
        far: &'a FarCrates,
        bodies: impl Iterator<Item = &'n String>,
    ) -> Self {
        let mut names = Interner::default();
        let words = Words {
            empty: names.get(""),
            krate: names.get("crate"),
            this: names.get("self"),
            up: names.get("super"),
            self_ty: names.get("Self"),
            star: names.get("*"),
        };
        let any_method = names.get(ANY_METHOD);
        let near = facts.iter().map(|(path, decls)| (*path, decls));
        let files: Vec<File> = near
            .chain(far.files.iter().map(|(path, decls)| (path.as_str(), decls)))
            .map(|(path, decls)| File {
                path,
                decls,
                names: decls
                    .names
                    .iter()
                    .map(|n| names.get(n.trim_start_matches('$')))
                    .collect(),
            })
            .collect();
        for name in bodies {
            names.get(name.trim_start_matches('$'));
        }
        let mut w = World {
            files,
            names,
            words,
            crates: Vec::new(),
            insts: Vec::new(),
            scopes: Vec::new(),
            fns: Vec::new(),
            adts: Vec::new(),
            traits: Vec::new(),
            aliases: Vec::new(),
            consts: Vec::new(),
            impls: Vec::new(),
            trait_fns: Vec::new(),
            by_root: HashMap::new(),
            macros: HashMap::new(),
            far_macros: HashMap::new(),
            any_method,
            typed: HashSet::new(),
        };
        let by_path: HashMap<&str, u32> = w
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path, i as u32))
            .collect();
        let mut seen: HashMap<u32, u32> = HashMap::new();
        let near = packages.iter().map(|p| (p, None));
        let far = far.crates.iter().map(|c| (&c.package, Some(c)));
        for (p, far) in near.chain(far) {
            for root in &p.roots {
                let Some((path, file)) = by_path.get_key_value(root.as_str()) else {
                    continue;
                };
                let krate = w.crates.len() as u32;
                w.crates.push(Crate {
                    root: w.scopes.len() as u32,
                    edition: p.edition,
                    far: far.is_some(),
                    macros_only: far.is_some_and(|c| c.macros_only),
                    no_traits: far.is_some_and(|c| c.no_traits),
                    package: p,
                    externs: p.externs.get(root),
                });
                w.by_root
                    .insert(if far.is_some() { &p.dir } else { path }, krate);
                w.enter(*file, dirname(path), krate, None, 0, &by_path, &mut seen);
            }
        }
        // A file outside each crate stands alone. Only its own items are known.
        for f in 0..facts.len() as u32 {
            if seen.contains_key(&f) {
                continue;
            }
            let krate = w.crates.len() as u32;
            w.crates.push(Crate {
                root: w.scopes.len() as u32,
                edition: NO_EDITION,
                far: false,
                macros_only: false,
                no_traits: false,
                package: &ALONE,
                externs: None,
            });
            w.enter(f, "", krate, None, 0, &HashMap::new(), &mut seen);
        }
        w.read_macros();
        w.read_typed();
        w
    }

    /// Adds one instance of `file` and of each module file below it.
    #[allow(clippy::too_many_arguments)]
    fn enter(
        &mut self,
        file: u32,
        dir: &str,
        krate: u32,
        parent: Option<u32>,
        depth: u32,
        by_path: &HashMap<&str, u32>,
        seen: &mut HashMap<u32, u32>,
    ) -> Option<u32> {
        let count = seen.entry(file).or_default();
        *count += 1;
        if *count > MAX_INSTANCES || depth > MAX_DEPTH {
            return None;
        }
        let d = self.files[file as usize].decls;
        let inst = Inst {
            file,
            scopes: self.scopes.len() as u32,
            fns: self.fns.len() as u32,
            adts: self.adts.len() as u32,
            traits: self.traits.len() as u32,
            aliases: self.aliases.len() as u32,
            consts: self.consts.len() as u32,
            impls: self.impls.len() as u32,
        };
        let id = self.insts.len() as u32;
        let base = inst.scopes;
        self.fns.extend(d.fns.iter().map(|_| id));
        self.adts.extend(d.adts.iter().map(|_| id));
        self.traits.extend(d.traits.iter().map(|_| id));
        self.aliases.extend(d.aliases.iter().map(|_| id));
        self.consts.extend(d.consts.iter().map(|_| id));
        self.impls.extend(d.impls.iter().map(|_| id));
        self.trait_fns.resize(self.traits.len(), Vec::new());
        for (i, f) in d.fns.iter().enumerate() {
            if let Owner::Trait(t) = f.owner {
                self.trait_fns[(inst.traits + t) as usize].push(inst.fns + i as u32);
            }
        }
        let names = self.files[file as usize].names.clone();
        let global = |v: &[u32]| -> Vec<u32> { v.iter().map(|s| names[*s as usize]).collect() };
        for (i, s) in d.scopes.iter().enumerate() {
            let own = base + i as u32;
            let up = s.parent.map(|p| base + p);
            let mut items: HashMap<u32, Vec<(Vis, bool, Def)>> = HashMap::new();
            for it in &s.items {
                let def = match it.kind {
                    ItemKind::Scope(n) => Def::Scope(base + n),
                    ItemKind::Fn(n) => Def::Fn(inst.fns + n),
                    ItemKind::Adt(n) => Def::Adt(inst.adts + n),
                    ItemKind::Trait(n) => Def::Trait(inst.traits + n),
                    ItemKind::Alias(n) => Def::Alias(inst.aliases + n),
                    ItemKind::Const(n) => Def::Const(inst.consts + n),
                    // A file module gets its scope below.
                    ItemKind::File(_) | ItemKind::Other => Def::Opaque,
                    ItemKind::Type => Def::FarType,
                    ItemKind::Value => Def::NoType,
                };
                let name = names[it.name as usize];
                items.entry(name).or_default().push((it.vis, it.cfg, def));
            }
            let up_cfg = match up {
                Some(p) => self.scopes[p as usize].cfg,
                None => parent.and_then(|p| self.scopes[p as usize].cfg),
            };
            self.scopes.push(Scope {
                parent: up.or(parent),
                block: s.block,
                krate,
                cfg: if s.cfg { Some(own) } else { up_cfg },
                leaks: i == 0 && s.leaks.iter().any(|n| d.names[*n as usize].is_empty()),
                items,
                uses: s
                    .uses
                    .iter()
                    .map(|u| Use {
                        path: global(&u.path),
                        local: names[u.local as usize],
                        vis: u.vis,
                        cfg: u.cfg,
                    })
                    .collect(),
                // `_` in `Vec<_>` tells nothing about `use x::Trait as _`.
                typed: (s.typed.iter())
                    .filter(|n| d.names[**n as usize] != "_")
                    .map(|n| names[*n as usize])
                    .collect(),
                macros: s
                    .macros
                    .iter()
                    .map(|m| (global(&m.path), m.words))
                    .collect(),
                macro_names: s.macros.iter().map(|m| global(&m.names)).collect(),
                calls: (s.macros.iter().enumerate())
                    .flat_map(|(i, m)| global(&m.calls).into_iter().map(move |c| (i, c)))
                    .collect(),
            });
        }
        for s in &d.scopes {
            for it in &s.items {
                if let ItemKind::Scope(n) = it.kind {
                    self.scopes[(base + n) as usize].leaks = s.leaks.contains(&it.name);
                }
            }
        }
        self.insts.push(inst);
        let path = self.files[file as usize].path;
        for m in module_files(d, path, dir) {
            {
                let s = &d.scopes[m.scope as usize];
                let it = &s.items[m.item];
                let mut hits = m
                    .files
                    .iter()
                    .filter_map(|(f, d)| by_path.get(f.as_str()).map(|g| (*g, d)));
                let (Some((g, dir)), None) = (hits.next(), hits.next()) else {
                    continue;
                };
                let own = base + m.scope;
                let child = self.enter(g, dir, krate, Some(own), depth + 1, by_path, seen);
                let Some(child) = child else { continue };
                self.scopes[child as usize].leaks |= s.leaks.contains(&it.name);
                if it.cfg {
                    // Each scope below has this `cfg`, unless it has a nearer one.
                    let end = self.scopes.len() as u32;
                    let old = self.scopes[own as usize].cfg;
                    for s in child..end {
                        if self.scopes[s as usize].cfg == old {
                            self.scopes[s as usize].cfg = Some(child);
                        }
                    }
                }
                let name = names[it.name as usize];
                if let Some(list) = self.scopes[own as usize].items.get_mut(&name) {
                    let hole = list.iter_mut().find(|x| x.2 == Def::Opaque);
                    if let Some(hole) = hole {
                        hole.2 = Def::Scope(child);
                    }
                }
            }
        }
        Some(base)
    }

    /// A type in one file of a package is a type in each file of it. From
    /// edition 2021 on, no trait can stand in a type position.
    fn read_typed(&mut self) {
        for s in &self.scopes {
            let krate = &self.crates[s.krate as usize];
            if krate.edition < 2021 {
                continue;
            }
            for u in s.uses.iter().filter(|u| s.typed.contains(&u.local)) {
                let dir = krate.package.dir.as_str();
                self.typed.insert((dir, u.path.clone()));
            }
        }
    }

    fn read_macros(&mut self) {
        let empty = self.words.empty;
        // The flag tells a call inside the body of a function.
        let mut calls: Vec<(u32, u32, bool)> = Vec::new();
        let mut far_calls: Vec<((u32, u32), u32, bool)> = Vec::new();
        for inst in &self.insts {
            let f = &self.files[inst.file as usize];
            let krate = self.scopes[inst.scopes as usize].krate;
            let called = |m: &'a crate::types::MacroDecl| {
                let outer = m.calls.iter().map(|c| (*c, false));
                let all = outer.chain(m.inner.iter().map(|c| (*c, true)));
                all.map(|(c, inner)| (f.names[c as usize], inner))
            };
            if self.crates[krate as usize].far {
                for m in &f.decls.macros {
                    let key = (krate, f.names[m.name as usize]);
                    let e = self.far_macros.entry(key).or_default();
                    e.words |= m.words;
                    e.exported |= f.decls.exports;
                    e.names.extend(m.names.iter().map(|n| f.names[*n as usize]));
                    e.heads.extend(m.heads.iter().map(|n| f.names[*n as usize]));
                    // The names of its callees stand in another crate or file.
                    if !m.calls.is_empty() {
                        e.heads.insert(empty);
                    }
                    far_calls.extend(called(m).map(|(c, inner)| (key, c, inner)));
                }
                continue;
            }
            for m in &f.decls.macros {
                let name = f.names[m.name as usize];
                let e = self.macros.entry(name).or_insert(Macro {
                    words: 0,
                    plain: true,
                    crates: HashSet::new(),
                    homes: Vec::new(),
                    far: false,
                });
                e.words |= m.words;
                e.plain &= m.plain;
                e.crates.insert(krate);
                let mut home = inst.scopes + m.scope;
                while let (true, Some(up)) = (
                    self.scopes[home as usize].leaks,
                    self.scopes[home as usize].parent,
                ) {
                    home = up;
                }
                e.homes.push(home);
                e.far |= f.decls.exports;
                calls.extend(called(m).map(|(c, inner)| (name, c, inner)));
            }
        }
        // A `use` can take a macro out of its module.
        let near = |s: &&Scope| !self.crates[s.krate as usize].far;
        for u in self.scopes.iter().filter(near).flat_map(|s| &s.uses) {
            for n in u.path.last().into_iter().chain([&u.local]) {
                if let Some(m) = self.macros.get_mut(n) {
                    m.far = true;
                }
            }
        }
        // What a macro calls can declare what the called macro can.
        let part = |words: u32, inner: bool| if inner { from_body(words) } else { words };
        let mut changed = true;
        while changed {
            changed = false;
            for (key, callee, inner) in &far_calls {
                let words = part(self.far_words(key.0, *callee), *inner);
                // The names of a body stay in the body.
                let names = if *inner {
                    Vec::new()
                } else {
                    let old = self.far_macros.get(key).map(|m| &m.names);
                    let all = self.far_names(key.0, *callee);
                    all.filter(|n| !old.is_some_and(|o| o.contains(n)))
                        .collect()
                };
                if let Some(m) = self.far_macros.get_mut(key) {
                    changed |= m.words | words != m.words || !names.is_empty();
                    m.words |= words;
                    m.names.extend(names);
                }
            }
            for (name, callee, inner) in &calls {
                let words = part(self.near_words(None, *callee), *inner);
                if let Some(m) = self.macros.get_mut(name) {
                    changed |= m.words | words != m.words;
                    m.words |= words;
                }
            }
        }
        for m in 0..self.scopes.len() {
            for (call, callee) in std::mem::take(&mut self.scopes[m].calls) {
                let words = self.argument_words(m as u32, 0, [callee].into_iter());
                self.scopes[m].macros[call].1 |= words;
            }
        }
    }

    /// What the macro `name` can declare that a file of the repo calls.
    fn near_words(&self, krate: Option<u32>, name: u32) -> u32 {
        match self.macros.get(&name) {
            Some(m) => m.words,
            None if table().is_macro(self.name(name)) => 0,
            None => krate
                .and_then(|k| self.given_words(k, name))
                .unwrap_or(WORD_ANY),
        }
    }

    /// What the macro `name` can declare that a file of the crate `krate`
    /// calls. The crate is outside the repo.
    fn far_words(&self, krate: u32, name: u32) -> u32 {
        let own = self.far_macros.get(&(krate, name)).map(|m| m.words);
        let own = own.or_else(|| self.given_words(krate, name));
        own.unwrap_or(if table().is_macro(self.name(name)) {
            0
        } else {
            WORD_ANY
        })
    }

    /// What the macro `name` can declare that a dependency of `krate` gives.
    /// `None` when no dependency has such a macro.
    fn given_words(&self, krate: u32, name: u32) -> Option<u32> {
        let words = self.given(krate, name).map(|m| m.words);
        words.reduce(|a, b| a | b)
    }

    /// The macros `name` that a dependency of the crate `krate` gives.
    fn given(&self, krate: u32, name: u32) -> impl Iterator<Item = &FarMacro> {
        let k = &self.crates[krate as usize];
        let externs = k.externs.into_iter().flat_map(|e| e.values());
        let all = externs.chain(k.package.dev_externs.values()).flatten();
        all.filter_map(move |root| {
            let dep = self.by_root.get(root.as_str())?;
            self.far_macros.get(&(*dep, name)).filter(|m| m.exported)
        })
    }

    /// The names in the text of the macro `name` for a call in the crate
    /// `krate` outside the repo.
    fn far_names(&self, krate: u32, name: u32) -> impl Iterator<Item = u32> + '_ {
        let own = self.far_macros.get(&(krate, name));
        let given = self.given(krate, name).filter(move |_| own.is_none());
        own.into_iter()
            .chain(given)
            .flat_map(|m| m.names.iter().copied())
    }

    /// What the arguments of a macro call in scope `m` can declare. `words`
    /// is for their own tokens, and `calls` holds the macros in them.
    pub fn argument_words(&self, m: u32, words: u32, calls: impl Iterator<Item = u32>) -> u32 {
        let krate = self.scopes[m as usize].krate;
        calls.fold(words, |words, c| {
            words
                | if self.is_far(m) {
                    self.far_words(krate, c)
                } else {
                    self.near_words(Some(krate), c)
                }
        })
    }

    pub fn name(&self, n: u32) -> &str {
        &self.names.names[n as usize]
    }

    /// The crate of the scope `m`.
    fn crate_of(&self, m: u32) -> &Crate<'a> {
        &self.crates[self.scopes[m as usize].krate as usize]
    }

    /// True for a scope of a crate outside the repo.
    pub fn is_far(&self, m: u32) -> bool {
        self.crate_of(m).far
    }

    /// True for an instance of a file outside the repo.
    pub fn is_far_file(&self, inst: u32) -> bool {
        self.is_far(self.insts[inst as usize].scopes)
    }

    /// True for a trait of a crate outside the repo.
    pub fn is_far_trait(&self, t: Def) -> bool {
        matches!(t, Def::Trait(t) if self.is_far_file(self.traits[t as usize]))
    }

    pub fn file_of(&self, inst: u32) -> &File<'a> {
        &self.files[self.insts[inst as usize].file as usize]
    }

    pub fn fn_decl(&self, f: u32) -> &'a FnDecl {
        let inst = self.fns[f as usize];
        let base = self.insts[inst as usize].fns;
        let decls = self.file_of(inst).decls;
        &decls.fns[(f - base) as usize]
    }

    /// The nearest scope of `m` that is a module and no block.
    pub fn module(&self, mut m: u32) -> u32 {
        while let (true, Some(up)) = (
            self.scopes[m as usize].block,
            self.scopes[m as usize].parent,
        ) {
            m = up;
        }
        m
    }

    /// True when `inner` is `outer` or stands inside it.
    pub fn within(&self, outer: u32, mut inner: u32) -> bool {
        loop {
            if inner == outer {
                return true;
            }
            match self.scopes[inner as usize].parent {
                Some(up) => inner = up,
                None => return false,
            }
        }
    }

    /// True when a Cargo package holds the file of scope `m`.
    pub fn has_crate(&self, m: u32) -> bool {
        self.edition(m) != NO_EDITION
    }

    pub fn edition(&self, m: u32) -> u16 {
        self.crates[self.scopes[m as usize].krate as usize].edition
    }

    /// The edition whose prelude scope `m` sees. Without a manifest it is the
    /// newest one, because it holds each name of the older ones.
    fn prelude_year(&self, m: u32) -> u16 {
        match self.edition(m) {
            NO_EDITION => u16::MAX,
            year => year,
        }
    }

    /// Whether code in scope `from` can name an item of scope `at`. `None`
    /// when a `pub(in path)` leaves it open.
    pub fn visible(&self, vis: Vis, at: u32, from: u32) -> Option<bool> {
        let same = self.scopes[at as usize].krate == self.scopes[from as usize].krate;
        let module = self.module(at);
        match vis {
            Vis::Public => Some(true),
            Vis::Crate => Some(same),
            Vis::Private => Some(self.within(module, from) || self.within(at, from)),
            Vis::Limited if !same => Some(false),
            Vis::Limited => match self.scopes[module as usize].parent {
                Some(up) if self.within(up, from) => Some(true),
                _ => None,
            },
        }
    }
}

/// One `mod name;`: its scope, its place in the items of the scope, and the
/// files that can hold it, each with the directory of its child modules.
pub struct ModuleFile {
    pub scope: u32,
    pub item: usize,
    pub files: Vec<(String, String)>,
}

/// The module files that the file `path` names. `dir` is the directory of
/// its child modules.
pub fn module_files(d: &Decls, path: &str, dir: &str) -> Vec<ModuleFile> {
    let mut dirs = vec![dir.to_string(); d.scopes.len()];
    let mut out = Vec::new();
    // The child scopes come after their parents, so this order works.
    for (i, s) in d.scopes.iter().enumerate() {
        for it in &s.items {
            if let ItemKind::Scope(n) = it.kind {
                dirs[n as usize] = join(&dirs[i], &d.names[it.name as usize]);
            }
        }
    }
    for (i, s) in d.scopes.iter().enumerate() {
        for (item, it) in s.items.iter().enumerate() {
            let ItemKind::File(n) = it.kind else { continue };
            let (name, attr) = &s.files[n as usize];
            let sub = join(&dirs[i], &d.names[*name as usize]);
            let usual = vec![
                (format!("{sub}.rs"), sub.clone()),
                (format!("{sub}/mod.rs"), sub),
            ];
            let files = match attr {
                // The rule for a path inside an inline module differs.
                Some(_) if i > 0 => continue,
                Some(p) => {
                    let paths = p.split('\n').filter_map(|p| {
                        let f = normalize(&join(dirname(path), p.trim_start_matches('?')))?;
                        let d = dirname(&f).to_string();
                        Some((f, d))
                    });
                    let mut paths: Vec<_> = paths.collect();
                    if p.split('\n').all(|p| p.starts_with('?')) {
                        paths.extend(usual);
                    }
                    paths
                }
                None => usual,
            };
            out.push(ModuleFile {
                scope: i as u32,
                item,
                files,
            });
        }
    }
    out
}

/// Removes `.` and `..`; `None` when the path leaves the repo.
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

/// The methods that the traits in scope have, by name, with one bit for each
/// receiver form. `open` is set when a trait can be in scope that this index
/// does not know.
#[derive(Default)]
pub struct TraitScope {
    /// The forms, and the trait when only one has the name.
    pub methods: HashMap<u32, (u8, Def)>,
    /// The traits that are in scope for certain.
    pub traits: HashSet<Def>,
    pub open: bool,
}

impl TraitScope {
    fn add(&mut self, name: u32, bit: u8, def: Def) {
        let e = self.methods.entry(name).or_insert((0, def));
        e.0 |= bit;
        if e.1 != def {
            e.1 = Def::Opaque;
        }
    }
}

/// The bit of a receiver form in [`TraitScope::methods`].
pub fn form_bit(form: Form) -> u8 {
    match form {
        Form::None => 0,
        Form::Value => 1,
        Form::Ref => 2,
        Form::RefMut => 4,
        Form::Typed => 8,
    }
}

type Key = (u32, u32, bool, Option<u32>);

/// Name lookup over one [`World`], with a memo. Each thread has its own.
pub struct Names<'w> {
    pub w: &'w World<'w>,
    memo: RefCell<HashMap<Key, Option<Def>>>,
    active: RefCell<Vec<Key>>,
    /// The answers below the outermost lookup that a cycle can make too
    /// small. A second use in that lookup takes them, or the time explodes.
    partial: RefCell<HashMap<Key, Option<Def>>>,
    /// Set when a lookup met a name that is still in progress.
    cycle: Cell<bool>,
    scopes: RefCell<HashMap<u32, Rc<TraitScope>>>,
}

/// The macros of the standard library that take expressions and run them. In
/// each other one the arguments are no code: `cfg!(not(unix))` calls nothing.
const CODE_MACROS: [&str; 24] = [
    "assert",
    "assert_eq",
    "assert_matches",
    "assert_ne",
    "dbg",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_matches",
    "debug_assert_ne",
    "eprint",
    "eprintln",
    "format",
    "format_args",
    "matches",
    "panic",
    "print",
    "println",
    "todo",
    "try",
    "unimplemented",
    "unreachable",
    "vec",
    "write",
    "writeln",
];

impl<'w> Names<'w> {
    pub fn new(w: &'w World<'w>) -> Self {
        Names {
            w,
            memo: RefCell::default(),
            active: RefCell::default(),
            partial: RefCell::default(),
            cycle: Cell::new(false),
            scopes: RefCell::default(),
        }
    }

    /// Looks `name` up in one scope: its items, its `use` lines, its globs.
    /// `types` picks the namespace. `from` is the scope that a glob serves.
    fn in_scope(&self, m: u32, name: u32, types: bool, from: Option<u32>) -> Option<Def> {
        let key = (m, name, types, from);
        if let Some(hit) = self.memo.borrow().get(&key) {
            return *hit;
        }
        if self.active.borrow().contains(&key) {
            self.cycle.set(true);
            return None;
        }
        if let Some(hit) = self.partial.borrow().get(&key) {
            self.cycle.set(true);
            return *hit;
        }
        if self.active.borrow().len() > 64 {
            return Some(Def::Opaque);
        }
        self.active.borrow_mut().push(key);
        let before = self.cycle.replace(false);
        let out = self.search(m, name, types, from);
        self.active.borrow_mut().pop();
        // Only the outermost lookup of a cycle has a full answer.
        let outer = self.active.borrow().is_empty();
        let open = self.cycle.get() && !outer;
        if open {
            self.partial.borrow_mut().insert(key, out);
        } else {
            self.memo.borrow_mut().insert(key, out);
        }
        if outer {
            self.partial.borrow_mut().clear();
        }
        self.cycle.set(before || open);
        out
    }

    fn search(&self, m: u32, name: u32, types: bool, from: Option<u32>) -> Option<Def> {
        let w = self.w;
        let s = &w.scopes[m as usize];
        let seen = |vis: Vis| from.map_or(Some(true), |f| w.visible(vis, m, f));
        if w.crate_of(m).macros_only {
            return Some(Def::NoType);
        }
        if w.crate_of(m).no_traits {
            return Some(Def::Opaque);
        }
        let far = w.is_far(m);
        let mut found: Vec<Def> = Vec::new();
        let (mut cfg, mut looped, mut no_type) = (false, false, false);
        let mut made = false;
        for (vis, has_cfg, def) in s.items.get(&name).map_or(&[][..], Vec::as_slice) {
            if !self.in_namespace(*def, types) {
                no_type |= *def == Def::NoType;
                continue;
            }
            match seen(*vis) {
                Some(true) => found.push(*def),
                Some(false) => continue,
                None => return Some(Def::Opaque),
            }
            cfg |= has_cfg;
        }
        for u in s.uses.iter().filter(|u| u.local == name) {
            if far && self.is_off(m, &u.path) {
                continue;
            }
            match seen(u.vis) {
                Some(true) => {}
                Some(false) => continue,
                None => return Some(Def::Opaque),
            }
            let outer = self.cycle.replace(false);
            let hit = self.import(m, &u.path, types);
            let other = hit.is_none() && self.import(m, &u.path, !types).is_some();
            let cycled = self.cycle.get();
            self.cycle.set(outer || cycled);
            match hit {
                // It is in the namespace of macros, so it hides no name here.
                Some(Def::NoType) => no_type = true,
                Some(d) => {
                    cfg |= u.cfg;
                    found.push(d);
                }
                None if other => {}
                None if cycled => looped = true,
                // A `use` that leads nowhere: something is not visible here.
                None => return Some(Def::Opaque),
            }
        }
        found.dedup();
        let globs: Vec<&Use> = s.uses.iter().filter(|u| u.local == w.words.star).collect();
        match found[..] {
            // Without the `cfg`, a glob can take its place.
            [_] if cfg && !globs.is_empty() => {}
            [d] => return Some(d),
            [] if looped => return Some(Def::Opaque),
            [] => {}
            _ => return Some(Def::Opaque),
        }
        let may = if types {
            WORD_USE | WORD_MOD | WORD_TRAIT | WORD_TYPE | WORD_ANY
        } else {
            WORD_USE | WORD_VALUE | WORD_TYPE | WORD_ANY
        };
        for (i, (path, words)) in s.macros.iter().enumerate() {
            let words = self.macro_words(m, path, *words).0;
            if far && words & (WORD_ANY | WORD_GLOB) == 0 && !s.macro_names[i].contains(&name) {
                // Each name comes from the call or from the text of the macro.
                let last = path.last().copied().unwrap_or(name);
                let mut names = w.far_names(w.scopes[m as usize].krate, last);
                if !names.any(|n| n == name) {
                    continue;
                }
            }
            if words & may == WORD_USE && self.gives_macros(m, path) {
                no_type = true;
                continue;
            }
            match words & may {
                0 => {}
                // The macro can only make a type of that name.
                WORD_TYPE if far && types => made = true,
                _ => return Some(Def::Opaque),
            }
        }
        let mut open = false;
        for u in globs {
            if seen(u.vis) == Some(false) || far && self.is_off(m, &u.path) {
                continue;
            }
            let outer = self.cycle.replace(false);
            let target = self.import(m, &u.path, true);
            let cycled = self.cycle.get();
            self.cycle.set(outer || cycled);
            let hit = match target {
                // The path of the glob needs the item that has the `cfg`.
                None if cycled && (!found.is_empty() || made) => None,
                // The values of another crate are not known.
                Some(Def::Scope(g)) if !types && w.is_far(g) => {
                    open = true;
                    None
                }
                Some(Def::Scope(g)) if g != m => match self.in_scope(g, name, types, Some(m)) {
                    Some(Def::NoType) => {
                        no_type = true;
                        None
                    }
                    hit => hit,
                },
                Some(Def::Scope(_)) => None,
                // The variants of an enum are values.
                Some(Def::FarType) if types => None,
                Some(Def::Adt(a)) => self.variant(a, name).filter(|_| !types),
                Some(Def::Std(StdKind::Mod, p)) if types => table()
                    .find(&format!("{p}::{}", w.name(name)))
                    .map(|(k, p)| Def::Std(k, p)),
                Some(Def::Opaque) if far && types => match self.in_each(m, &u.path, name) {
                    Some(None | Some(Def::NoType)) => None,
                    Some(_) => Some(Def::Opaque),
                    None => {
                        open = true;
                        None
                    }
                },
                _ => {
                    open = true;
                    None
                }
            };
            if let Some(d) = hit {
                found.push(if u.cfg || made { Def::Opaque } else { d });
            }
        }
        found.dedup();
        match found[..] {
            [_] if cfg && open => Some(Def::Opaque),
            [d] => Some(d),
            [] if open => Some(Def::Opaque),
            [] if no_type || far && self.has_macro(m, name) => Some(Def::NoType),
            [] if made => Some(Def::FarType),
            [] => None,
            _ => Some(Def::Opaque),
        }
    }

    fn in_namespace(&self, d: Def, types: bool) -> bool {
        match d {
            Def::Opaque => true,
            Def::NoType => false,
            Def::Scope(_) | Def::Trait(_) | Def::Alias(_) | Def::Std(..) | Def::FarType => types,
            Def::Fn(_) | Def::Const(_) | Def::Variant(..) => !types,
            Def::Adt(a) => types || !self.adt(a).is_enum,
        }
    }

    pub fn adt(&self, a: u32) -> &'w crate::types::AdtDecl {
        let inst = self.w.adts[a as usize];
        let d = self.w.files[self.w.insts[inst as usize].file as usize].decls;
        &d.adts[(a - self.w.insts[inst as usize].adts) as usize]
    }

    /// The variant `name` of the enum `a`.
    pub fn variant(&self, a: u32, name: u32) -> Option<Def> {
        let names = &self.w.file_of(self.w.adts[a as usize]).names;
        let d = self.adt(a);
        if !d.is_enum {
            return None;
        }
        let mut hits = d
            .variants
            .iter()
            .enumerate()
            .filter(|(_, v)| names[v.name as usize] == name);
        match (hits.next(), hits.next()) {
            (Some((i, _)), None) => Some(Def::Variant(a, i as u32)),
            (None, _) => None,
            _ => Some(Def::Opaque),
        }
    }

    /// Looks a single name up from scope `m`: the blocks around it, its
    /// module, the crate names, the prelude.
    pub fn single(&self, m: u32, name: u32, types: bool) -> Option<Def> {
        let w = self.w;
        let mut at = m;
        loop {
            match self.in_scope(at, name, types, None) {
                None | Some(Def::NoType) => {}
                found => return found,
            }
            match w.scopes[at as usize].parent {
                Some(up) if w.scopes[at as usize].block => at = up,
                _ => break,
            }
        }
        if !types {
            return None;
        }
        let krate = &w.crates[w.scopes[m as usize].krate as usize];
        let root = &w.scopes[krate.root as usize];
        let renamed = root
            .uses
            .iter()
            .any(|u| u.local == name && u.path[0] == w.words.empty);
        if renamed && at != krate.root {
            let found = self.in_scope(krate.root, name, true, None);
            return found.filter(|d| *d != Def::NoType);
        }
        self.extern_crate(m, name).or_else(|| {
            let hit = table().prelude(w.prelude_year(m))?.get(w.name(name))?;
            Some(Def::Std(hit.0, hit.1))
        })
    }

    fn extern_crate(&self, m: u32, name: u32) -> Option<Def> {
        let w = self.w;
        let krate = &w.crates[w.scopes[m as usize].krate as usize];
        let text = w.name(name);
        let seen = krate.externs.and_then(|e| e.get(text));
        // Only code below `#[cfg(test)]` can name a dev-dependency.
        let test = w.scopes[m as usize].cfg.is_some();
        let dev = || krate.package.dev_externs.get(text).filter(|_| test);
        match seen.or_else(dev) {
            Some(Some(root)) => Some(match w.by_root.get(root.as_str()) {
                Some(k) => Def::Scope(w.crates[*k as usize].root),
                None => Def::Opaque,
            }),
            Some(None) => Some(Def::Opaque),
            None => match text {
                "std" | "core" | "alloc" => table().find(text).map(|(k, p)| Def::Std(k, p)),
                _ => None,
            },
        }
    }

    /// Looks up the path of a `use` in scope `m`.
    fn import(&self, m: u32, path: &[u32], types: bool) -> Option<Def> {
        if let (true, true, [head @ .., last]) = (self.w.is_far(m), types, path) {
            if let Some(hit) = self.in_each(m, head, *last) {
                return Some(hit.unwrap_or(Def::Opaque));
            }
        }
        // Before 2018 such a path starts at the crate root.
        let words = &self.w.words;
        let first = *path.first()?;
        // `std` is a crate in each edition.
        let clear = [words.this, words.up].contains(&first)
            || (!self.w.has_crate(m) && self.w.name(first) == "std");
        if self.w.edition(m) < 2018 && !clear {
            return if self.w.is_far(m) {
                self.old_import(m, path, types)
            } else {
                Some(Def::Opaque)
            };
        }
        let at = &self.w.scopes[m as usize];
        if !at.block && (types || path.len() > 1) {
            // In the `use` of a module, an item that a macro writes can never
            // take the place of a crate: the compiler gives an error. A block
            // also sees the names around it, so it goes the long way.
            // `use x::x` binds a macro or a value: two things of that name in
            // the path namespace give an error too.
            let mut uses = at.uses.iter();
            let own = at.items.contains_key(&path[0])
                || uses.any(|u| u.local == path[0] && u.path[0] != path[0]);
            if let (Some(Def::Scope(k)), false) = (self.extern_crate(m, path[0]), own) {
                return self.walk(m, Def::Scope(k), 1, path, types);
            }
        }
        self.path(m, path, types)
    }

    /// Looks up the path of a `use` before the edition 2018, in a crate
    /// outside the repo.
    fn old_import(&self, m: u32, path: &[u32], types: bool) -> Option<Def> {
        let w = self.w;
        let skip = usize::from([w.words.krate, w.words.empty].contains(&path[0]));
        let first = *path.get(skip)?;
        let root = w.crate_of(m).root;
        let known = path[0] != w.words.empty && {
            let s = &w.scopes[root as usize];
            s.items.contains_key(&first) || s.uses.iter().any(|u| u.local == first)
        };
        match self.extern_crate(m, first) {
            Some(d) if !known => self.walk(m, d, skip + 1, path, types),
            _ => self.walk(m, Def::Scope(root), skip, path, types),
        }
    }

    /// Looks a path up from scope `m`. `None` when no such name is there.
    pub fn path(&self, m: u32, path: &[u32], types: bool) -> Option<Def> {
        let w = self.w;
        let (first, last) = (*path.first()?, path.len() - 1);
        let mut at = 1;
        let cur = if first == w.words.krate {
            if w.edition(m) == NO_EDITION {
                return Some(Def::Opaque);
            }
            Def::Scope(w.crates[w.scopes[m as usize].krate as usize].root)
        } else if first == w.words.this {
            Def::Scope(w.module(m))
        } else if first == w.words.up {
            Def::Scope(self.parent(w.module(m))?)
        } else if first == w.words.empty {
            at = 2;
            self.extern_crate(m, *path.get(1)?).unwrap_or(Def::Opaque)
        } else {
            self.single(m, first, types || last > 0)?
        };
        self.walk(m, cur, at, path, types)
    }

    /// Follows `path` from its segment `at`, which is a name of `cur`.
    fn walk(&self, m: u32, mut cur: Def, mut at: usize, path: &[u32], types: bool) -> Option<Def> {
        let (w, last) = (self.w, path.len() - 1);
        while at <= last {
            let types = types || at < last;
            let name = path[at];
            cur = match cur {
                Def::Scope(g) if name == w.words.up => Def::Scope(self.parent(g)?),
                // The values of another crate are not known.
                Def::Scope(g) if w.is_far(g) && !types => return Some(Def::Opaque),
                Def::Scope(g) if w.crate_of(g).no_traits => {
                    return Some(if at < last { Def::Opaque } else { Def::FarType });
                }
                Def::Scope(g) if w.is_far(g) => {
                    let from = (!w.is_far(m)).then(|| w.crate_of(m).root);
                    if let Some(hit) = (at < last)
                        .then(|| self.in_each(g, &[w.words.this, name], path[at + 1]))
                        .flatten()
                        .filter(|_| at + 1 == last)
                    {
                        return Some(hit.unwrap_or(Def::Opaque));
                    }
                    // The compiler found the name, so with `None` this index
                    // missed it.
                    match self.in_scope(g, name, true, from) {
                        Some(d) => d,
                        None if self.cycle.get() => return None,
                        None => return Some(Def::Opaque),
                    }
                }
                Def::Scope(g) => {
                    // Another crate sees only what is `pub`.
                    let (here, there) = (w.scopes[m as usize].krate, w.scopes[g as usize].krate);
                    let from = (here != there).then(|| w.crates[here as usize].root);
                    self.in_scope(g, name, types, from)?
                }
                Def::Adt(a) => self.variant(a, name)?,
                Def::Std(StdKind::Mod, p) => table()
                    .find(&format!("{p}::{}", w.name(name)))
                    .map_or(Def::Opaque, |(k, p)| Def::Std(k, p)),
                // A module can have the name of a type: `std::str`.
                Def::Std(_, p) => {
                    let hit = table().find(&format!("{p}::{}", w.name(name)));
                    hit.map(|(k, p)| Def::Std(k, p))?
                }
                Def::Opaque | Def::FarType | Def::NoType => return Some(Def::Opaque),
                Def::Trait(_) if w.is_far_trait(cur) => return Some(Def::Opaque),
                _ => return None,
            };
            at += 1;
        }
        Some(cur)
    }

    /// The modules that the glob or path `path` of scope `m` can mean, when a
    /// `cfg` picks one of many: `#[cfg(unix)] mod imp; #[cfg(windows)] mod imp;`.
    fn choices(&self, m: u32, path: &[u32]) -> Vec<u32> {
        let words = &self.w.words;
        let (at, name) = match path {
            [name] => (m, name),
            [this, name] if *this == words.this => (m, name),
            [krate, name] if *krate == words.krate => (self.w.crate_of(m).root, name),
            _ => return Vec::new(),
        };
        let s = &self.w.scopes[at as usize];
        let items = s.items.get(name).map_or(&[][..], Vec::as_slice);
        let all = items.iter().filter_map(|(_, _, d)| match d {
            Def::Scope(g) => Some(*g),
            _ => None,
        });
        let all: Vec<u32> = all.collect();
        let alone = all.len() == items.len() && !s.uses.iter().any(|u| u.local == *name);
        if alone && all.len() > 1 {
            all
        } else {
            Vec::new()
        }
    }

    /// Looks the type `name` up in each of the [`Self::choices`] for `path`.
    /// `None` when there are none.
    fn in_each(&self, m: u32, path: &[u32], name: u32) -> Option<Option<Def>> {
        let mut hits: Vec<Def> = Vec::new();
        let all = self.choices(m, path);
        for g in &all {
            hits.extend(self.in_scope(*g, name, true, Some(m)));
        }
        hits.dedup();
        (!all.is_empty()).then_some(match hits[..] {
            [] => None,
            [d] => Some(d),
            _ => Some(Def::Opaque),
        })
    }

    /// True when each `use` that the macro `path` writes in scope `m` names a
    /// crate of procedural macros. The macro is of a crate outside the repo.
    fn gives_macros(&self, m: u32, path: &[u32]) -> bool {
        let w = self.w;
        let krate = w.scopes[m as usize].krate;
        let known = path.last().and_then(|n| w.far_macros.get(&(krate, *n)));
        known.is_some_and(|k| {
            k.heads.iter().all(|h| match self.extern_crate(m, *h) {
                Some(Def::Scope(g)) => w.crate_of(g).macros_only,
                _ => false,
            })
        })
    }

    /// True when the `use` path of a crate outside the repo names a crate
    /// that this build does not have.
    fn is_off(&self, m: u32, path: &[u32]) -> bool {
        let w = self.w;
        let words = [w.words.empty, w.words.krate];
        let first = path.iter().find(|n| !words.contains(n));
        let externs = w.crate_of(m).externs;
        first.is_some_and(|n| {
            let root = externs.and_then(|e| e.get(w.name(*n)));
            root.is_some_and(|r| r.as_deref() == Some(OFF))
        })
    }

    /// True when the scope `g` of a crate outside the repo gives a macro of
    /// that name to other crates.
    fn has_macro(&self, g: u32, name: u32) -> bool {
        let krate = self.w.scopes[g as usize].krate;
        let known = self.w.far_macros.get(&(krate, name));
        self.w.crates[krate as usize].root == g && known.is_some_and(|m| m.exported)
    }

    fn parent(&self, m: u32) -> Option<u32> {
        self.w.scopes[m as usize].parent.map(|p| self.w.module(p))
    }

    /// The traits whose methods a call in scope `m` can use without a bound.
    pub fn traits(&self, m: u32) -> Rc<TraitScope> {
        if let Some(t) = self.scopes.borrow().get(&m) {
            return Rc::clone(t);
        }
        let mut out = TraitScope::default();
        let mut at = m;
        loop {
            self.collect_traits(at, at, true, &mut out, &mut Vec::new());
            match self.w.scopes[at as usize].parent {
                Some(up) if self.w.scopes[at as usize].block => at = up,
                _ => break,
            }
        }
        match table().prelude(self.w.prelude_year(m)) {
            Some(p) => {
                for (_, path) in p.values().filter(|x| x.0 == StdKind::Trait) {
                    self.add_std_trait(path, true, &mut out);
                }
            }
            None => out.open = true,
        }
        let out = Rc::new(out);
        self.scopes.borrow_mut().insert(m, Rc::clone(&out));
        out
    }

    /// Adds what scope `g` gives to scope `from`. `sure` is false below an
    /// import that a `cfg` can take away.
    fn collect_traits(
        &self,
        g: u32,
        from: u32,
        sure: bool,
        out: &mut TraitScope,
        seen: &mut Vec<u32>,
    ) {
        if seen.contains(&g) {
            return;
        }
        seen.push(g);
        let w = self.w;
        let s = &w.scopes[g as usize];
        let hidden = |vis: Vis| w.visible(vis, g, from) == Some(false);
        for (vis, cfg, d) in s.items.values().flatten() {
            if let (Def::Trait(t), false) = (d, hidden(*vis)) {
                self.add_trait(*t, sure && !cfg, out);
            }
        }
        for (path, words) in &s.macros {
            out.open |= self.can_import(g, path, *words);
        }
        for u in s.uses.iter().filter(|u| !hidden(u.vis)) {
            if w.is_far(g) && self.is_off(g, &u.path) {
                continue;
            }
            let d = self.import(g, &u.path, true);
            let sure = sure && !u.cfg;
            if u.local == w.words.star {
                match d {
                    Some(Def::Scope(k)) => self.collect_traits(k, from, sure, out, seen),
                    Some(Def::Adt(_) | Def::FarType) => {}
                    Some(Def::Opaque) if w.is_far(g) && !self.choices(g, &u.path).is_empty() => {
                        for k in self.choices(g, &u.path) {
                            self.collect_traits(k, from, false, out, seen);
                        }
                    }
                    Some(Def::Std(StdKind::Mod, p)) => {
                        for t in table().traits_of(p) {
                            self.add_std_trait(t, sure, out);
                        }
                    }
                    _ => out.open = true,
                }
                continue;
            }
            match d {
                Some(Def::Trait(t)) => self.add_trait(t, sure, out),
                Some(Def::Std(StdKind::Trait, p)) => self.add_std_trait(p, sure, out),
                Some(Def::Opaque) | None => {
                    // By convention a trait has an upper-case name. A name in
                    // a type position is a type and no trait.
                    let last = u.path.last().map_or("", |n| w.name(*n));
                    let upper = last.starts_with(|c: char| c.is_uppercase())
                        && !(last.contains('_') && !last.contains(|c: char| c.is_lowercase()));
                    let dir = w.crates[s.krate as usize].package.dir.as_str();
                    let first = u.path.first().copied().unwrap_or(w.words.empty);
                    let typed = (w.edition(g) >= 2021 && s.typed.contains(&u.local))
                        || (self.is_outside(g, first) && w.typed.contains(&(dir, u.path.clone())));
                    let value = d.is_none() && self.import(g, &u.path, false).is_some();
                    out.open |= upper && !typed && !value;
                }
                _ => {}
            }
        }
    }

    pub fn add_trait(&self, t: u32, sure: bool, out: &mut TraitScope) {
        for f in &self.w.trait_fns[t as usize] {
            let inst = self.w.fns[*f as usize];
            let file = self.w.file_of(inst);
            let d = &file.decls.fns[(f - self.w.insts[inst as usize].fns) as usize];
            out.open |= file.names[d.name as usize] == self.w.any_method;
            out.add(file.names[d.name as usize], form_bit(d.form), Def::Trait(t));
        }
        if sure {
            out.traits.insert(Def::Trait(t));
        }
    }

    pub fn add_std_trait(&self, path: &'static str, sure: bool, out: &mut TraitScope) {
        let def = Def::Std(StdKind::Trait, path);
        if sure {
            out.traits.insert(def);
        }
        for (name, form) in table().methods(path) {
            // A name that no Rust file holds is no method that a call has.
            if let Some(n) = self.w.names.find(name) {
                out.add(n, form_bit(*form), def);
            }
        }
    }

    /// True when a macro call in scope `m` can bring a trait into scope.
    pub fn can_import(&self, m: u32, path: &[u32], words: u32) -> bool {
        self.macro_words(m, path, words).0 & (WORD_USE | WORD_TRAIT | WORD_MOD | WORD_ANY) != 0
    }

    /// True when each argument of a macro call is an expression that the
    /// macro takes as it is written, in the same scope.
    pub fn keeps_arguments(&self, m: u32, path: &[u32]) -> bool {
        let (words, plain) = self.macro_words(m, path, 0);
        plain && words & !(WORD_VALUE | WORD_TYPE) == 0
    }

    /// True when a call in scope `m` can reach a macro of the repo.
    pub fn is_repo_macro(&self, m: u32, path: &[u32]) -> bool {
        path.last()
            .is_some_and(|n| self.repo_macro(m, *n).is_some())
    }

    /// The macro of the repo that a call in scope `m` can reach. A macro
    /// without an attribute stays in its module and the modules below it.
    fn repo_macro(&self, m: u32, name: u32) -> Option<&Macro> {
        let k = self.w.macros.get(&name)?;
        (k.far || k.homes.iter().any(|h| self.w.within(*h, m))).then_some(k)
    }

    /// The words of a macro call as repo-wide names.
    pub fn use_path(&self, used: &MacroUse, names: &[u32]) -> Vec<u32> {
        used.path.iter().map(|n| names[*n as usize]).collect()
    }

    /// What a macro call can declare, and whether each argument is a whole
    /// expression. A macro this index does not know can declare anything.
    fn macro_words(&self, m: u32, path: &[u32], words: u32) -> (u32, bool) {
        const UNKNOWN: (u32, bool) = (WORD_ANY, false);
        let w = self.w;
        let (Some(first), Some(name)) = (path.first(), path.last()) else {
            return UNKNOWN;
        };
        let std = table().is_macro(w.name(*name));
        let code = CODE_MACROS.contains(&w.name(*name));
        if w.is_far(m) {
            // Inside a crate outside the repo.
            return (
                w.far_words(w.scopes[m as usize].krate, *name) | words,
                false,
            );
        }
        let mut foreign = false;
        if path.len() > 1 {
            let local = [w.words.krate, w.words.this, w.words.up].contains(first);
            if !local {
                match w.name(*first) {
                    "std" | "core" | "alloc" => return if std { (0, code) } else { UNKNOWN },
                    _ => {}
                }
                match self.single(m, *first, true) {
                    Some(Def::Scope(g)) if w.is_far(g) => {
                        return match w.far_macros.get(&(w.scopes[g as usize].krate, *name)) {
                            Some(k) if k.exported && path.len() == 2 => (k.words | words, false),
                            _ => UNKNOWN,
                        }
                    }
                    Some(Def::Scope(_)) => {}
                    _ => return UNKNOWN,
                }
            }
        } else {
            let mut at = Some(m);
            while let Some(k) = at {
                let s = &w.scopes[k as usize];
                for u in &s.uses {
                    // The macro can come from this import. Only its first
                    // name matters: a macro is no item of a module here.
                    let glob = u.local == w.words.star;
                    if u.local == *name || glob {
                        let far = match u.path.first() {
                            Some(f) if *f == w.words.empty => true,
                            Some(f) if glob && u.path.len() > 1 => self.is_foreign(k, *f),
                            Some(f) => self.is_foreign(k, *f),
                            None => true,
                        };
                        if far && !glob {
                            let known = (u.path.len() == 2 && u.path[0] != w.words.empty)
                                .then(|| self.extern_crate(k, u.path[0]));
                            if let Some(Some(Def::Scope(g))) = known {
                                let key = (w.scopes[g as usize].krate, u.path[1]);
                                if let Some(k) = w.far_macros.get(&key).filter(|k| k.exported) {
                                    return (k.words | words, false);
                                }
                            }
                            return UNKNOWN;
                        }
                        foreign |= far;
                    }
                }
                at = s.parent;
            }
        }
        if let Some(k) = self.repo_macro(m, *name) {
            if foreign && !k.crates.contains(&w.scopes[m as usize].krate) {
                return UNKNOWN;
            }
            return (if k.plain { k.words } else { k.words | words }, k.plain);
        }
        if std && !foreign {
            return (0, code);
        }
        let given = w.given_words(w.scopes[m as usize].krate, *name);
        given.map_or(UNKNOWN, |own| (own | words, false))
    }

    /// True when a `use` gives the name of `path` to another item.
    pub fn is_renamed(&self, m: u32, path: &[u32]) -> bool {
        let mut at = Some(m);
        while let (Some(k), Some(first)) = (at, path.first()) {
            let s = &self.w.scopes[k as usize];
            if s.uses
                .iter()
                .any(|u| u.local == *first && u.path.last() != Some(first))
            {
                return true;
            }
            at = s.parent.filter(|_| s.block);
        }
        false
    }

    /// True when `path` leads to the standard library or to a crate that is
    /// not in the repo.
    pub fn is_external(&self, mut m: u32, path: &[u32]) -> bool {
        let Some(first) = path.first() else {
            return false;
        };
        let words = &self.w.words;
        if [words.krate, words.this, words.up].contains(first) {
            return false;
        }
        if *first == words.empty || (path.len() > 1 && self.is_outside(m, *first)) {
            return true;
        }
        if path.len() > 1 && matches!(self.single(m, *first, true), Some(Def::Std(..))) {
            return true;
        }
        loop {
            let s = &self.w.scopes[m as usize];
            let mut uses = s.uses.iter().filter(|u| u.local == *first);
            match (uses.next(), uses.next()) {
                (Some(u), None) => {
                    let start = u.path.first();
                    return start != Some(first) && self.is_external(m, &u.path)
                        || start.is_some_and(|f| self.is_outside(m, *f));
                }
                (None, _) if s.block && !s.items.contains_key(first) => {}
                _ => return false,
            }
            match s.parent {
                Some(up) => m = up,
                None => return false,
            }
        }
    }

    /// True when `first` names a crate outside the repo and nothing else.
    fn is_outside(&self, m: u32, first: u32) -> bool {
        let words = &self.w.words;
        if [words.krate, words.this, words.up, words.empty].contains(&first) {
            return false;
        }
        match (self.extern_crate(m, first), self.single(m, first, true)) {
            (Some(Def::Opaque), found) => found == Some(Def::Opaque),
            (Some(Def::Scope(g)), found) if self.w.is_far(g) => {
                found == Some(Def::Scope(g)) || found == Some(Def::Opaque)
            }
            _ => false,
        }
    }

    /// True when a path that starts with `first` can leave the repo.
    fn is_foreign(&self, m: u32, first: u32) -> bool {
        let w = self.w;
        if [w.words.krate, w.words.this, w.words.up].contains(&first) {
            return false;
        }
        if matches!(w.name(first), "std" | "core" | "alloc") {
            return false;
        }
        !matches!(self.extern_crate(m, first), Some(Def::Scope(g)) if !w.is_far(g))
            && !w.scopes[m as usize].items.contains_key(&first)
    }
}
