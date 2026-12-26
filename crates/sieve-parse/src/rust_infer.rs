//! Gives each receiver in the Rust code of a repo a type, and finds the one
//! function that each call reaches.
//!
//! A type goes up from an expression to the code around it. No step guesses:
//! a type is what the code writes, or it is `Unknown`. The method lookup
//! tries the same places in the same order as the compiler. It stops when an
//! earlier place can hold a method that this index does not see.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::rust_methods::{
    closure_params, collected, item, std_method, std_result, ENTRY, HASH_MAP, ITER, OPTION, RESULT,
    TREE_MAP, VEC,
};
use crate::rust_std::{table, StdKind};
use crate::rust_world::{Def, Names, TraitScope, World};
use crate::types::{
    Arm, Bodies, Body, Expr, ExprId, FnDecl, Form, ImplDecl, Owner, Pat, PatId, Seg, Stmt, TyExpr,
    TyId,
};

/// The type of an expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    /// Not known, with the first cause.
    Unknown(&'static str),
    Never,
    Prim(&'static str),
    /// A type of the repo: its index in [`World`] and its arguments.
    Adt(u32, Vec<Ty>),
    /// A type of the standard library, by main path.
    Std(&'static str, Vec<Ty>),
    Ref(bool, Box<Ty>),
    Param(u32),
    Tuple(Vec<Ty>),
    Slice(Box<Ty>),
    Array(Box<Ty>),
    /// What an `async fn` gives before `.await`.
    Future(Box<Ty>),
    /// A closure, with what it gives.
    Closure(Box<Ty>),
    Ptr,
}

const PRIMS: [&str; 17] = [
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64",
];
/// The names of the literal types that are no type of the language yet.
pub const INT: &str = "{int}";
const FLOAT: &str = "{float}";

type Map = HashMap<u32, Ty>;
/// The parameter types and the result type of a function.
type Signature = (Vec<Ty>, Ty);
/// The field types of one variant.
type Fields = Rc<Vec<Ty>>;

/// Whether a written type covers a type.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fit {
    Yes,
    No,
    Maybe,
}

fn unknown(t: &Ty) -> bool {
    matches!(t, Ty::Unknown(_))
}

fn has_unknown(t: &Ty) -> bool {
    match t {
        Ty::Unknown(_) => true,
        Ty::Adt(_, a) | Ty::Std(_, a) | Ty::Tuple(a) => a.iter().any(has_unknown),
        Ty::Ref(_, x) | Ty::Slice(x) | Ty::Array(x) | Ty::Future(x) | Ty::Closure(x) => {
            has_unknown(x)
        }
        _ => false,
    }
}

pub fn reference(is_mut: bool, t: Ty) -> Ty {
    if unknown(&t) {
        t
    } else {
        Ty::Ref(is_mut, Box::new(t))
    }
}

pub fn arg(args: &[Ty], i: usize) -> Ty {
    args.get(i)
        .cloned()
        .unwrap_or(Ty::Unknown("generic argument"))
}

/// Puts the types of `map` in place of the type parameters.
fn substitute(t: &Ty, map: &Map) -> Ty {
    let list = |a: &[Ty]| a.iter().map(|x| substitute(x, map)).collect();
    match t {
        Ty::Param(p) => map.get(p).cloned().unwrap_or_else(|| t.clone()),
        Ty::Adt(i, a) => Ty::Adt(*i, list(a)),
        Ty::Std(p, a) => Ty::Std(p, list(a)),
        Ty::Tuple(a) => Ty::Tuple(list(a)),
        Ty::Ref(m, x) => reference(*m, substitute(x, map)),
        Ty::Slice(x) => Ty::Slice(Box::new(substitute(x, map))),
        Ty::Array(x) => Ty::Array(Box::new(substitute(x, map))),
        Ty::Future(x) => Ty::Future(Box::new(substitute(x, map))),
        _ => t.clone(),
    }
}

/// Matches the written type `p` with the type `t`, and notes what each type
/// parameter of `p` stands for.
fn fit(p: &Ty, t: &Ty, map: &mut Map) -> Fit {
    let all = |x: &[Ty], y: &[Ty], map: &mut Map| {
        let mut out = Fit::Yes;
        for (i, a) in x.iter().enumerate() {
            match fit(a, &arg(y, i), map) {
                Fit::No => return Fit::No,
                Fit::Maybe => out = Fit::Maybe,
                Fit::Yes => {}
            }
        }
        out
    };
    match (p, t) {
        (Ty::Param(n), _) => match map.get(n) {
            Some(old) if !has_unknown(old) => {
                if old == t {
                    Fit::Yes
                } else {
                    Fit::Maybe
                }
            }
            _ => {
                if unknown(t) || *t == Ty::Never {
                    return Fit::Maybe;
                }
                map.insert(*n, t.clone());
                if has_unknown(t) {
                    Fit::Maybe
                } else {
                    Fit::Yes
                }
            }
        },
        (Ty::Unknown(_), _) | (_, Ty::Unknown(_) | Ty::Param(_) | Ty::Never) => Fit::Maybe,
        (Ty::Adt(i, x), Ty::Adt(j, y)) if i == j => all(x, y, map),
        (Ty::Std(i, x), Ty::Std(j, y)) if i == j => all(x, y, map),
        // The type of an iterator has no exact name here.
        (Ty::Std(..), Ty::Std(ITER | ENTRY, _)) => Fit::Maybe,
        (Ty::Ref(m, x), Ty::Ref(n, y)) if m == n => fit(x, y, map),
        (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => all(x, y, map),
        (Ty::Slice(x), Ty::Slice(y)) | (Ty::Array(x), Ty::Array(y)) => fit(x, y, map),
        (Ty::Prim(x), Ty::Prim(y)) => match *y {
            _ if x == y => Fit::Yes,
            INT | FLOAT => Fit::Maybe,
            _ => Fit::No,
        },
        (Ty::Ptr, Ty::Ptr) => Fit::Maybe,
        _ => Fit::No,
    }
}

/// Where a written type stands: its lists, its scope, the names it can use.
struct Place<'p> {
    scope: u32,
    types: &'p [TyExpr],
    names: &'p [u32],
    params: &'p [u32],
    self_ty: Option<&'p Ty>,
    /// The associated types of the `impl` around it.
    assoc: &'p [(u32, Ty)],
}

/// What the repo says about its types, ready for each body.
pub struct Engine<'a> {
    pub w: &'a World<'a>,
    /// The self type of each `impl`.
    self_types: Vec<Ty>,
    /// The type parameters of each `impl`.
    impl_params: Vec<Vec<u32>>,
    assoc: Vec<Vec<(u32, Ty)>>,
    /// The trait of each trait `impl`.
    impl_traits: Vec<Option<Def>>,
    /// The functions of each type, by name, with their `impl`.
    methods: HashMap<(u32, u32), Vec<(u32, u32)>>,
    /// The same for the functions of a trait `impl`.
    trait_methods: HashMap<(u32, u32), Vec<(u32, u32)>>,
    /// Traits with an `impl` for something that is no type of the repo.
    wide_traits: HashSet<Def>,
    /// Functions whose `impl` has a self type this index cannot see.
    unplaced: HashSet<(u32, u32)>,
    /// Types that deref to another type of the repo.
    derefs: HashSet<u32>,
    clones: HashSet<u32>,
    iterators: HashSet<u32>,
    /// The names of all trait functions that the repo defines.
    trait_names: HashSet<u32>,
    fixed: Fixed,
}

/// The numbers of the names that the solver asks for.
struct Fixed {
    clone: Option<u32>,
}

/// A found method: the function, what its type parameters are, how it takes
/// its receiver, and whether its `impl` can fail to apply.
struct Hit {
    f: u32,
    map: Map,
    form: Form,
    weak: bool,
    /// True when only the bounds of an inherent `impl` make it weak.
    bounds: bool,
}

enum Own {
    /// The type has no such method.
    Nothing,
    Fn(Hit),
    /// A method of the standard library: its form and its result.
    Std(Form, Ty),
    Stop(&'static str),
}

enum Target {
    Fn(u32, Map),
    /// The result and the type that has the method.
    Std(Ty, Ty),
}

impl<'a> Engine<'a> {
    pub fn new(w: &'a World<'a>) -> Self {
        let mut e = Engine {
            w,
            self_types: Vec::new(),
            impl_params: Vec::new(),
            assoc: Vec::new(),
            impl_traits: Vec::new(),
            methods: HashMap::new(),
            trait_methods: HashMap::new(),
            wide_traits: HashSet::new(),
            unplaced: HashSet::new(),
            derefs: HashSet::new(),
            clones: HashSet::new(),
            iterators: HashSet::new(),
            trait_names: HashSet::new(),
            fixed: Fixed {
                clone: w.names.find("clone"),
            },
        };
        let names = Names::new(w);
        for i in 0..w.impls.len() as u32 {
            e.add_impl(i, &names);
        }
        for (i, inst) in w.fns.iter().enumerate() {
            let f = e.fn_decl(i as u32);
            let name = w.file_of(*inst).names[f.name as usize];
            match f.owner {
                Owner::Free => {}
                Owner::Trait(_) if w.is_far_file(*inst) => {}
                Owner::Trait(_) => {
                    e.trait_names.insert(name);
                }
                Owner::Impl(k) => {
                    let k = w.insts[*inst as usize].impls + k;
                    if e.impl_decl(k).of.is_some() {
                        if let Ty::Adt(a, _) = &e.self_types[k as usize] {
                            let list = e.trait_methods.entry((*a, name)).or_default();
                            list.push((i as u32, k));
                        }
                        continue;
                    }
                    if let Ty::Adt(a, _) = &e.self_types[k as usize] {
                        let list = e.methods.entry((*a, name)).or_default();
                        list.push((i as u32, k));
                    } else {
                        let krate = w.scopes[w.insts[*inst as usize].scopes as usize].krate;
                        e.unplaced.insert((krate, name));
                    }
                }
            }
        }
        for a in 0..w.adts.len() as u32 {
            if names.adt(a).derives_clone {
                e.clones.insert(a);
            }
        }
        e
    }

    fn add_impl(&mut self, i: u32, names: &Names) {
        let w = self.w;
        let inst = w.impls[i as usize];
        let file = w.file_of(inst);
        let d = self.impl_decl(i);
        let scope = w.insts[inst as usize].scopes + d.scope;
        let params: Vec<u32> = d.generics.iter().map(|g| file.names[*g as usize]).collect();
        let mut at = Place {
            scope,
            types: &file.decls.types,
            names: &file.names,
            params: &params,
            self_ty: None,
            assoc: &[],
        };
        let ty = self.lower(d.ty, &at, names, 0);
        at.self_ty = Some(&ty);
        let assoc: Vec<(u32, Ty)> = d
            .assoc
            .iter()
            .map(|(n, t)| (file.names[*n as usize], self.lower(*t, &at, names, 0)))
            .collect();
        let of = d.of.as_ref().map(|path| {
            let path: Vec<u32> = path.iter().map(|s| file.names[s.name as usize]).collect();
            // The trait counts by its last name too, for an unseen import.
            let last = path.last().map_or("", |n| w.name(*n));
            if let Ty::Adt(a, _) = &ty {
                match last {
                    "Deref" | "DerefMut" => {
                        self.derefs.insert(*a);
                    }
                    "Clone" => {
                        self.clones.insert(*a);
                    }
                    "Iterator" => {
                        self.iterators.insert(*a);
                    }
                    _ => {}
                }
            }
            names.path(scope, &path, true).unwrap_or(Def::Opaque)
        });
        if let (Some(t), false) = (of, matches!(ty, Ty::Adt(..))) {
            self.wide_traits.insert(t);
        }
        self.self_types.push(ty);
        self.assoc.push(assoc);
        self.impl_params.push(params);
        self.impl_traits.push(of);
    }

    fn impl_decl(&self, i: u32) -> &'a ImplDecl {
        let inst = self.w.impls[i as usize];
        let base = self.w.insts[inst as usize].impls;
        let decls = self.w.file_of(inst).decls;
        &decls.impls[(i - base) as usize]
    }

    fn fn_decl(&self, f: u32) -> &'a FnDecl {
        self.w.fn_decl(f)
    }

    /// The type that `id` writes at `at`.
    fn lower(&self, id: TyId, at: &Place, names: &Names, depth: u32) -> Ty {
        if depth > 12 {
            return Ty::Unknown("deep type");
        }
        let inner = |t: &TyId| self.lower(*t, at, names, depth + 1);
        match &at.types[id as usize] {
            TyExpr::Other => Ty::Unknown("type form"),
            TyExpr::Infer => Ty::Unknown("no written type"),
            TyExpr::Never => Ty::Never,
            TyExpr::Ptr => Ty::Ptr,
            TyExpr::Ref(m, t) => reference(*m, inner(t)),
            TyExpr::Tuple(a) => Ty::Tuple(a.iter().map(inner).collect()),
            TyExpr::Slice(t) => Ty::Slice(Box::new(inner(t))),
            TyExpr::Array(t) => Ty::Array(Box::new(inner(t))),
            TyExpr::Path(p) => self.lower_path(p, at, names, depth),
        }
    }

    fn lower_path(&self, p: &[Seg], at: &Place, names: &Names, depth: u32) -> Ty {
        let w = self.w;
        let path: Vec<u32> = p.iter().map(|s| at.names[s.name as usize]).collect();
        if path[0] == w.words.self_ty {
            let own = at.self_ty.cloned().unwrap_or(Ty::Unknown("`Self`"));
            return match path[1..] {
                [] => own,
                [name] => {
                    let hit = at.assoc.iter().find(|(n, _)| *n == name);
                    hit.map_or(Ty::Unknown("associated type"), |(_, t)| t.clone())
                }
                _ => Ty::Unknown("associated type"),
            };
        }
        if at.params.contains(&path[0]) {
            return if path.len() == 1 {
                Ty::Param(path[0])
            } else {
                Ty::Unknown("associated type")
            };
        }
        let args: Vec<Ty> = p
            .last()
            .map(|s| {
                let args = s.args.iter();
                args.map(|t| self.lower(*t, at, names, depth + 1)).collect()
            })
            .unwrap_or_default();
        match names.path(at.scope, &path, true) {
            Some(def) => self.named_type(def, args, names, depth),
            None if path.len() == 1 => {
                let prim = PRIMS.iter().find(|q| **q == w.name(path[0]));
                prim.map_or(Ty::Unknown("type not found"), |q| Ty::Prim(q))
            }
            None => Ty::Unknown("type not found"),
        }
    }

    fn named_type(&self, def: Def, mut args: Vec<Ty>, names: &Names, depth: u32) -> Ty {
        match def {
            Def::Adt(a) => {
                let want = names.adt(a).generics.len();
                args.resize(want, Ty::Unknown("generic argument"));
                Ty::Adt(a, args)
            }
            Def::Alias(i) => {
                let inst = self.w.aliases[i as usize];
                let file = self.w.file_of(inst);
                let base = &self.w.insts[inst as usize];
                let d = &file.decls.aliases[(i - base.aliases) as usize];
                let params: Vec<u32> = d.generics.iter().map(|g| file.names[*g as usize]).collect();
                let at = Place {
                    scope: base.scopes + d.scope,
                    types: &file.decls.types,
                    names: &file.names,
                    params: &params,
                    self_ty: None,
                    assoc: &[],
                };
                let ty = self.lower(d.ty, &at, names, depth + 1);
                let map = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (*p, arg(&args, i)))
                    .collect();
                substitute(&ty, &map)
            }
            Def::Std(StdKind::Type, path) => match path {
                "std::io::Result" | "std::thread::Result" => {
                    Ty::Std(RESULT, vec![arg(&args, 0), Ty::Unknown("std type")])
                }
                "std::fmt::Result" => {
                    Ty::Std(RESULT, vec![Ty::Tuple(Vec::new()), Ty::Unknown("std type")])
                }
                _ => Ty::Std(path, args),
            },
            Def::Opaque | Def::FarType => Ty::Unknown("external type"),
            _ => Ty::Unknown("not a type"),
        }
    }
}

/// The result of one call: where it stands and what it reaches.
pub struct Site {
    pub body: u32,
    pub expr: ExprId,
    pub name: u32,
    pub line: u32,
    /// True for `x.f()`, false for `f()` and `T::f()`.
    pub method: bool,
    pub target: Result<u32, &'static str>,
}

/// How a run treats a doubt about traits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A doubt stops the lookup.
    Exact,
    /// A doubt is ignored, so the result is a guess.
    Guess,
}

/// Solves the bodies of one file instance after the other. One thread owns it.
pub struct Solver<'e> {
    e: &'e Engine<'e>,
    names: Names<'e>,
    /// The parameter types and the result type of each function used.
    signatures: RefCell<HashMap<u32, Rc<Signature>>>,
    fields: RefCell<HashMap<(u32, u32), Fields>>,
    mode: Mode,
}

impl<'e> Solver<'e> {
    pub fn new(e: &'e Engine<'e>, mode: Mode) -> Self {
        Solver {
            mode,
            e,
            names: Names::new(e.w),
            signatures: RefCell::default(),
            fields: RefCell::default(),
        }
    }

    /// Finds the target of each call in the file instance `inst`.
    pub fn solve(&self, inst: u32, bodies: &Bodies) -> Vec<Site> {
        let w = self.e.w;
        let names = bodies.names.iter();
        let names = names.map(|n| {
            w.names
                .find(n.trim_start_matches('$'))
                .unwrap_or(w.words.empty)
        });
        let names: Vec<u32> = names.collect();
        let mut sites = Vec::new();
        for (i, b) in bodies.bodies.iter().enumerate() {
            let mut run = Run::new(self, inst, i as u32, b, bodies, &names);
            run.body(b);
            sites.append(&mut run.sites);
        }
        sites
    }

    /// The signature of the function `f`.
    fn signature(&self, f: u32) -> Rc<Signature> {
        if let Some(s) = self.signatures.borrow().get(&f) {
            return Rc::clone(s);
        }
        let (e, w) = (self.e, self.e.w);
        let d = e.fn_decl(f);
        let inst = w.fns[f as usize];
        let (file, base) = (w.file_of(inst), &w.insts[inst as usize]);
        let mut params: Vec<u32> = d.generics.iter().map(|g| file.names[*g as usize]).collect();
        let owner = match d.owner {
            Owner::Impl(k) => Some((base.impls + k) as usize),
            _ => None,
        };
        if let Some(k) = owner {
            params.extend(&e.impl_params[k]);
        }
        let at = Place {
            scope: base.scopes + d.scope,
            types: &file.decls.types,
            names: &file.names,
            params: &params,
            self_ty: owner.map(|k| &e.self_types[k]),
            assoc: owner.map_or(&[], |k| &e.assoc[k]),
        };
        let list = d.params.iter();
        let list = list.map(|t| e.lower(*t, &at, &self.names, 0)).collect();
        let mut ret = match d.ret {
            Some(t) => e.lower(t, &at, &self.names, 0),
            None => Ty::Tuple(Vec::new()),
        };
        if d.is_async {
            ret = Ty::Future(Box::new(ret));
        }
        let out = Rc::new((list, ret));
        self.signatures.borrow_mut().insert(f, Rc::clone(&out));
        out
    }

    /// The type parameters of `f` and of its `impl`.
    fn params_of(&self, f: u32) -> Vec<u32> {
        let (e, w) = (self.e, self.e.w);
        let d = e.fn_decl(f);
        let inst = w.fns[f as usize];
        let names = &w.file_of(inst).names;
        let mut out: Vec<u32> = d.generics.iter().map(|g| names[*g as usize]).collect();
        if let Owner::Impl(k) = d.owner {
            let k = w.insts[inst as usize].impls + k;
            out.extend(&e.impl_params[k as usize]);
        }
        out
    }

    fn adt_params(&self, a: u32) -> Vec<u32> {
        let names = &self.e.w.file_of(self.e.w.adts[a as usize]).names;
        let generics = self.names.adt(a).generics.iter();
        generics.map(|g| names[*g as usize]).collect()
    }

    /// The names of the fields of one variant.
    fn field_names(&self, a: u32, v: u32) -> Vec<u32> {
        let names = &self.e.w.file_of(self.e.w.adts[a as usize]).names;
        let v = &self.names.adt(a).variants[v as usize];
        v.fields.iter().map(|(n, _)| names[*n as usize]).collect()
    }

    /// The written types of the fields of one variant.
    fn field_types(&self, a: u32, v: u32) -> Rc<Vec<Ty>> {
        if let Some(f) = self.fields.borrow().get(&(a, v)) {
            return Rc::clone(f);
        }
        let w = self.e.w;
        let inst = w.adts[a as usize];
        let (file, d) = (w.file_of(inst), self.names.adt(a));
        let params = self.adt_params(a);
        let own = Ty::Adt(a, params.iter().map(|p| Ty::Param(*p)).collect());
        let at = Place {
            scope: w.insts[inst as usize].scopes + d.scope,
            types: &file.decls.types,
            names: &file.names,
            params: &params,
            self_ty: Some(&own),
            assoc: &[],
        };
        let fields = d.variants[v as usize].fields.iter();
        let out: Rc<Vec<Ty>> = Rc::new(
            fields
                .map(|(_, t)| self.e.lower(*t, &at, &self.names, 0))
                .collect(),
        );
        self.fields.borrow_mut().insert((a, v), Rc::clone(&out));
        out
    }
}

/// The walk over one body.
struct Run<'r, 'e> {
    s: &'r Solver<'e>,
    e: &'e Engine<'e>,
    inst: u32,
    index: u32,
    b: &'r Bodies,
    names: &'r [u32],
    scope: u32,
    params: Vec<u32>,
    self_ty: Option<Ty>,
    /// The `impl` around the body.
    home: Option<u32>,
    assoc: &'e [(u32, Ty)],
    /// The traits that the `impl` around the body brings into scope.
    extra: TraitScope,
    /// How many blocks around the walk hold a macro that can import a trait.
    open: u32,
    locals: Vec<(u32, Ty)>,
    sites: Vec<Site>,
    /// The last `collect()` with no written type, and its item.
    collect: Option<(ExprId, Ty)>,
}

impl<'r, 'e> Run<'r, 'e> {
    fn new(
        s: &'r Solver<'e>,
        inst: u32,
        index: u32,
        body: &Body,
        b: &'r Bodies,
        names: &'r [u32],
    ) -> Self {
        let e = s.e;
        let base = &e.w.insts[inst as usize];
        let mut extra = TraitScope::default();
        for owner in [body.owner, body.outer] {
            match owner {
                Owner::Free => {}
                Owner::Trait(t) => s.names.add_trait(base.traits + t, true, &mut extra),
                Owner::Impl(k) => match e.impl_traits[(base.impls + k) as usize] {
                    None => {}
                    Some(Def::Trait(t)) => s.names.add_trait(t, true, &mut extra),
                    Some(Def::Std(StdKind::Trait, p)) => s.names.add_std_trait(p, true, &mut extra),
                    Some(_) => extra.open = true,
                },
            }
        }
        let owner = match body.owner {
            Owner::Impl(k) => Some((base.impls + k) as usize),
            _ => None,
        };
        let mut params: Vec<u32> = owner.map_or(Vec::new(), |k| e.impl_params[k].clone());
        if let Some(f) = body.of {
            params = s.params_of(base.fns + f);
        }
        Run {
            s,
            e,
            inst,
            index,
            b,
            names,
            scope: base.scopes + body.scope,
            params,
            self_ty: owner.map(|k| e.self_types[k].clone()),
            home: owner.map(|k| k as u32),
            assoc: owner.map_or(&[], |k| &e.assoc[k]),
            extra,
            open: 0,
            locals: Vec::new(),
            sites: Vec::new(),
            collect: None,
        }
    }

    fn body(&mut self, b: &Body) {
        if let Some(f) = b.of {
            let f = self.e.w.insts[self.inst as usize].fns + f;
            let own = self.self_ty.clone().unwrap_or(Ty::Unknown("`Self`"));
            let this = match self.e.fn_decl(f).form {
                Form::None => None,
                Form::Value => Some(own),
                Form::Ref => Some(reference(false, own)),
                Form::RefMut => Some(reference(true, own)),
                Form::Typed => Some(Ty::Unknown("typed `self`")),
            };
            if let Some(this) = this {
                self.locals.push((self.e.w.words.this, this));
            }
            let sig = self.s.signature(f);
            for (p, t) in b.params.iter().zip(&sig.0) {
                self.bind(*p, t);
            }
        }
        self.ty(b.expr);
    }

    fn lower(&self, t: TyId) -> Ty {
        let at = Place {
            scope: self.scope,
            types: &self.b.types,
            names: self.names,
            params: &self.params,
            self_ty: self.self_ty.as_ref(),
            assoc: self.assoc,
        };
        self.e.lower(t, &at, &self.s.names, 0)
    }

    fn path_names(&self, p: &[Seg]) -> Vec<u32> {
        p.iter().map(|s| self.names[s.name as usize]).collect()
    }

    fn text(&self, n: u32) -> &'r str {
        &self.b.names[n as usize]
    }

    // Patterns.

    /// Gives each name of the pattern its type.
    fn bind(&mut self, p: PatId, t: &Ty) {
        let b = self.b;
        match &b.pats[p as usize] {
            Pat::Other | Pat::Rest => {}
            Pat::Bind(name) => {
                let n = self.names[*name as usize];
                let upper = self.text(*name).starts_with(|c: char| c.is_uppercase());
                if upper {
                    // A constant or a variant binds nothing.
                    match self.s.names.single(self.scope, n, false) {
                        None if self.text(*name) == "None" => return,
                        Some(Def::Const(_) | Def::Variant(..) | Def::Adt(_)) => return,
                        None => {}
                        _ => return self.locals.push((n, Ty::Unknown("pattern"))),
                    }
                }
                self.locals.push((n, t.clone()));
            }
            Pat::BindRef(m, name) => {
                let n = self.names[*name as usize];
                self.locals.push((n, reference(*m, t.clone())));
            }
            Pat::At(name, inner) => {
                self.bind(*name, t);
                self.bind(*inner, t);
            }
            Pat::Ref(inner) => {
                let t = match t {
                    Ty::Ref(_, x) => (**x).clone(),
                    Ty::Unknown(_) => t.clone(),
                    _ => Ty::Unknown("pattern"),
                };
                self.bind(*inner, &t);
            }
            Pat::Or(all) => {
                // Each side binds the same names with the same types.
                let start = self.locals.len();
                for q in all {
                    self.bind(*q, t);
                }
                let mut best: Vec<(u32, Ty)> = Vec::new();
                for (n, t) in self.locals.drain(start..) {
                    match best.iter_mut().find(|x| x.0 == n) {
                        Some(old) if has_unknown(&old.1) && !has_unknown(&t) => old.1 = t,
                        Some(_) => {}
                        None => best.push((n, t)),
                    }
                }
                self.locals.append(&mut best);
            }
            Pat::Tuple(list) => {
                let (inner, mode) = peel(t);
                let types: &[Ty] = match inner {
                    Ty::Tuple(a) => a,
                    _ => &[],
                };
                self.bind_list(list, types, mode, inner);
            }
            Pat::TupleStruct(path, list) => {
                let (inner, mode) = peel(t);
                let types = self.pattern_fields(path, inner);
                let types: Vec<Ty> = types.map(|x| x.1).unwrap_or_default();
                self.bind_list(list, &types, mode, inner);
            }
            Pat::Struct(path, list) => {
                let (inner, mode) = peel(t);
                let known = self.pattern_fields(path, inner);
                for (name, q) in list {
                    let n = self.names[*name as usize];
                    let t = known.as_ref().and_then(|(names, types)| {
                        let mut at = names.iter().enumerate().filter(|(_, x)| **x == n);
                        match (at.next(), at.next()) {
                            (Some((i, _)), None) => types.get(i),
                            _ => None,
                        }
                    });
                    let t = wrap(t.cloned().unwrap_or(Ty::Unknown("pattern")), mode);
                    self.bind(*q, &t);
                }
            }
            Pat::Slice(list) => {
                let (inner, mode) = peel(t);
                let item = match inner {
                    Ty::Slice(x) | Ty::Array(x) => wrap((**x).clone(), mode),
                    _ => Ty::Unknown("pattern"),
                };
                for q in list {
                    // `rest @ ..` binds a slice, not an item.
                    let rest = matches!(&b.pats[*q as usize], Pat::At(_, i)
                        if b.pats[*i as usize] == Pat::Rest);
                    let slice = Ty::Unknown("pattern");
                    self.bind(*q, if rest { &slice } else { &item });
                }
            }
        }
    }

    fn bind_list(&mut self, list: &[PatId], types: &[Ty], mode: Option<bool>, whole: &Ty) {
        let rest = list
            .iter()
            .position(|q| self.b.pats[*q as usize] == Pat::Rest);
        let why = match whole {
            Ty::Unknown(w) => w,
            _ => "pattern",
        };
        for (i, q) in list.iter().enumerate() {
            let at = match rest {
                Some(r) if i > r => (types.len() + i).checked_sub(list.len()),
                Some(_) => Some(i),
                None if types.len() == list.len() => Some(i),
                None => None,
            };
            let t = at.and_then(|i| types.get(i)).cloned();
            let t = wrap(t.unwrap_or(Ty::Unknown(why)), mode);
            self.bind(*q, &t);
        }
    }

    /// The field names and types of the struct or variant that a pattern
    /// names, for a value of type `t`.
    fn pattern_fields(&self, path: &[Seg], t: &Ty) -> Option<(Vec<u32>, Vec<Ty>)> {
        match self.constructor(path)? {
            Ctor::Repo(a, v) => {
                let args = match t {
                    Ty::Adt(b, args) if *b == a => args.clone(),
                    _ => Vec::new(),
                };
                Some((self.s.field_names(a, v), self.fields_of(a, v, &args)))
            }
            Ctor::Std(name) => {
                let t = match (name, t) {
                    ("Some", Ty::Std(OPTION, a)) | ("Ok", Ty::Std(RESULT, a)) => arg(a, 0),
                    ("Err", Ty::Std(RESULT, a)) => arg(a, 1),
                    (_, Ty::Unknown(w)) => Ty::Unknown(w),
                    _ => return None,
                };
                Some((Vec::new(), vec![t]))
            }
        }
    }

    /// The field types of one variant for the arguments `args` of its type.
    fn fields_of(&self, a: u32, v: u32, args: &[Ty]) -> Vec<Ty> {
        let params = self.s.adt_params(a);
        let map: Map = params
            .iter()
            .enumerate()
            .map(|(i, p)| (*p, arg(args, i)))
            .collect();
        let types = self.s.field_types(a, v);
        types.iter().map(|t| substitute(t, &map)).collect()
    }

    /// The struct or the variant that a path names.
    fn constructor(&self, path: &[Seg]) -> Option<Ctor> {
        let names = self.path_names(path);
        let first = *names.first()?;
        if first == self.e.w.words.self_ty {
            let Some(Ty::Adt(a, _)) = &self.self_ty else {
                return None;
            };
            return match names[1..] {
                [] if !self.s.names.adt(*a).is_enum => Some(Ctor::Repo(*a, 0)),
                [v] => match self.s.names.variant(*a, v)? {
                    Def::Variant(a, v) => Some(Ctor::Repo(a, v)),
                    _ => None,
                },
                _ => None,
            };
        }
        let look = |types| self.s.names.path(self.scope, &names, types);
        match look(false) {
            Some(Def::Variant(a, v)) => return Some(Ctor::Repo(a, v)),
            Some(Def::Adt(a)) => return Some(Ctor::Repo(a, 0)),
            Some(Def::Opaque) => return None,
            None if names.len() == 1 => match self.text(path[0].name) {
                "Some" => return Some(Ctor::Std("Some")),
                "Ok" => return Some(Ctor::Std("Ok")),
                "Err" => return Some(Ctor::Std("Err")),
                _ => {}
            },
            _ => {}
        }
        match look(true) {
            Some(Def::Adt(a)) if !self.s.names.adt(a).is_enum => Some(Ctor::Repo(a, 0)),
            Some(Def::Alias(_)) => None,
            _ => {
                // `Alias::Variant`, or a variant through an alias.
                let (last, head) = names.split_last()?;
                match (!head.is_empty())
                    .then(|| self.s.names.path(self.scope, head, true))
                    .flatten()?
                {
                    Def::Alias(i) => {
                        let def = Def::Alias(i);
                        let t = self.e.named_type(def, Vec::new(), &self.s.names, 0);
                        match t {
                            Ty::Adt(a, _) => match self.s.names.variant(a, *last)? {
                                Def::Variant(a, v) => Some(Ctor::Repo(a, v)),
                                _ => None,
                            },
                            _ => None,
                        }
                    }
                    _ => None,
                }
            }
        }
    }

    // Expressions.

    fn all(&mut self, list: &[ExprId]) -> Vec<Ty> {
        list.iter().map(|e| self.ty(*e)).collect()
    }

    /// The type of an expression. Each expression gets one visit.
    fn ty(&mut self, id: ExprId) -> Ty {
        let b = self.b;
        match &b.exprs[id as usize] {
            Expr::Other(list) => {
                let mark = self.locals.len();
                self.all(list);
                self.locals.truncate(mark);
                Ty::Unknown("expression form")
            }
            Expr::Lit(name) => match self.text(*name) {
                "&str" => reference(false, Ty::Prim("str")),
                "&bytes" => reference(false, Ty::Array(Box::new(Ty::Prim("u8")))),
                INT => Ty::Prim(INT),
                FLOAT => Ty::Prim(FLOAT),
                t => match PRIMS.iter().find(|p| **p == t) {
                    Some(p) => Ty::Prim(p),
                    None => Ty::Unknown("literal"),
                },
            },
            Expr::Path(p) => self.path_value(p),
            Expr::Call(f, args, line) => self.call(id, *f, args, *line),
            Expr::Method(recv, name, generics, args, line) => {
                self.method(id, *recv, *name, generics, args, *line)
            }
            Expr::Field(v, name) => {
                let t = self.ty(*v);
                self.field(&t, *name)
            }
            Expr::Struct(path, fields, base) => self.struct_value(path, fields, *base),
            Expr::Ref(m, v) => {
                let t = self.ty(*v);
                reference(*m, t)
            }
            Expr::Deref(v) => match self.ty(*v) {
                Ty::Ref(_, t) => *t,
                Ty::Std(p, a) if is_pointer(p) => arg(&a, 0),
                Ty::Unknown(w) => Ty::Unknown(w),
                _ => Ty::Unknown("deref"),
            },
            Expr::Neg(v) => match self.ty(*v) {
                t @ (Ty::Prim(_) | Ty::Unknown(_)) => t,
                _ => Ty::Unknown("operator"),
            },
            Expr::Try(v) => match self.ty(*v) {
                Ty::Std(OPTION | RESULT, a) => arg(&a, 0),
                Ty::Unknown(w) => Ty::Unknown(w),
                _ => Ty::Unknown("`?`"),
            },
            Expr::Await(v) => match self.ty(*v) {
                Ty::Future(t) => *t,
                Ty::Unknown(w) => Ty::Unknown(w),
                _ => Ty::Unknown("`await`"),
            },
            Expr::Index(v, i) => {
                let t = self.ty(*v);
                let i = self.ty(*i);
                index(&t, &i)
            }
            Expr::Range(list) => {
                self.all(list);
                Ty::Std("std::ops::Range", Vec::new())
            }
            Expr::Test(l, r) => {
                self.ty(*l);
                self.ty(*r);
                Ty::Prim("bool")
            }
            Expr::Arith(l, r) => {
                let (l, r) = (self.ty(*l), self.ty(*r));
                match (peel(&l).0, peel(&r).0) {
                    (Ty::Prim(INT | FLOAT), Ty::Prim(p)) => Ty::Prim(p),
                    (Ty::Prim(p), _) => Ty::Prim(p),
                    _ => Ty::Unknown("operator"),
                }
            }
            Expr::Block(scope, macros, stmts) => {
                let old = self.scope;
                if let Some(s) = scope {
                    self.scope = self.e.w.insts[self.inst as usize].scopes + s;
                }
                let opens = macros.iter().any(|m| {
                    let path = self.s.names.use_path(m, self.names);
                    let calls = m.calls.iter().map(|c| self.names[*c as usize]);
                    let words = self.e.w.argument_words(self.scope, m.words, calls);
                    self.s.names.can_import(self.scope, &path, words)
                });
                self.open += u32::from(opens);
                let mark = self.locals.len();
                let t = self.block(stmts);
                self.locals.truncate(mark);
                self.open -= u32::from(opens);
                self.scope = old;
                t
            }
            Expr::If(c, then, other) => {
                let mark = self.locals.len();
                self.ty(*c);
                let a = self.ty(*then);
                self.locals.truncate(mark);
                match other {
                    Some(o) => {
                        let b = self.ty(*o);
                        join(vec![a, b])
                    }
                    None => Ty::Tuple(Vec::new()),
                }
            }
            Expr::Let(p, v) => {
                let t = self.ty(*v);
                self.bind(*p, &t);
                Ty::Prim("bool")
            }
            Expr::Match(v, arms) => {
                let t = self.ty(*v);
                let mut all = Vec::new();
                for Arm { pat, guard, body } in arms {
                    let mark = self.locals.len();
                    self.bind(*pat, &t);
                    if let Some(g) = guard {
                        self.ty(*g);
                    }
                    all.push(self.ty(*body));
                    self.locals.truncate(mark);
                }
                join(all)
            }
            Expr::While(c, body) => {
                let mark = self.locals.len();
                self.ty(*c);
                self.ty(*body);
                self.locals.truncate(mark);
                Ty::Tuple(Vec::new())
            }
            Expr::Loop(body) => {
                self.ty(*body);
                Ty::Never
            }
            Expr::For(p, v, body) => {
                let t = self.ty(*v);
                let mark = self.locals.len();
                self.bind(*p, &item(&t));
                self.ty(*body);
                self.locals.truncate(mark);
                Ty::Tuple(Vec::new())
            }
            Expr::Closure(params, body) => self.closure(params, *body, &[]),
            Expr::Tuple(list) => Ty::Tuple(self.all(list)),
            Expr::Array(list) => Ty::Array(Box::new(self.element(list))),
            Expr::Vec(list) => Ty::Std(VEC, vec![self.element(list)]),
            Expr::Cast(v, t) => {
                self.ty(*v);
                self.lower(*t)
            }
            Expr::Assign(l, r) => {
                self.ty(*r);
                self.ty(*l);
                Ty::Tuple(Vec::new())
            }
            Expr::Jump(list) => {
                self.all(list);
                Ty::Never
            }
            Expr::Macro(used, args) => {
                let path = self.s.names.use_path(used, self.names);
                if self.s.names.keeps_arguments(self.scope, &path) {
                    let mark = self.locals.len();
                    self.all(args);
                    self.locals.truncate(mark);
                    let name = used.path.last().map_or("", |n| self.text(*n));
                    return self.macro_result(&path, name);
                }
                Ty::Unknown("macro")
            }
        }
    }

    /// The type of the first item with a known type.
    fn element(&mut self, list: &[ExprId]) -> Ty {
        let types = self.all(list);
        // Each item has the type of the first one, or a `&` form of it.
        match types.into_iter().next() {
            Some(Ty::Ref(..)) => Ty::Unknown("array item"),
            Some(t) => t,
            None => Ty::Unknown("empty array"),
        }
    }

    fn macro_result(&self, path: &[u32], name: &str) -> Ty {
        if self.s.names.is_repo_macro(self.scope, path) {
            return Ty::Unknown("macro");
        }
        match name {
            "format" => Ty::Std("std::string::String", Vec::new()),
            "matches" | "cfg" => Ty::Prim("bool"),
            "panic" | "unreachable" | "todo" | "unimplemented" => Ty::Never,
            "println" | "print" | "eprintln" | "eprint" | "assert" | "assert_eq" | "assert_ne"
            | "debug_assert" | "debug_assert_eq" | "debug_assert_ne" => Ty::Tuple(Vec::new()),
            _ => Ty::Unknown("macro"),
        }
    }

    fn block(&mut self, stmts: &[Stmt]) -> Ty {
        let mut last = Ty::Tuple(Vec::new());
        let mut never = false;
        for s in stmts {
            match s {
                Stmt::Let(p, written, value, other) => {
                    let found = value.map(|v| self.ty(v));
                    if let Some(o) = other {
                        self.ty(*o);
                    }
                    let t = match (written.map(|t| self.lower(t)), found) {
                        (Some(t), Some(f)) => match self.collect.take() {
                            Some((id, x)) if Some(id) == *value => collected(&t, &x),
                            _ => merge(&t, &f),
                        },
                        (Some(t), None) | (None, Some(t)) => t,
                        (None, None) => Ty::Unknown("`let` without a value"),
                    };
                    self.bind(*p, &t);
                    last = Ty::Tuple(Vec::new());
                }
                Stmt::Expr(e, ends) => {
                    let t = self.ty(*e);
                    never |= t == Ty::Never;
                    last = if *ends { Ty::Tuple(Vec::new()) } else { t };
                }
            }
        }
        // `return x;` ends the block, so the block has no value.
        if never && last == Ty::Tuple(Vec::new()) {
            Ty::Never
        } else {
            last
        }
    }

    fn local(&self, n: u32) -> Option<&Ty> {
        self.locals.iter().rfind(|x| x.0 == n).map(|x| &x.1)
    }

    fn path_value(&mut self, p: &[Seg]) -> Ty {
        let names = self.path_names(p);
        if let [n] = names[..] {
            if let Some(t) = self.local(n) {
                return t.clone();
            }
        }
        if let Some(Ctor::Repo(a, _)) = self.constructor(p) {
            // A tuple struct without its arguments is a function.
            let empty = {
                let d = self.s.names.adt(a);
                let v = d.variants.iter().find(|v| {
                    let names = &self.e.w.file_of(self.e.w.adts[a as usize]).names;
                    Some(&names[v.name as usize]) == names_last(&names_of(p, self.names))
                });
                v.or(d.variants.first())
                    .is_some_and(|v| v.fields.is_empty())
            };
            if empty {
                return self.new_value(a, &Map::new());
            }
            return Ty::Unknown("constructor as a value");
        }
        match self.s.names.path(self.scope, &names, false) {
            Some(Def::Const(c)) => {
                let w = self.e.w;
                let inst = w.consts[c as usize];
                let (file, base) = (w.file_of(inst), &w.insts[inst as usize]);
                let (scope, ty) = file.decls.consts[(c - base.consts) as usize];
                let at = Place {
                    scope: base.scopes + scope,
                    types: &file.decls.types,
                    names: &file.names,
                    params: &[],
                    self_ty: None,
                    assoc: &[],
                };
                self.e.lower(ty, &at, &self.s.names, 0)
            }
            None if names.len() == 1 && self.text(p[0].name) == "None" => {
                Ty::Std(OPTION, Vec::new())
            }
            Some(Def::Opaque) => Ty::Unknown("external value"),
            _ => Ty::Unknown("value"),
        }
    }

    /// A new value of type `a`, with the arguments that `map` holds.
    fn new_value(&self, a: u32, map: &Map) -> Ty {
        let args = self.s.adt_params(a);
        let args = args.iter().map(|p| {
            let t = map.get(p).cloned();
            t.unwrap_or(Ty::Unknown("generic argument"))
        });
        Ty::Adt(a, args.collect())
    }

    fn struct_value(&mut self, path: &[Seg], fields: &[(u32, ExprId)], base: Option<ExprId>) -> Ty {
        let types: Vec<(u32, Ty)> = fields
            .iter()
            .map(|(n, e)| (self.names[*n as usize], self.ty(*e)))
            .collect();
        if let Some(b) = base {
            self.ty(b);
        }
        match self.constructor(path) {
            Some(Ctor::Repo(a, v)) => {
                let (names, written) = (self.s.field_names(a, v), self.s.field_types(a, v));
                let mut map = Map::new();
                for (n, t) in &types {
                    if let Some(i) = names.iter().position(|x| x == n) {
                        fit(&written[i], t, &mut map);
                    }
                }
                self.new_value(a, &map)
            }
            _ => {
                // An alias, or a name of another crate.
                let at = Place {
                    scope: self.scope,
                    types: &self.b.types,
                    names: self.names,
                    params: &self.params,
                    self_ty: self.self_ty.as_ref(),
                    assoc: self.assoc,
                };
                if path.is_empty() {
                    return Ty::Unknown("external type");
                }
                self.e.lower_path(path, &at, &self.s.names, 0)
            }
        }
    }

    fn field(&self, t: &Ty, name: u32) -> Ty {
        let mut t = t.clone();
        for _ in 0..10 {
            t = match t {
                Ty::Ref(_, x) => *x,
                Ty::Std(p, a) if is_pointer(p) => arg(&a, 0),
                Ty::Tuple(a) => {
                    let i = self.text(name).parse::<usize>().ok();
                    return i.map_or(Ty::Unknown("field"), |i| arg(&a, i));
                }
                Ty::Adt(a, args) => {
                    let d = self.s.names.adt(a);
                    let w = self.e.w;
                    let home = w.insts[w.adts[a as usize] as usize].scopes + d.scope;
                    // The compiler skips a field that the code cannot see.
                    if d.is_enum
                        || (self.e.derefs.contains(&a) && !w.within(w.module(home), self.scope))
                    {
                        return Ty::Unknown("field");
                    }
                    let n = self.names[name as usize];
                    let names = self.s.field_names(a, 0);
                    let mut at = names.iter().enumerate().filter(|(_, x)| **x == n);
                    return match (at.next(), at.next()) {
                        (Some((i, _)), None) => self.fields_of(a, 0, &args)[i].clone(),
                        _ => Ty::Unknown("field"),
                    };
                }
                Ty::Unknown(w) => return Ty::Unknown(w),
                _ => return Ty::Unknown("field"),
            };
        }
        Ty::Unknown("field")
    }

    /// Without a manifest the crate of the file is not known. Then only a bare
    /// call and a method of `self` get a link.
    fn known(&self, simple: bool, f: u32) -> Result<u32, &'static str> {
        if simple || self.e.w.has_crate(self.scope) {
            Ok(f)
        } else {
            Err("no manifest")
        }
    }

    /// The types of the arguments of a call. A function that is a whole
    /// argument, as in `.map(f)`, gets a link too.
    ///
    /// `by` is the std method that gets the arguments. It tells the parameter
    /// types of a closure.
    fn arguments(&mut self, list: &[ExprId], by: Option<(&Ty, &str)>, line: u32) -> Vec<Ty> {
        let b = self.b;
        for id in list {
            if let Expr::Path(p) = &b.exprs[*id as usize] {
                if let Some(f) = self.function_value(p) {
                    let target = self.known(p.len() == 1, f);
                    self.site(*id, p[p.len() - 1].name, line, false, target);
                }
            }
        }
        let mut types: Vec<Ty> = Vec::with_capacity(list.len());
        for id in list {
            let t = match (&b.exprs[*id as usize], by) {
                (Expr::Closure(params, body), Some((base, name))) => {
                    let given = closure_params(base, name, &types);
                    self.closure(params, *body, &given)
                }
                _ => self.ty(*id),
            };
            types.push(t);
        }
        types
    }

    /// `given` holds the types of the parameters with no written type.
    fn closure(&mut self, params: &[(PatId, Option<TyId>)], body: ExprId, given: &[Ty]) -> Ty {
        let mark = self.locals.len();
        for (i, (p, t)) in params.iter().enumerate() {
            let known = given.get(i).cloned();
            let t = match (t.map(|t| self.lower(t)), known) {
                (Some(t), Some(k)) => merge(&t, &k),
                (Some(t), None) | (None, Some(t)) => t,
                (None, None) => Ty::Unknown("closure parameter"),
            };
            self.bind(*p, &t);
        }
        let t = match self.ty(body) {
            Ty::Never => Ty::Unknown("closure without a result"),
            t => t,
        };
        self.locals.truncate(mark);
        Ty::Closure(Box::new(t))
    }

    fn function_value(&self, p: &[Seg]) -> Option<u32> {
        let names = self.path_names(p);
        let head = *names.first()?;
        if names.len() == 1 && self.local(head).is_some() {
            return None;
        }
        if head != self.e.w.words.self_ty && !self.params.contains(&head) {
            if let Some(d) = self.s.names.path(self.scope, &names, false) {
                return match d {
                    Def::Fn(f) => Some(f),
                    _ => None,
                };
            }
        }
        let (last, head) = p.split_last().filter(|(_, h)| !h.is_empty())?;
        let ty = self.head_type(head);
        let name = self.names[last.name as usize];
        match self.associated(&ty, name) {
            Own::Fn(hit) if matches!(ty, Ty::Adt(..)) && self.is_sure(&hit, head, name) => {
                Some(hit.f)
            }
            _ => None,
        }
    }

    /// The type that `head` names in `head::f`.
    fn head_type(&self, head: &[Seg]) -> Ty {
        let at = Place {
            scope: self.scope,
            types: &self.b.types,
            names: self.names,
            params: &self.params,
            self_ty: self.self_ty.as_ref(),
            assoc: self.assoc,
        };
        self.e.lower_path(head, &at, &self.s.names, 0)
    }

    /// True when `head::name` can only be `hit`.
    fn is_sure(&self, hit: &Hit, head: &[Seg], name: u32) -> bool {
        // With no written arguments the compiler takes the `impl` first and
        // checks its bounds later.
        let bare = head.iter().all(|s| s.args.is_empty()) && {
            let names = self.path_names(head);
            matches!(
                self.s.names.path(self.scope, &names, true),
                Some(Def::Adt(_))
            )
        };
        !hit.weak
            || (hit.bounds && bare)
            || self.s.mode == Mode::Guess
            || (self.trait_mask(name).is_none() && !self.is_open())
    }

    fn site(
        &mut self,
        id: ExprId,
        name: u32,
        line: u32,
        method: bool,
        r: Result<u32, &'static str>,
    ) {
        self.sites.push(Site {
            body: self.index,
            expr: id,
            name,
            line,
            method,
            target: r,
        });
    }

    fn call(&mut self, id: ExprId, f: ExprId, args: &[ExprId], line: u32) -> Ty {
        let b = self.b;
        let Expr::Path(p) = &b.exprs[f as usize] else {
            self.ty(f);
            self.arguments(args, None, line);
            return Ty::Unknown("call of a value");
        };
        let types = self.arguments(args, None, line);
        let names = self.path_names(p);
        let name = p.last().map_or(0, |s| s.name);
        if let [n] = names[..] {
            if let Some(t) = self.local(n) {
                let out = match peel(t).0 {
                    Ty::Closure(t) => (**t).clone(),
                    _ => Ty::Unknown("call of a value"),
                };
                self.site(id, name, line, false, Err("call of a value"));
                return out;
            }
        }
        match self.constructor(p) {
            Some(Ctor::Repo(a, v)) => {
                let written = self.s.field_types(a, v);
                let mut map = Map::new();
                for (w, t) in written.iter().zip(&types) {
                    fit(w, t, &mut map);
                }
                return self.new_value(a, &map);
            }
            Some(Ctor::Std(k)) => {
                let t = arg(&types, 0);
                let hole = Ty::Unknown("generic argument");
                return match k {
                    "Some" => Ty::Std(OPTION, vec![t]),
                    "Ok" => Ty::Std(RESULT, vec![t, hole]),
                    _ => Ty::Std(RESULT, vec![hole, t]),
                };
            }
            None => {}
        }
        let head = names[0];
        let own = head == self.e.w.words.self_ty || self.params.contains(&head);
        let found = if own {
            None
        } else {
            self.s.names.path(self.scope, &names, false)
        };
        match found {
            Some(Def::Fn(f)) => {
                self.site(id, name, line, false, self.known(names.len() == 1, f));
                return self.result(f, Map::new(), &p[p.len() - 1].args, &types);
            }
            Some(_) => {
                let why = if self.s.names.is_external(self.scope, &names) {
                    "external function"
                } else if self.s.names.is_renamed(self.scope, &names) {
                    "renamed import"
                } else {
                    "external or unclear function"
                };
                self.site(id, name, line, false, Err(why));
                return Ty::Unknown("external function");
            }
            None => {}
        }
        let Some((last, head)) = p.split_last().filter(|(_, h)| !h.is_empty()) else {
            self.site(id, name, line, false, Err("function not found"));
            return Ty::Unknown("function not found");
        };
        // `Type::f(..)`.
        let ty = self.head_type(head);
        let fname = self.names[last.name as usize];
        match &ty {
            Ty::Adt(..) => match self.associated(&ty, fname) {
                Own::Fn(hit) if self.is_sure(&hit, head, fname) => {
                    self.site(id, name, line, false, self.known(false, hit.f));
                    let types = if hit.form == Form::None {
                        &types[..]
                    } else {
                        types.get(1..).unwrap_or(&[])
                    };
                    self.result(hit.f, hit.map, &last.args, types)
                }
                other => {
                    let why = match other {
                        Own::Stop(w) => w,
                        Own::Nothing => "associated function not found",
                        _ => "a trait has the name",
                    };
                    self.site(id, name, line, false, Err(why));
                    let text = self.text(last.name);
                    let nothing = matches!(other, Own::Nothing);
                    if nothing && self.makes_self(text, fname) {
                        ty
                    } else {
                        Ty::Unknown(why)
                    }
                }
            },
            Ty::Std(p, _) => {
                self.site(id, name, line, false, Err("std function"));
                match (self.text(last.name), *p) {
                    ("new", p) if is_pointer(p) && p != VEC => Ty::Std(p, vec![arg(&types, 0)]),
                    ("new" | "with_capacity", _)
                        if types.iter().all(|t| matches!(t, Ty::Prim(_))) =>
                    {
                        ty
                    }
                    _ => Ty::Unknown("std function"),
                }
            }
            Ty::Unknown(w) => {
                self.site(id, name, line, false, Err(w));
                Ty::Unknown(w)
            }
            _ => {
                self.site(id, name, line, false, Err("associated function"));
                Ty::Unknown("associated function")
            }
        }
    }

    /// The function `name` that `T::name(..)` reaches: one of the type, or
    /// else one of a trait `impl`. Two traits with the name do not compile.
    fn associated(&self, t: &Ty, name: u32) -> Own {
        match self.own(t, name) {
            Own::Nothing => match self.trait_method(t, name) {
                Ok(Some(h)) => Own::Fn(h),
                Ok(None) => Own::Nothing,
                Err(w) => Own::Stop(w),
            },
            own => own,
        }
    }

    /// True for a function of a std trait that gives the type itself.
    fn makes_self(&self, text: &str, name: u32) -> bool {
        matches!(text, "default" | "from") && !self.e.trait_names.contains(&name)
    }

    /// The result type of `f`, with the type parameters bound from what the
    /// call writes and from its arguments.
    fn result(&self, f: u32, mut map: Map, written: &[TyId], args: &[Ty]) -> Ty {
        let sig = self.s.signature(f);
        let d = self.e.fn_decl(f);
        let names = &self.e.w.file_of(self.e.w.fns[f as usize]).names;
        for (g, t) in d.generics.iter().zip(written) {
            let t = self.lower(*t);
            if !unknown(&t) {
                map.insert(names[*g as usize], t);
            }
        }
        for (p, t) in sig.0.iter().zip(args) {
            fit(p, t, &mut map);
        }
        for p in self.s.params_of(f) {
            map.entry(p).or_insert(Ty::Unknown("generic argument"));
        }
        substitute(&sig.1, &map)
    }

    // Methods.

    /// The receiver forms that traits in scope have for `name`, and the trait
    /// when only one has it. `None` when no trait has it.
    fn trait_mask(&self, name: u32) -> Option<(u8, Def)> {
        let scope = self.s.names.traits(self.scope);
        let (a, b) = (scope.methods.get(&name), self.extra.methods.get(&name));
        match (a.copied(), b.copied()) {
            (Some(a), Some(b)) => Some((a.0 | b.0, if a.1 == b.1 { a.1 } else { Def::Opaque })),
            (a, b) => a.or(b),
        }
    }

    /// True when the trait `t` is in scope for certain.
    fn has_trait(&self, t: Def) -> bool {
        self.extra.traits.contains(&t) || self.s.names.traits(self.scope).traits.contains(&t)
    }

    fn method(
        &mut self,
        id: ExprId,
        recv: ExprId,
        name: u32,
        generics: &[TyId],
        args: &[ExprId],
        line: u32,
    ) -> Ty {
        let t = self.ty(recv);
        let n = self.names[name as usize];
        if Some(n) == self.e.fixed.clone && args.is_empty() {
            if let Some(t) = self.cloned(&t, n) {
                self.site(id, name, line, true, Err("std method"));
                return t;
            }
        }
        let text = self.text(name);
        if text == "into_iter"
            && !(self.is_open() && self.s.mode == Mode::Exact)
            && !matches!(self.trait_mask(n), Some((_, Def::Trait(_) | Def::Opaque)))
        {
            if let (Ty::Ref(..), t @ (Ty::Ref(..) | Ty::Tuple(_))) = (&t, item(&t)) {
                self.site(id, name, line, true, Err("std method"));
                return Ty::Std(ITER, vec![t]);
            }
        }
        let found = self.probe(&t, n);
        let base = match &found {
            Ok(Target::Std(_, base)) => Some((base, text)),
            _ => None,
        };
        let types = self.arguments(args, base, line);
        match found {
            Ok(Target::Fn(f, map)) => {
                let own = matches!(&self.b.exprs[recv as usize], Expr::Path(p)
                    if matches!(&self.path_names(p)[..], [n] if *n == self.e.w.words.this));
                self.site(id, name, line, true, self.known(own, f));
                self.result(f, map, generics, &types)
            }
            Ok(Target::Std(r, base)) => {
                self.site(id, name, line, true, Err("std method"));
                if text == "collect" {
                    return match (generics.first(), item(&base)) {
                        (Some(g), x) => collected(&self.lower(*g), &x),
                        (None, x) => {
                            self.collect = Some((id, x));
                            r
                        }
                    };
                }
                std_result(&base, text, &types).unwrap_or(r)
            }
            Err(why) => {
                let guess = match self.s.mode {
                    Mode::Guess => self.trait_guess(n),
                    Mode::Exact => None,
                };
                self.site(id, name, line, true, guess.ok_or(why));
                Ty::Unknown(why)
            }
        }
    }

    /// The method `name` of the only trait in scope that has one. The type of
    /// the receiver can still have a method of its own, so this is a guess.
    fn trait_guess(&self, name: u32) -> Option<u32> {
        let Some((_, by @ Def::Trait(t))) = self.trait_mask(name) else {
            return None;
        };
        if !self.e.w.has_crate(self.scope) || self.e.w.is_far_trait(by) {
            return None;
        }
        let list = &self.e.w.trait_fns[t as usize];
        list.iter().copied().find(|f| {
            let file = self.e.w.file_of(self.e.w.fns[*f as usize]);
            file.names[self.e.fn_decl(*f).name as usize] == name
        })
    }

    /// The type of `x.clone()`, when `Clone` of the standard library gives it.
    fn cloned(&self, t: &Ty, name: u32) -> Option<Ty> {
        if self.e.trait_names.contains(&name) {
            return None;
        }
        // A trait of another crate can take the value before `Clone` does.
        let only_std = matches!(self.trait_mask(name), None | Some((_, Def::Std(..))));
        let known = |t: &Ty| match t {
            Ty::Adt(a, args) => {
                !self.e.methods.contains_key(&(*a, name))
                    && !self.e.trait_methods.contains_key(&(*a, name))
                    && self.e.clones.contains(a)
                    && args.is_empty()
            }
            Ty::Std(p, _) => matches!(
                *p,
                "std::rc::Rc" | "std::sync::Arc" | "std::string::String" | "std::path::PathBuf"
            ),
            _ => false,
        };
        match t {
            Ty::Ref(_, x) if known(x) => Some((**x).clone()),
            Ty::Ref(..) => None,
            _ if known(t) && !self.is_open() && only_std => Some(t.clone()),
            _ => None,
        }
    }

    fn is_open(&self) -> bool {
        self.open > 0 || self.extra.open || self.s.names.traits(self.scope).open
    }

    /// Finds the method `name` of a receiver of type `t`. The compiler tries
    /// each type on the deref path: first the value, then `&`, then `&mut`. In
    /// each try, a method of the type itself comes before a trait method.
    fn probe(&self, t: &Ty, name: u32) -> Result<Target, &'static str> {
        const VALUE: u8 = 1;
        const REF: u8 = 2;
        const MUT: u8 = 4;
        const TYPED: u8 = 8;
        const ALL: u8 = VALUE | REF | MUT | TYPED;
        let loose = self.s.mode == Mode::Guess;
        let traits = self.trait_mask(name);
        let open = self.is_open();
        // A try before the match must hold no trait method. The trait `own`
        // is the one of the match itself. Only a trait of the repo can be
        // left out: `Box<T>` has the std traits of `T` too.
        let clear = |forms: u8, own: Option<Def>| -> Result<(), &'static str> {
            if loose {
                return Ok(());
            }
            match traits {
                Some((_, t @ Def::Trait(_)))
                    if own == Some(t)
                        && !self.e.wide_traits.contains(&t)
                        && !self.e.w.is_far_trait(t) => {}
                Some((m, _)) if m & forms != 0 => return Err("a trait has the name"),
                _ => {}
            }
            if open {
                return Err("an unknown trait can be in scope");
            }
            Ok(())
        };
        let done = |own: Own, t: &Ty| -> Result<Target, &'static str> {
            match own {
                Own::Fn(hit) => {
                    if hit.weak && !loose && (traits.is_some() || open) {
                        return Err("the `impl` can fail to apply");
                    }
                    Ok(Target::Fn(hit.f, hit.map))
                }
                Own::Std(_, r) => Ok(Target::Std(r, t.clone())),
                Own::Nothing => Err("method not found"),
                Own::Stop(w) => Err(w),
            }
        };
        let mut t = t.clone();
        // True after a step that holds only when no trait has the name.
        let mut passed = false;
        for _ in 0..10 {
            if let Ty::Ref(m, x) = t {
                let form = if m { Form::RefMut } else { Form::Ref };
                let own = self.own(&x, name);
                let found = match &own {
                    Own::Fn(h) => Some(h.form),
                    Own::Std(f, _) => Some(*f),
                    _ => None,
                };
                if found == Some(form) {
                    if passed {
                        clear(ALL, None)?;
                    }
                    self.not_iterator(&x, Form::Value)?;
                    return done(own, &x);
                }
                if matches!(own, Own::Nothing) && !passed {
                    if let Some(hit) = self.trait_method(&x, name)?.filter(|h| h.form == form) {
                        return Ok(Target::Fn(hit.f, hit.map));
                    }
                }
                passed |= traits.is_some() || open;
                t = *x;
                continue;
            }
            if let Ty::Unknown(w) = t {
                return Err(w);
            }
            let own = self.own(&t, name);
            // The trait of a found trait method, and the form.
            let mut by = None;
            let (form, target) = match own {
                Own::Fn(h) => (h.form, done(Own::Fn(h), &t)),
                Own::Std(f, r) => (f, Ok(Target::Std(r, t.clone()))),
                Own::Stop(w) => return Err(w),
                Own::Nothing => match self.trait_method(&t, name)? {
                    Some(h) => {
                        by = self.e.impl_traits[self.impl_of(h.f)];
                        (h.form, Ok(Target::Fn(h.f, h.map)))
                    }
                    None => {
                        let Some(next) = next_type(&t) else {
                            return Err(match t {
                                Ty::Adt(a, _) if self.e.derefs.contains(&a) => {
                                    "deref to another type"
                                }
                                _ => "method not found",
                            });
                        };
                        passed |= traits.is_some() || open;
                        t = next;
                        continue;
                    }
                },
            };
            if passed {
                clear(ALL, by)?;
            }
            if by.is_none() {
                self.not_iterator(&t, form)?;
            }
            match form {
                Form::Value => {}
                Form::Ref => clear(VALUE | TYPED, by)?,
                Form::RefMut => clear(VALUE | REF | TYPED, by)?,
                Form::Typed | Form::None => return Err("receiver form"),
            }
            return target;
        }
        Err("long deref path")
    }

    /// The place of the `impl` that holds the function `f`.
    fn impl_of(&self, f: u32) -> usize {
        let base = self.e.w.insts[self.e.w.fns[f as usize] as usize].impls;
        match self.e.fn_decl(f).owner {
            Owner::Impl(k) => (base + k) as usize,
            _ => 0,
        }
    }

    /// The method `name` that a trait `impl` in the repo gives to `t`. The
    /// trait must be in scope.
    fn trait_method(&self, t: &Ty, name: u32) -> Result<Option<Hit>, &'static str> {
        let Ty::Adt(a, args) = t else {
            return Ok(None);
        };
        let Some(all) = self.e.trait_methods.get(&(*a, name)) else {
            return Ok(None);
        };
        let of = |k: u32| self.e.impl_traits[k as usize].unwrap_or(Def::Opaque);
        let seen: Vec<(u32, u32)> = all
            .iter()
            .copied()
            .filter(|(_, k)| of(*k) == Def::Opaque || self.has_trait(of(*k)))
            .collect();
        if seen.is_empty() {
            return Ok(None);
        }
        match self.pick(*a, args, &seen) {
            Own::Fn(h) if of(self.impl_of(h.f) as u32) == Def::Opaque => {
                Err("a method of an external trait")
            }
            Own::Fn(h) if h.weak && self.s.mode == Mode::Exact => {
                Err("the `impl` can fail to apply")
            }
            Own::Fn(h) => Ok(Some(h)),
            Own::Stop(w) => Err(w),
            _ => Ok(None),
        }
    }

    /// A newer standard library can add a method to `Iterator` that takes the
    /// value. It would come before a method that takes a reference.
    fn not_iterator(&self, t: &Ty, form: Form) -> Result<(), &'static str> {
        match t {
            Ty::Adt(a, _) if form != Form::Value && self.e.iterators.contains(a) => {
                Err("an iterator with a method of its own")
            }
            _ => Ok(()),
        }
    }

    /// The method `name` that the type `t` has of its own.
    fn own(&self, t: &Ty, name: u32) -> Own {
        match t {
            Ty::Adt(a, args) => self.own_repo(*a, args, name),
            Ty::Std(p, args) => {
                let text = self.name_text(name);
                if let Some((form, t)) = std_method(p, text, args) {
                    return Own::Std(form, t);
                }
                if !is_pointer(p) || table().own_methods(p).iter().any(|m| m.0 == text) {
                    return Own::Stop("std method");
                }
                Own::Nothing
            }
            Ty::Slice(x) => {
                match std_method("slice", self.name_text(name), std::slice::from_ref(&**x)) {
                    Some((form, t)) => Own::Std(form, t),
                    None => Own::Stop("std method"),
                }
            }
            Ty::Array(_) if self.name_text(name) == "iter" => Own::Nothing,
            Ty::Param(_) => Own::Stop("type parameter"),
            Ty::Unknown(w) => Own::Stop(w),
            _ => Own::Stop("method of a built-in type"),
        }
    }

    fn is_bounded(&self, k: u32) -> bool {
        let file = self.e.w.file_of(self.e.w.impls[k as usize]);
        !file.decls.names[self.e.impl_decl(k).bounds as usize].is_empty()
    }

    /// True when the bounds of the `impl` `k` hold because the `impl` around
    /// the body, in the same scope, has the same ones.
    fn same_bounds(&self, k: u32, map: &Map) -> bool {
        let Some(home) = self.home else { return false };
        let (x, y) = (self.e.impl_decl(home), self.e.impl_decl(k));
        self.e.w.impls[home as usize] == self.e.w.impls[k as usize]
            && x.scope == y.scope
            && x.bounds == y.bounds
            && self.e.impl_params[k as usize]
                .iter()
                .all(|p| map.get(p) == Some(&Ty::Param(*p)))
    }

    fn name_text(&self, name: u32) -> &str {
        self.e.w.name(name)
    }

    fn own_repo(&self, a: u32, args: &[Ty], name: u32) -> Own {
        let (e, w) = (self.e, self.e.w);
        let krate = {
            let inst = w.adts[a as usize];
            w.scopes[w.insts[inst as usize].scopes as usize].krate
        };
        if e.unplaced.contains(&(krate, name)) {
            return Own::Stop("an `impl` with an unclear type");
        }
        match e.methods.get(&(a, name)) {
            Some(all) => self.pick(a, args, all),
            None => Own::Nothing,
        }
    }

    /// The one function of `all` whose `impl` fits the type.
    fn pick(&self, a: u32, args: &[Ty], all: &[(u32, u32)]) -> Own {
        let (e, w) = (self.e, self.e.w);
        let mut hits: Vec<(u32, u32, Map, Fit)> = Vec::new();
        for (f, k) in all {
            let mut map = Map::new();
            let Ty::Adt(_, written) = &e.self_types[*k as usize] else {
                continue;
            };
            let mut out = Fit::Yes;
            for (i, p) in written.iter().enumerate() {
                match fit(p, &arg(args, i), &mut map) {
                    Fit::No => out = Fit::No,
                    Fit::Maybe if out == Fit::Yes => out = Fit::Maybe,
                    _ => {}
                }
            }
            // Each argument is a parameter of its own: the block always fits.
            let free = written
                .iter()
                .enumerate()
                .all(|(i, p)| matches!(p, Ty::Param(_)) && !written[..i].contains(p));
            if free {
                out = Fit::Yes;
            }
            if out != Fit::No {
                hits.push((*f, *k, map, out));
            }
        }
        let one = hits.pop();
        let (Some((f, k, map, how)), true) = (one, hits.is_empty()) else {
            return Own::Stop("more than one method");
        };
        if how == Fit::Maybe {
            return Own::Stop("the `impl` is for other arguments");
        }
        let (d, imp) = (e.fn_decl(f), e.impl_decl(k));
        let home = w.insts[w.fns[f as usize] as usize].scopes + d.scope;
        if d.form == Form::Typed {
            return Own::Stop("typed `self`");
        }
        // The compiler skips a method that the code cannot see. A method of
        // a trait `impl` has no `pub` of its own.
        if imp.of.is_none() && w.visible(d.vis, home, self.scope) != Some(true) {
            return Own::Stop("the method is private");
        }
        let far_cfg = w.scopes[home as usize]
            .cfg
            .is_some_and(|c| !w.within(c, self.scope));
        let bounds = !self.same_bounds(k, &map) && self.is_bounded(k);
        let other = imp.cfg || d.cfg || far_cfg || self.s.names.adt(a).unsized_param;
        Own::Fn(Hit {
            f,
            map,
            form: d.form,
            weak: bounds || other,
            bounds: bounds && !other && imp.of.is_none(),
        })
    }
}

/// One struct, or one variant.
enum Ctor {
    /// A type of the repo and the place of the variant.
    Repo(u32, u32),
    /// `Some`, `Ok` or `Err`.
    Std(&'static str),
}

fn names_of(p: &[Seg], names: &[u32]) -> Vec<u32> {
    p.iter().map(|s| names[s.name as usize]).collect()
}

fn names_last(names: &[u32]) -> Option<&u32> {
    names.last()
}

/// Takes the references off a type. Gives how a pattern then binds: by
/// value, by `&`, or by `&mut`.
fn peel(t: &Ty) -> (&Ty, Option<bool>) {
    let (mut t, mut mode) = (t, None);
    while let Ty::Ref(m, x) = t {
        mode = Some(*m && mode.unwrap_or(true));
        t = x;
    }
    (t, mode)
}

fn wrap(t: Ty, mode: Option<bool>) -> Ty {
    match mode {
        Some(m) => reference(m, t),
        None => t,
    }
}

/// True for a type that derefs to what its first argument says.
fn is_pointer(p: &str) -> bool {
    matches!(
        p,
        "std::boxed::Box" | "std::rc::Rc" | "std::sync::Arc" | "std::vec::Vec"
    )
}

/// The next type on the deref path.
fn next_type(t: &Ty) -> Option<Ty> {
    match t {
        Ty::Std(VEC, a) => Some(Ty::Slice(Box::new(arg(a, 0)))),
        Ty::Std(p, a) if is_pointer(p) => Some(arg(a, 0)),
        Ty::Array(x) => Some(Ty::Slice(x.clone())),
        _ => None,
    }
}

/// The written type with each `_` filled from the type of the value.
fn merge(written: &Ty, found: &Ty) -> Ty {
    let list = |x: &[Ty], y: &[Ty]| {
        x.iter()
            .enumerate()
            .map(|(i, t)| merge(t, &arg(y, i)))
            .collect()
    };
    match (written, found) {
        (Ty::Unknown("no written type"), _) => found.clone(),
        (Ty::Adt(i, x), Ty::Adt(j, y)) if i == j => Ty::Adt(*i, list(x, y)),
        (Ty::Std(i, x), Ty::Std(j, y)) if i == j => Ty::Std(i, list(x, y)),
        (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => Ty::Tuple(list(x, y)),
        (Ty::Ref(m, x), Ty::Ref(_, y)) => reference(*m, merge(x, y)),
        _ => written.clone(),
    }
}

/// The type of an `if` or a `match` from the types of its branches.
fn join(types: Vec<Ty>) -> Ty {
    let mut out: Option<Ty> = None;
    let mut hole = false;
    for t in types {
        match (&out, t) {
            (_, Ty::Never) => {}
            (_, Ty::Unknown(_)) => hole = true,
            (None, t) => out = Some(t),
            (Some(a), b) if *a == b => {}
            (Some(a), b) => match same_head(a, &b) {
                Some(t) => out = Some(t),
                None => return Ty::Unknown("branches with different types"),
            },
        }
    }
    match out {
        // A reference can change its type to the one of an unknown branch.
        Some(Ty::Ref(..)) if hole => Ty::Unknown("a branch with an unknown type"),
        Some(t) => t,
        None if hole => Ty::Unknown("branches with unknown types"),
        None => Ty::Never,
    }
}

/// One type for two branches that differ only in unknown arguments.
fn same_head(a: &Ty, b: &Ty) -> Option<Ty> {
    let list = |x: &[Ty], y: &[Ty]| -> Vec<Ty> {
        (0..x.len().max(y.len()))
            .map(|i| match (arg(x, i), arg(y, i)) {
                (Ty::Unknown(_), t) => t,
                (t, _) => t,
            })
            .collect()
    };
    match (a, b) {
        (Ty::Adt(i, x), Ty::Adt(j, y)) if i == j => Some(Ty::Adt(*i, list(x, y))),
        (Ty::Std(i, x), Ty::Std(j, y)) if i == j => Some(Ty::Std(i, list(x, y))),
        (Ty::Prim(INT | FLOAT), Ty::Prim(_)) => Some(b.clone()),
        (Ty::Prim(_), Ty::Prim(INT | FLOAT)) => Some(a.clone()),
        _ => None,
    }
}

/// The type of `t[i]`.
fn index(t: &Ty, i: &Ty) -> Ty {
    let mut t = t.clone();
    for _ in 0..10 {
        t = match t {
            Ty::Ref(_, x) => *x,
            Ty::Slice(x) | Ty::Array(x) if matches!(i, Ty::Prim(INT | "usize")) => return *x,
            Ty::Slice(_) | Ty::Array(_) => {
                return match i {
                    Ty::Std("std::ops::Range", _) => match t {
                        Ty::Array(x) => Ty::Slice(x),
                        t => t,
                    },
                    _ => Ty::Unknown("index"),
                }
            }
            Ty::Unknown(w) => return Ty::Unknown(w),
            Ty::Std(HASH_MAP | TREE_MAP, a) => return arg(&a, 1),
            t => match next_type(&t) {
                Some(n) => n,
                None => return Ty::Unknown("index"),
            },
        };
    }
    Ty::Unknown("index")
}
