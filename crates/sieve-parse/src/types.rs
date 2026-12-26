//! The facts that a type engine needs from one source file: its
//! declarations and its function bodies, as small typed trees. Extraction
//! writes them and draws no conclusion. The link step reads them, gives each
//! receiver a type, and finds the target of each method call.
//!
//! A fact this pass cannot read becomes `Other` or a flag. The link step then
//! makes no exact link from it.

use std::collections::HashMap;

use crate::pack::{pack_enum, pack_struct, Pack, Reader};

/// An index into `names` of the same struct.
pub type Sym = u32;
/// An index into `types` of the same struct.
pub type TyId = u32;
/// An index into `Bodies::exprs`.
pub type ExprId = u32;
/// An index into `Bodies::pats`.
pub type PatId = u32;

/// One segment of a path, with its generic arguments. A path that starts
/// with `::` has an empty first name.
#[derive(Debug, Clone, PartialEq)]
pub struct Seg {
    pub name: Sym,
    pub args: Vec<TyId>,
}

/// A written type, not resolved.
#[derive(Debug, Clone, PartialEq)]
pub enum TyExpr {
    /// A form with no known type: `impl Tr`, `dyn Tr`, a function type.
    Other,
    /// `_`.
    Infer,
    Never,
    Ptr,
    Path(Vec<Seg>),
    /// `&T`, or `&mut T` when the flag is set.
    Ref(bool, TyId),
    Tuple(Vec<TyId>),
    Slice(TyId),
    Array(TyId),
}

/// How a method takes its receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// No receiver: an associated function.
    None,
    /// `self`.
    Value,
    /// `&self`.
    Ref,
    /// `&mut self`.
    RefMut,
    /// `self: T`.
    Typed,
}

/// Who can name an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vis {
    Private,
    Public,
    /// `pub(crate)`.
    Crate,
    /// `pub(super)` or `pub(in path)`.
    Limited,
}

/// The block that holds a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    Free,
    Impl(u32),
    Trait(u32),
}

/// One module-like scope: the file, an inline `mod`, or a block with items.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopeDecl {
    /// The scope around it. The file scope, at index 0, has none.
    pub parent: Option<u32>,
    pub block: bool,
    pub cfg: bool,
    pub uses: Vec<UseDecl>,
    /// Each `mod name;` with its `#[path]` value.
    pub files: Vec<(Sym, Option<String>)>,
    /// Each macro call in item position.
    pub macros: Vec<MacroUse>,
    pub items: Vec<Item>,
    /// The child modules with `#[macro_use]`. The empty name stands for the
    /// file itself.
    pub leaks: Vec<Sym>,
    /// The names of `uses` that stand in a type position of this scope.
    pub typed: Vec<Sym>,
}

/// One name of a scope and what it names.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub name: Sym,
    pub vis: Vis,
    pub cfg: bool,
    pub kind: ItemKind,
}

/// What an item is, with its index in the list of its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    /// An inline `mod`: the index in `scopes`.
    Scope(u32),
    /// A `mod name;`: the index in `ScopeDecl::files`.
    File(u32),
    Fn(u32),
    Adt(u32),
    Trait(u32),
    Alias(u32),
    Const(u32),
    /// A name with a meaning this pass does not read, in both namespaces.
    Other,
    /// A type of another crate, known by name only.
    Type,
    /// A function or a constant of another crate, known by name only.
    Value,
}

/// One name that a `use` binds. The local name of a glob is `*`.
#[derive(Debug, Clone, PartialEq)]
pub struct UseDecl {
    pub path: Vec<Sym>,
    pub local: Sym,
    pub vis: Vis,
    pub cfg: bool,
}

/// One macro call: its path, and what its argument tokens can declare.
/// `calls` holds the macros that the arguments call.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroUse {
    pub path: Vec<Sym>,
    pub words: u32,
    pub calls: Vec<Sym>,
    /// The names in the arguments, for a crate outside the repo.
    pub names: Vec<Sym>,
}

/// One macro definition. `words` tells what its body can declare. `plain` is
/// set when each argument is a whole expression, type or name.
#[derive(Debug, Clone, PartialEq)]
pub struct MacroDecl {
    pub name: Sym,
    pub scope: u32,
    pub words: u32,
    pub plain: bool,
    pub calls: Vec<Sym>,
    /// The macros that it calls inside the body of a function.
    pub inner: Vec<Sym>,
    /// The names that its body can declare, for a crate outside the repo.
    pub names: Vec<Sym>,
    /// The first name of each `use` in it, for a crate outside the repo. An
    /// empty one stands for a path that starts in another way.
    pub heads: Vec<Sym>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    pub name: Sym,
    /// The graph node id without the file path; empty when there is no node.
    pub id: String,
    pub scope: u32,
    pub owner: Owner,
    pub form: Form,
    pub vis: Vis,
    pub cfg: bool,
    pub is_async: bool,
    pub generics: Vec<Sym>,
    pub params: Vec<TyId>,
    pub ret: Option<TyId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDecl {
    pub scope: u32,
    pub cfg: bool,
    /// The text of its bounds, or an empty name when it has none.
    pub bounds: Sym,
    pub generics: Vec<Sym>,
    pub ty: TyId,
    pub of: Option<Vec<Seg>>,
    pub assoc: Vec<(Sym, TyId)>,
}

/// One struct, enum or union. A struct or union has one variant.
#[derive(Debug, Clone, PartialEq)]
pub struct AdtDecl {
    pub name: Sym,
    pub scope: u32,
    pub is_enum: bool,
    /// True when a type parameter can be unsized.
    pub unsized_param: bool,
    pub derives_clone: bool,
    pub generics: Vec<Sym>,
    pub variants: Vec<Variant>,
}

/// One variant with its fields. A tuple field has its position as its name.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub name: Sym,
    pub fields: Vec<(Sym, TyId)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AliasDecl {
    pub scope: u32,
    pub generics: Vec<Sym>,
    pub ty: TyId,
}

/// The declarations of one file. No line number is in here, so an edit
/// inside a function body leaves the packed form as it was.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Decls {
    pub names: Vec<String>,
    pub types: Vec<TyExpr>,
    pub scopes: Vec<ScopeDecl>,
    pub fns: Vec<FnDecl>,
    pub impls: Vec<ImplDecl>,
    pub adts: Vec<AdtDecl>,
    /// The scope of each trait.
    pub traits: Vec<u32>,
    pub aliases: Vec<AliasDecl>,
    /// The scope and the written type of each `const` and `static`.
    pub consts: Vec<(u32, TyId)>,
    pub macros: Vec<MacroDecl>,
    /// True when the file names `macro_export`, so its macros go far.
    pub exports: bool,
}

/// One pattern.
#[derive(Debug, Clone, PartialEq)]
pub enum Pat {
    /// Binds nothing that this pass reads.
    Other,
    /// `..`.
    Rest,
    Bind(Sym),
    /// `ref name`, or `ref mut name` when the flag is set.
    BindRef(bool, Sym),
    /// `name @ pattern`.
    At(PatId, PatId),
    /// `&pattern`.
    Ref(PatId),
    Tuple(Vec<PatId>),
    TupleStruct(Vec<Seg>, Vec<PatId>),
    Struct(Vec<Seg>, Vec<(Sym, PatId)>),
    Slice(Vec<PatId>),
    Or(Vec<PatId>),
}

/// One expression. Each child list is in evaluation order.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// No known type. The children still get a visit.
    Other(Vec<ExprId>),
    /// A literal, by the name of its type.
    Lit(Sym),
    Path(Vec<Seg>),
    Call(ExprId, Vec<ExprId>, u32),
    /// Receiver, name, written generic arguments, arguments, line.
    Method(ExprId, Sym, Vec<TyId>, Vec<ExprId>, u32),
    Field(ExprId, Sym),
    Struct(Vec<Seg>, Vec<(Sym, ExprId)>, Option<ExprId>),
    Ref(bool, ExprId),
    Deref(ExprId),
    /// `-x` or `!x`.
    Neg(ExprId),
    Try(ExprId),
    Await(ExprId),
    Index(ExprId, ExprId),
    Range(Vec<ExprId>),
    /// A comparison or a logical operator.
    Test(ExprId, ExprId),
    Arith(ExprId, ExprId),
    /// The scope of its items, the macro calls in statement position, the
    /// statements.
    Block(Option<u32>, Vec<MacroUse>, Vec<Stmt>),
    If(ExprId, ExprId, Option<ExprId>),
    /// A `let` condition.
    Let(PatId, ExprId),
    Match(ExprId, Vec<Arm>),
    While(ExprId, ExprId),
    Loop(ExprId),
    For(PatId, ExprId, ExprId),
    Closure(Vec<(PatId, Option<TyId>)>, ExprId),
    Tuple(Vec<ExprId>),
    Array(Vec<ExprId>),
    /// `vec![..]`.
    Vec(Vec<ExprId>),
    Cast(ExprId, TyId),
    Assign(ExprId, ExprId),
    /// `return`, `break` or `continue`.
    Jump(Vec<ExprId>),
    Macro(MacroUse, Vec<ExprId>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arm {
    pub pat: PatId,
    pub guard: Option<ExprId>,
    pub body: ExprId,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// Pattern, written type, value, `else` block.
    Let(PatId, Option<TyId>, Option<ExprId>, Option<ExprId>),
    /// An expression. The flag is set when a `;` ends it.
    Expr(ExprId, bool),
}

/// One body: a function, or a value outside each function.
#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    /// The function, or `None` for the value of a `const` and for the
    /// arguments of an item macro.
    pub of: Option<u32>,
    pub scope: u32,
    pub owner: Owner,
    /// The owner of the function around this one, for a nested function.
    pub outer: Owner,
    /// The id of the graph node around the body, without the file path.
    pub source: String,
    /// The parameter patterns, without the receiver.
    pub params: Vec<PatId>,
    pub expr: ExprId,
}

/// The bodies of one file. It has its own names and types, so a reader can
/// skip it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bodies {
    pub names: Vec<String>,
    pub types: Vec<TyExpr>,
    pub pats: Vec<Pat>,
    pub exprs: Vec<Expr>,
    pub bodies: Vec<Body>,
}

/// Gives each string one number.
#[derive(Default)]
pub struct Interner {
    ids: HashMap<String, u32>,
    pub names: Vec<String>,
}

impl Interner {
    pub fn get(&mut self, s: &str) -> u32 {
        if let Some(i) = self.ids.get(s) {
            return *i;
        }
        let i = self.names.len() as u32;
        self.ids.insert(s.to_string(), i);
        self.names.push(s.to_string());
        i
    }

    pub fn find(&self, s: &str) -> Option<u32> {
        self.ids.get(s).copied()
    }
}

pack_struct!(Seg { name, args });
pack_enum!(TyExpr { 0 => Other, 1 => Infer, 2 => Never, 3 => Ptr, 4 => Path(a), 5 => Ref(a, b), 6 => Tuple(a), 7 => Slice(a), 8 => Array(a) });
pack_enum!(Form { 0 => None, 1 => Value, 2 => Ref, 3 => RefMut, 4 => Typed });
pack_enum!(Vis { 0 => Private, 1 => Public, 2 => Crate, 3 => Limited });
pack_enum!(Owner { 0 => Free, 1 => Impl(a), 2 => Trait(a) });
pack_struct!(ScopeDecl {
    parent,
    block,
    cfg,
    uses,
    files,
    macros,
    items,
    leaks,
    typed
});
pack_struct!(Item {
    name,
    vis,
    cfg,
    kind
});
pack_enum!(ItemKind { 0 => Scope(a), 1 => File(a), 2 => Fn(a), 3 => Adt(a), 4 => Trait(a), 5 => Alias(a), 6 => Const(a), 7 => Other, 8 => Type, 9 => Value });
pack_struct!(UseDecl {
    path,
    local,
    vis,
    cfg
});
pack_struct!(MacroUse {
    path,
    words,
    calls,
    names
});
pack_struct!(MacroDecl {
    name,
    scope,
    words,
    plain,
    calls,
    inner,
    names,
    heads
});
pack_struct!(FnDecl {
    name,
    id,
    scope,
    owner,
    form,
    vis,
    cfg,
    is_async,
    generics,
    params,
    ret
});
pack_struct!(ImplDecl {
    scope,
    cfg,
    bounds,
    generics,
    ty,
    of,
    assoc
});
pack_struct!(AdtDecl {
    name,
    scope,
    is_enum,
    unsized_param,
    derives_clone,
    generics,
    variants
});
pack_struct!(Variant { name, fields });
pack_struct!(AliasDecl {
    scope,
    generics,
    ty
});
pack_struct!(Decls {
    names,
    types,
    scopes,
    fns,
    impls,
    adts,
    traits,
    aliases,
    consts,
    macros,
    exports
});
pack_enum!(Pat { 0 => Other, 1 => Rest, 2 => Bind(a), 3 => BindRef(a, b), 4 => At(a, b), 5 => Ref(a), 6 => Tuple(a), 7 => TupleStruct(a, b), 8 => Struct(a, b), 9 => Slice(a), 10 => Or(a) });
pack_enum!(Expr {
    0 => Other(a), 1 => Lit(a), 2 => Path(a), 3 => Call(a, b, c), 4 => Method(a, b, c, d, e),
    5 => Field(a, b), 6 => Struct(a, b, c), 7 => Ref(a, b), 8 => Deref(a), 9 => Neg(a),
    10 => Try(a), 11 => Await(a), 12 => Index(a, b), 13 => Range(a), 14 => Test(a, b),
    15 => Arith(a, b), 16 => Block(a, b, c), 17 => If(a, b, c), 18 => Let(a, b),
    19 => Match(a, b), 20 => While(a, b), 21 => Loop(a), 22 => For(a, b, c),
    23 => Closure(a, b), 24 => Tuple(a), 25 => Array(a), 26 => Vec(a), 27 => Cast(a, b),
    28 => Assign(a, b), 29 => Jump(a), 30 => Macro(a, b)
});
pack_struct!(Arm { pat, guard, body });
pack_enum!(Stmt { 0 => Let(a, b, c, d), 1 => Expr(a, b) });
pack_struct!(Body {
    of,
    scope,
    owner,
    outer,
    source,
    params,
    expr
});
pack_struct!(Bodies {
    names,
    types,
    pats,
    exprs,
    bodies
});
