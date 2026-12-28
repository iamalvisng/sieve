//! Reads the facts of one Rust file from its syntax tree: the declarations,
//! and each body as a small typed tree. See `types.rs`.
//!
//! tree-sitter gives the arguments of a macro as flat tokens. This pass
//! parses them alone, as the arguments of a call. An argument list that does
//! not parse as such gives no facts.

use std::collections::{BTreeMap, BTreeSet};

use tree_sitter::{Node as TsNode, Parser, Tree};

use crate::types::{
    AdtDecl, AliasDecl, Arm, Bodies, Body, Decls, Expr, ExprId, FnDecl, Form, ImplDecl, Interner,
    Item, ItemKind, MacroDecl, MacroUse, Owner, Pat, PatId, ScopeDecl, Seg, Stmt, Sym, TyExpr,
    TyId, UseDecl, Variant, Vis,
};

/// The start of the key of a file that the build script of a crate writes.
pub const GENERATED: &str = "include!";

/// What the tokens of a macro can declare. The bits of `MacroUse::words`.
pub const WORD_USE: u32 = 1;
pub const WORD_MOD: u32 = 2;
pub const WORD_TRAIT: u32 = 4;
pub const WORD_TYPE: u32 = 8;
pub const WORD_VALUE: u32 = 16;
pub const WORD_IMPL: u32 = 32;
/// The tokens hold a macro call or definition that can declare anything.
pub const WORD_ANY: u32 = 64;
/// An import or another item with an effect only inside a function.
pub const WORD_INNER: u32 = 128;
/// A `use` that ends with `*`.
pub const WORD_GLOB: u32 = 256;

/// Attributes that leave the item as it is written. An unknown attribute can
/// be a macro that writes the item again.
const INERT: &[&str] = &[
    "allow",
    "automatically_derived",
    "bench",
    "cfg",
    "clippy",
    "cold",
    "deny",
    "deprecated",
    "derive",
    "diagnostic",
    "doc",
    "expect",
    "export_name",
    "forbid",
    "global_allocator",
    "ignore",
    "inline",
    "link",
    "link_name",
    "link_section",
    "macro_export",
    "macro_use",
    "must_use",
    "no_mangle",
    "non_exhaustive",
    "panic_handler",
    "path",
    "proc_macro",
    "proc_macro_attribute",
    "proc_macro_derive",
    "repr",
    "rustfmt",
    "should_panic",
    "target_feature",
    "test",
    "track_caller",
    "unsafe",
    "warn",
];

/// What the attributes of one item say.
#[derive(Default, Clone)]
struct Attrs {
    cfg: bool,
    /// An attribute that can write the item again.
    rewrites: bool,
    macro_use: bool,
    clone: bool,
    /// True when only a test build has the item.
    test: bool,
    path: Option<String>,
}

/// Where the walk stands. `src` is the text of the current tree, and `row` is
/// the line of the file where that text starts.
#[derive(Clone, Copy)]
struct At<'s> {
    src: &'s str,
    row: u32,
    scope: u32,
    owner: Owner,
    /// The owner of the function around a nested item.
    outer: Owner,
    /// True inside a body, which has its own names and types.
    body: bool,
    /// True inside the arguments of a macro.
    in_macro: bool,
    /// True below an attribute that can write the code again.
    rewritten: bool,
    /// The levels of the macro arguments around this place. Each one is a
    /// tree of its own.
    levels: usize,
}

/// Parses the arguments of a macro, and gives the levels that count for the
/// code in them. `None` when the macros around them nest too deep.
fn parse_inner(parser: &mut Parser, inner: &str, at: At) -> Option<(Tree, usize)> {
    let parsed = parser.parse(inner, None)?;
    let levels = at.levels + crate::deep::depth(parsed.root_node());
    (levels <= crate::deep::MAX_DEPTH).then_some((parsed, levels))
}

struct Pass<'a> {
    /// Set when the file is of another crate: no body, and more about macros.
    outline: Option<Outline>,
    parser: &'a mut Parser,
    path: &'a str,
    defs: &'a [(String, usize, usize)],
    d: Decls,
    names: Interner,
    b: Bodies,
    body_names: Interner,
    /// The type parameters in scope.
    generics: Vec<String>,
    /// Each single name that stands in a type position, with its scope.
    typed: BTreeSet<(u32, String)>,
    /// The graph node around the current body.
    source: String,
}

/// The parts of an outline that wait for the macros of the whole crate.
#[derive(Default)]
pub struct Outline {
    /// The items in the arguments of an item macro.
    pub wrapped: Vec<Wrapped>,
    /// Each macro of the file, with true when it takes whole items only.
    pub item_macros: Vec<(String, bool)>,
    /// The text of each macro that takes no argument. The crate gives the
    /// ones that it knows, and the file adds its own.
    pub fixed: BTreeMap<String, String>,
    /// The macros without arguments that the file calls and does not know.
    pub unknown: BTreeSet<String>,
}

/// The items inside one item macro. They stand in a scope of their own until
/// the macro is known.
pub struct Wrapped {
    pub scope: u32,
    /// The place of the call in `ScopeDecl::macros`.
    pub call: u32,
    pub inner: u32,
    /// True when the macro gives just these items.
    pub sure: bool,
}

/// The name that a trait has for methods this pass cannot list.
pub const ANY_METHOD: &str = "*";

/// Reads the declarations of a file of another crate, without the bodies.
/// `fixed` holds the text of the macros of the crate that take no argument.
pub fn extract_outline(
    root: TsNode,
    source: &str,
    parser: &mut Parser,
    fixed: &BTreeMap<String, String>,
) -> (Decls, Outline) {
    let outline = Some(Outline {
        fixed: fixed.clone(),
        ..Outline::default()
    });
    let (d, _, o) = extract(root, "", source, &[], parser, outline);
    (d, o.unwrap_or_default())
}

/// Reads the facts of the file `path`. `defs` holds the graph nodes with
/// their byte spans.
pub fn extract_facts(
    root: TsNode,
    path: &str,
    source: &str,
    defs: &[(String, usize, usize)],
    parser: &mut Parser,
) -> (Decls, Bodies) {
    let (d, b, _) = extract(root, path, source, defs, parser, None);
    (d, b)
}

fn extract(
    root: TsNode,
    path: &str,
    source: &str,
    defs: &[(String, usize, usize)],
    parser: &mut Parser,
    outline: Option<Outline>,
) -> (Decls, Bodies, Option<Outline>) {
    let mut p = Pass {
        outline,
        parser,
        path,
        defs,
        d: Decls::default(),
        names: Interner::default(),
        b: Bodies::default(),
        body_names: Interner::default(),
        generics: Vec::new(),
        typed: BTreeSet::new(),
        source: String::new(),
    };
    p.new_scope(None, false, false);
    let at = At {
        src: source,
        row: 0,
        scope: 0,
        owner: Owner::Free,
        outer: Owner::Free,
        body: false,
        in_macro: false,
        rewritten: false,
        levels: 0,
    };
    p.items(root, at);
    p.settle_typed();
    if source
        .lines()
        .any(|l| l.contains("#!") && l.contains("macro_use"))
    {
        let own = p.names.get("");
        p.d.scopes[0].leaks.push(own);
    }
    p.d.names = p.names.names;
    p.d.exports = source.contains("macro_export");
    p.b.names = p.body_names.names;
    (p.d, p.b, p.outline)
}

fn text<'s>(n: TsNode, at: At<'s>) -> &'s str {
    at.src.get(n.byte_range()).unwrap_or("")
}

fn named(n: TsNode) -> Vec<TsNode> {
    let mut walk = n.walk();
    n.named_children(&mut walk)
        .filter(|c| !matches!(c.kind(), "line_comment" | "block_comment"))
        .collect()
}

fn field<'t>(n: TsNode<'t>, name: &str) -> Option<TsNode<'t>> {
    n.child_by_field_name(name)
}

/// The children of a pattern list. `_` has no name in the grammar, so this
/// keeps it, or each later place would move.
fn pattern_children(n: TsNode) -> Vec<TsNode> {
    let mut walk = n.walk();
    n.children(&mut walk)
        .filter(|c| c.is_named() || c.kind() == "_")
        .filter(|c| {
            !matches!(
                c.kind(),
                "line_comment" | "block_comment" | "attribute_item"
            )
        })
        .collect()
}

fn has_child(n: TsNode, kind: &str) -> bool {
    let mut walk = n.walk();
    let found = n.children(&mut walk).any(|c| c.kind() == kind);
    found
}

/// Splits `body` at the commas outside brackets.
fn split_commas(body: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, c) in body.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&body[start..]);
    out
}

fn first_word(s: &str) -> &str {
    let s = s.trim_start();
    let end = s
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(s.len());
    &s[..end]
}

impl Attrs {
    fn read(&mut self, attribute: &str) {
        let inner = attribute
            .trim()
            .trim_start_matches('#')
            .trim_start_matches('!')
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim();
        self.read_one(inner);
    }

    fn read_one(&mut self, inner: &str) {
        let name = first_word(inner);
        match name {
            "cfg" => {
                self.cfg = true;
                let rule = inner
                    .trim_start_matches("cfg")
                    .replace(char::is_whitespace, "");
                let starts = ["(test)", "(doctest)", "(all(test,", "(all(doctest,"];
                self.test |= starts.iter().any(|s| rule.starts_with(s));
            }
            "cfg_attr" => {
                self.cfg = true;
                let args = inner.trim_start_matches("cfg_attr").trim();
                let args = args.trim_start_matches('(').trim_end_matches(')');
                let before = self.path.take();
                for part in split_commas(args).into_iter().skip(1) {
                    if !part.trim().is_empty() {
                        self.read_one(part.trim());
                    }
                }
                // Such a path holds only under the condition.
                let own = self.path.take().map(|p| format!("?{p}"));
                self.path = match (before, own) {
                    (Some(a), Some(b)) => Some(format!("{a}\n{b}")),
                    (a, b) => a.or(b),
                };
            }
            "macro_use" => self.macro_use = true,
            "derive" => {
                self.clone |= inner
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|w| w == "Clone");
            }
            "path" => {
                let value = inner.split('"').nth(1);
                self.path = Some(value.unwrap_or("").to_string());
            }
            _ if INERT.contains(&name) => {}
            _ => self.rewrites = true,
        }
    }
}

/// What one token can declare.
fn word_of(token: &str) -> u32 {
    match token {
        "use" => WORD_USE,
        "mod" => WORD_MOD,
        "trait" => WORD_TRAIT,
        "struct" | "enum" | "union" | "type" => WORD_TYPE,
        "fn" | "const" | "static" => WORD_VALUE,
        "impl" => WORD_IMPL,
        "macro_rules" | "extern" => WORD_ANY,
        _ => 0,
    }
}

/// The part of `words` that a function body passes on to the code around the
/// function. An item in a body has no name outside, but an `impl` counts, and
/// an import changes what the arguments in that body mean.
pub fn from_body(words: u32) -> u32 {
    let own = WORD_VALUE | WORD_TYPE | WORD_IMPL;
    let rest = words & !own != 0;
    words & own | if rest { WORD_INNER } else { 0 }
}

/// The macro calls among some tokens.
#[derive(Default)]
struct Calls {
    outer: Vec<String>,
    /// The ones inside the body of a function.
    inner: Vec<String>,
    /// The names that the tokens can declare; `None` when nobody needs them.
    names: Option<BTreeSet<String>>,
    /// The first name of each `use`; empty when it is no name.
    heads: BTreeSet<String>,
}

/// Reads the tokens below `n`: what they can declare, and each macro call.
/// `all` tells that each name in them counts.
fn scan_tokens(n: TsNode, at: At, calls: &mut Calls, all: bool) -> u32 {
    // Where the tokens before stand: in no item, in a constant before its
    // value, before a body, before the name of an item, in a `use`, or before
    // the arguments of a macro.
    #[derive(PartialEq)]
    enum State {
        Free,
        Constant,
        Body,
        Name,
        Module,
        Head,
        Use,
        Arguments,
    }
    let mut state = State::Free;
    let mut words = 0;
    let mut walk = n.walk();
    let kids: Vec<TsNode> = n.children(&mut walk).collect();
    for (i, k) in kids.iter().enumerate() {
        match k.kind() {
            "string_literal" | "raw_string_literal" | "char_literal" | "line_comment"
            | "block_comment" => {}
            "!" if i > 0
                && kids
                    .get(i + 1)
                    .is_some_and(|t| t.kind().starts_with("token_tree")) =>
            {
                match kids[i - 1].kind() {
                    "identifier" => {
                        calls.outer.push(text(kids[i - 1], at).to_string());
                        state = State::Arguments;
                    }
                    // `#![..]`, `!(a)` or a macro name from an argument.
                    "metavariable" => {
                        words |= WORD_ANY;
                        state = State::Free;
                    }
                    _ => {}
                }
            }
            _ if k.child_count() == 0 => {
                let token = text(*k, at);
                if let (Some(names), "identifier") = (&mut calls.names, k.kind()) {
                    if all
                        || matches!(
                            state,
                            State::Name | State::Module | State::Head | State::Use
                        )
                    {
                        names.insert(token.to_string());
                    }
                }
                if state == State::Head && token != "::" {
                    let name = k.kind() == "identifier";
                    let head = if name { token } else { "" };
                    calls.heads.insert(head.to_string());
                    state = State::Use;
                }
                if token == "*" && state == State::Use {
                    words |= WORD_GLOB;
                }
                state = match token {
                    "fn" => State::Body,
                    "const" | "static" => State::Constant,
                    "=" if state == State::Constant => State::Body,
                    "struct" | "enum" | "union" | "type" | "trait" => State::Name,
                    "mod" => State::Module,
                    "use" => State::Head,
                    ";" | "impl" => State::Free,
                    _ if state == State::Name => State::Free,
                    _ => state,
                };
                let next = kids.get(i + 1).map_or("", |t| text(*t, at));
                words |= match token {
                    "extern" if next != "crate" => WORD_VALUE | WORD_TYPE,
                    _ => word_of(token),
                };
            }
            _ if matches!(state, State::Body | State::Module) && text(*k, at).starts_with('{') => {
                let mut own = Calls::default();
                words |= from_body(scan_tokens(*k, at, &mut own, false));
                calls.inner.append(&mut own.outer);
                calls.inner.append(&mut own.inner);
                state = State::Free;
            }
            _ => {
                if state == State::Head {
                    calls.heads.insert(String::new());
                    state = State::Use;
                }
                let inside = scan_tokens(
                    *k,
                    at,
                    calls,
                    all || state == State::Use || state == State::Arguments,
                );
                words |= inside;
                if state == State::Arguments {
                    state = State::Free;
                } else if state == State::Use && text(*k, at).contains('*') {
                    words |= WORD_GLOB;
                }
            }
        }
    }
    words
}

impl Pass<'_> {
    fn sym(&mut self, s: &str, at: At) -> Sym {
        if at.body {
            self.body_names.get(s)
        } else {
            self.names.get(s)
        }
    }

    fn new_scope(&mut self, parent: Option<u32>, block: bool, cfg: bool) -> u32 {
        self.d.scopes.push(ScopeDecl {
            parent,
            block,
            cfg,
            uses: Vec::new(),
            files: Vec::new(),
            macros: Vec::new(),
            items: Vec::new(),
            leaks: Vec::new(),
            typed: Vec::new(),
        });
        self.d.scopes.len() as u32 - 1
    }

    /// The id, without the file path, of the innermost graph node around `byte`.
    fn enclosing(&self, byte: usize) -> String {
        self.defs
            .iter()
            .filter(|(_, s, e)| *s <= byte && byte < *e)
            .min_by_key(|(_, s, e)| e - s)
            .map(|(id, _, _)| self.short_id(id))
            .unwrap_or_default()
    }

    fn short_id(&self, id: &str) -> String {
        id.strip_prefix(self.path).unwrap_or(id).to_string()
    }

    /// Keeps each typed name that a `use` of the nearest scope binds.
    fn settle_typed(&mut self) {
        for (scope, name) in std::mem::take(&mut self.typed) {
            let Some(name) = self.names.find(&name) else {
                continue;
            };
            let mut at = scope as usize;
            loop {
                let s = &self.d.scopes[at];
                let is_item = s.items.iter().any(|i| i.name == name);
                let is_use = s.uses.iter().any(|u| u.local == name);
                if is_use && !is_item && !s.typed.contains(&name) {
                    self.d.scopes[at].typed.push(name);
                }
                let s = &self.d.scopes[at];
                match s.parent {
                    Some(up) if s.block && !is_item && !is_use => at = up as usize,
                    _ => break,
                }
            }
        }
        for s in &mut self.d.scopes {
            s.typed.sort_unstable();
        }
    }

    // Declarations.

    fn vis(n: TsNode, at: At) -> Vis {
        let mut walk = n.walk();
        let found = n
            .children(&mut walk)
            .find(|c| c.kind() == "visibility_modifier");
        let compact: Option<String> =
            found.map(|v| text(v, at).chars().filter(|c| !c.is_whitespace()).collect());
        match compact.as_deref() {
            None => Vis::Private,
            Some("pub") => Vis::Public,
            Some("pub(crate)" | "crate") => Vis::Crate,
            Some("pub(self)") => Vis::Private,
            Some(_) => Vis::Limited,
        }
    }

    fn items(&mut self, body: TsNode, at: At) {
        let mut attrs = Attrs::default();
        for n in named(body) {
            if n.kind() == "attribute_item" {
                attrs.read(text(n, at));
                continue;
            }
            let own = std::mem::take(&mut attrs);
            // Cargo builds a dependency without its tests.
            if self.outline.is_none() || !own.test {
                self.item(n, &own, at);
            }
        }
    }

    fn add_item(&mut self, name: &str, vis: Vis, cfg: bool, kind: ItemKind, at: At) {
        let name = self.names.get(name);
        self.d.scopes[at.scope as usize].items.push(Item {
            name,
            vis,
            cfg,
            kind,
        });
    }

    /// Reads one item. Gives false when the node is no item.
    fn item(&mut self, n: TsNode, attrs: &Attrs, outer: At) -> bool {
        let at = At {
            body: false,
            owner: Owner::Free,
            outer: if outer.owner == Owner::Free {
                outer.outer
            } else {
                outer.owner
            },
            rewritten: outer.rewritten || attrs.rewrites,
            ..outer
        };
        let vis = Self::vis(n, at);
        let name = field(n, "name").map(|x| text(x, at)).unwrap_or("");
        // A nested item does not see the type parameters around it.
        let generics = std::mem::take(&mut self.generics);
        let source = self.source.clone();
        let mut known = true;
        match n.kind() {
            "function_item" => {
                let id = self.function(n, attrs, at);
                self.add_item(name, vis, attrs.cfg, ItemKind::Fn(id), at);
            }
            "struct_item" | "enum_item" | "union_item" => self.adt(n, name, vis, attrs, at),
            "type_item" => {
                let generics = self.type_params(n, at);
                let ty = self.opt_ty(field(n, "type"), at);
                self.d.aliases.push(AliasDecl {
                    scope: at.scope,
                    generics,
                    ty,
                });
                let id = self.d.aliases.len() as u32 - 1;
                self.add_item(name, vis, attrs.cfg, ItemKind::Alias(id), at);
            }
            "const_item" | "static_item" => {
                self.constant(n, at);
                let id = self.d.consts.len() as u32 - 1;
                self.add_item(name, vis, attrs.cfg, ItemKind::Const(id), at);
            }
            "trait_item" => {
                let id = self.d.traits.len() as u32;
                self.d.traits.push(at.scope);
                self.add_item(name, vis, attrs.cfg, ItemKind::Trait(id), at);
                self.type_params(n, at);
                let inner = At {
                    owner: Owner::Trait(id),
                    ..at
                };
                self.members(n, inner);
                if at.rewritten && self.outline.is_some() {
                    self.any_method(attrs.cfg, inner);
                }
            }
            "impl_item" => self.imp(n, attrs, at),
            "mod_item" => self.module(n, name, vis, attrs, at),
            "use_declaration" => {
                let ok = field(n, "argument")
                    .is_some_and(|a| self.use_tree(a, &[], (vis, attrs.cfg), at));
                if !ok {
                    self.add_use(&["?".to_string()], "*", vis, attrs.cfg, at);
                }
            }
            "extern_crate_declaration" => {
                let local = field(n, "alias").map_or(name, |a| text(a, at));
                let path = if name == "self" {
                    vec!["crate".to_string()]
                } else {
                    vec![String::new(), name.to_string()]
                };
                if local != "_" {
                    self.add_use(&path, local, vis, attrs.cfg, at);
                }
                if attrs.macro_use {
                    self.add_use(&["?".to_string()], "*", vis, attrs.cfg, at);
                }
            }
            "foreign_mod_item" => {
                for c in field(n, "body").map(named).unwrap_or_default() {
                    if let Some(x) = field(c, "name") {
                        self.add_item(text(x, at), vis, true, ItemKind::Other, at);
                    }
                }
            }
            "macro_definition" => self.macro_def(n, name, at),
            "macro_invocation" => self.item_macro(n, at),
            "expression_statement" => {
                for c in named(n) {
                    if c.kind() == "macro_invocation" {
                        self.item_macro(c, at);
                    } else {
                        self.unreadable(at);
                    }
                }
            }
            "ERROR" => self.unreadable(at),
            "empty_statement" | "inner_attribute_item" => {}
            _ => known = false,
        }
        self.generics = generics;
        self.source = source;
        known
    }

    /// Notes a part that this pass cannot read: it can declare anything.
    fn unreadable(&mut self, at: At) {
        let path = vec![self.names.get("?")];
        self.d.scopes[at.scope as usize].macros.push(MacroUse {
            path,
            words: WORD_ANY,
            calls: Vec::new(),
            names: Vec::new(),
        });
    }

    fn module(&mut self, n: TsNode, name: &str, vis: Vis, attrs: &Attrs, at: At) {
        if attrs.macro_use {
            let sym = self.names.get(name);
            self.d.scopes[at.scope as usize].leaks.push(sym);
        }
        if let Some(body) = field(n, "body") {
            let id = self.new_scope(Some(at.scope), false, attrs.cfg);
            self.add_item(name, vis, attrs.cfg, ItemKind::Scope(id), at);
            let source = self.enclosing(body.start_byte());
            self.source = source;
            self.items(body, At { scope: id, ..at });
        } else {
            let sym = self.names.get(name);
            let files = &mut self.d.scopes[at.scope as usize].files;
            files.push((sym, attrs.path.clone()));
            let id = files.len() as u32 - 1;
            // An attribute macro on a file module leaves its items unknown.
            let kind = if attrs.rewrites {
                ItemKind::Other
            } else {
                ItemKind::File(id)
            };
            self.add_item(name, vis, attrs.cfg, kind, at);
        }
    }

    /// The names of the type parameters, without lifetimes. They stay in
    /// scope until the item ends.
    fn type_params(&mut self, n: TsNode, at: At) -> Vec<Sym> {
        let mut out = Vec::new();
        for c in field(n, "type_parameters").map(named).unwrap_or_default() {
            let mut name = match c.kind() {
                "constrained_type_parameter" => field(c, "left"),
                "type_identifier" => Some(c),
                "lifetime" | "lifetime_parameter" | "attribute_item" => None,
                _ => field(c, "name"),
            };
            if let Some(inner) = name.filter(|x| x.kind() == "constrained_type_parameter") {
                name = field(inner, "left");
            }
            let Some(name) = name.filter(|x| x.kind() != "lifetime") else {
                continue;
            };
            let name = text(name, at);
            self.generics.push(name.to_string());
            out.push(self.names.get(name));
        }
        out
    }

    fn function(&mut self, n: TsNode, attrs: &Attrs, at: At) -> u32 {
        let generics = self.type_params(n, at);
        let name = self.names.get(field(n, "name").map_or("", |x| text(x, at)));
        let id = if at.in_macro {
            String::new()
        } else {
            self.defs
                .iter()
                .find(|(_, s, e)| *s == n.start_byte() && *e == n.end_byte())
                .map(|(id, _, _)| self.short_id(id))
                .unwrap_or_default()
        };
        let mut form = Form::None;
        let (mut params, mut patterns) = (Vec::new(), Vec::new());
        let mut cfg = false;
        for (i, p) in field(n, "parameters")
            .map(named)
            .unwrap_or_default()
            .into_iter()
            .enumerate()
        {
            match p.kind() {
                "attribute_item" => {
                    cfg = true;
                    continue;
                }
                "self_parameter" => {
                    form = match (has_child(p, "&"), has_child(p, "mutable_specifier")) {
                        (false, _) => Form::Value,
                        (true, false) => Form::Ref,
                        (true, true) => Form::RefMut,
                    };
                }
                "parameter" => {
                    let pat = field(p, "pattern");
                    let pat_text = pat.map_or("", |x| text(x, at));
                    if i == 0 && (pat_text == "self" || pat_text.ends_with(" self")) {
                        form = Form::Typed;
                    } else {
                        let ty = if cfg { None } else { field(p, "type") };
                        params.push(self.opt_ty(ty, at));
                        patterns.push(pat);
                    }
                }
                _ => {
                    params.push(self.add_ty(TyExpr::Other, at));
                    patterns.push(None);
                }
            }
            cfg = false;
        }
        let ret = match field(n, "return_type") {
            // The attribute can change the type.
            Some(_) | None if at.rewritten => Some(self.add_ty(TyExpr::Other, at)),
            Some(r) => Some(self.ty(r, at)),
            None => None,
        };
        let is_async = {
            let mut walk = n.walk();
            let found = n.children(&mut walk).any(|c| {
                c.kind() == "function_modifiers"
                    && text(c, at)
                        .split_whitespace()
                        .any(|w| matches!(w, "async" | "gen"))
            });
            found
        };
        self.d.fns.push(FnDecl {
            name,
            id,
            scope: at.scope,
            owner: at.owner,
            form,
            vis: Self::vis(n, at),
            cfg: attrs.cfg,
            is_async,
            generics,
            params,
            ret,
        });
        let index = self.d.fns.len() as u32 - 1;
        let read = !at.rewritten && self.outline.is_none();
        if let Some(body) = field(n, "body").filter(|_| read) {
            if !at.in_macro {
                self.source = self.enclosing(body.start_byte());
            }
            let inner = At { body: true, ..at };
            let params = patterns
                .into_iter()
                .map(|p| self.opt_pat(p, inner))
                .collect();
            let expr = self.expr(body, inner);
            self.b.bodies.push(Body {
                of: Some(index),
                scope: at.scope,
                owner: at.owner,
                outer: at.outer,
                source: self.source.clone(),
                params,
                expr,
            });
        }
        index
    }

    /// A value outside each function: a `const`, a `static`, an item macro.
    fn free_body(&mut self, exprs: Vec<ExprId>, at: At) {
        let expr = self.add_expr(Expr::Other(exprs));
        self.b.bodies.push(Body {
            of: None,
            scope: at.scope,
            owner: at.owner,
            outer: at.outer,
            source: self.source.clone(),
            params: Vec::new(),
            expr,
        });
    }

    fn constant(&mut self, n: TsNode, at: At) {
        let ty = self.opt_ty(field(n, "type"), at);
        self.d.consts.push((at.scope, ty));
        let read = !at.rewritten && self.outline.is_none();
        if let Some(v) = field(n, "value").filter(|_| read) {
            if !at.in_macro {
                self.source = self.enclosing(v.start_byte());
            }
            let e = self.expr(v, At { body: true, ..at });
            self.free_body(vec![e], at);
        }
    }

    fn adt(&mut self, n: TsNode, name: &str, vis: Vis, attrs: &Attrs, at: At) {
        let generics = self.type_params(n, at);
        let is_enum = n.kind() == "enum_item";
        let mut variants = Vec::new();
        if is_enum {
            for v in field(n, "body").map(named).unwrap_or_default() {
                if v.kind() == "enum_variant" {
                    let vname = field(v, "name").map_or("", |x| text(x, at));
                    let name = self.names.get(vname);
                    let fields = self.fields(field(v, "body"), at);
                    variants.push(Variant { name, fields });
                }
            }
        } else {
            let fields = self.fields(field(n, "body"), at);
            let name = self.names.get(name);
            variants.push(Variant { name, fields });
        }
        let sym = self.names.get(name);
        self.d.adts.push(AdtDecl {
            name: sym,
            scope: at.scope,
            is_enum,
            unsized_param: text(n, at).contains("?Sized"),
            derives_clone: attrs.clone && !attrs.cfg,
            generics,
            variants,
        });
        let id = self.d.adts.len() as u32 - 1;
        self.add_item(name, vis, attrs.cfg, ItemKind::Adt(id), at);
    }

    fn fields(&mut self, body: Option<TsNode>, at: At) -> Vec<(Sym, TyId)> {
        let Some(body) = body else { return Vec::new() };
        let mut out = Vec::new();
        if body.kind() == "field_declaration_list" {
            for f in named(body) {
                if let (Some(name), ty) = (field(f, "name"), field(f, "type")) {
                    let ty = self.opt_ty(ty, at);
                    out.push((self.names.get(text(name, at)), ty));
                }
            }
        } else {
            let mut walk = body.walk();
            let types: Vec<TsNode> = body.children_by_field_name("type", &mut walk).collect();
            for (i, t) in types.into_iter().enumerate() {
                let ty = self.ty(t, at);
                out.push((self.names.get(&i.to_string()), ty));
            }
        }
        out
    }

    fn imp(&mut self, n: TsNode, attrs: &Attrs, at: At) {
        let params = field(n, "type_parameters").map_or("", |t| text(t, at));
        let clause = {
            let mut walk = n.walk();
            let found = n
                .children(&mut walk)
                .find(|c| c.kind() == "where_clause")
                .map_or("", |c| text(c, at));
            found
        };
        let bounds = if params.contains(':') || !clause.is_empty() {
            let all = format!("{params} {clause}");
            all.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            String::new()
        };
        let bounds = self.names.get(&bounds);
        let generics = self.type_params(n, at);
        let ty = self.opt_ty(field(n, "type"), at);
        let of = field(n, "trait").map(|t| self.path(t, at).unwrap_or_default());
        let id = self.d.impls.len() as u32;
        self.d.impls.push(ImplDecl {
            scope: at.scope,
            cfg: attrs.cfg,
            bounds,
            generics,
            ty,
            of,
            assoc: Vec::new(),
        });
        let inner = At {
            owner: Owner::Impl(id),
            ..at
        };
        self.members(n, inner);
    }

    /// The items inside an `impl` or a `trait`.
    fn members(&mut self, n: TsNode, at: At) {
        let mut attrs = Attrs::default();
        for c in field(n, "body").map(named).unwrap_or_default() {
            if c.kind() == "attribute_item" {
                attrs.read(text(c, at));
                continue;
            }
            let own = std::mem::take(&mut attrs);
            let at = At {
                rewritten: at.rewritten || own.rewrites,
                ..at
            };
            let depth = self.generics.len();
            match c.kind() {
                "function_item" | "function_signature_item" => {
                    self.function(c, &own, at);
                }
                "const_item" => {
                    self.constant(c, at);
                }
                "type_item" => {
                    let has_params = field(c, "type_parameters").is_some();
                    if let (Owner::Impl(i), Some(name), false) =
                        (at.owner, field(c, "name"), has_params)
                    {
                        let ty = self.opt_ty(field(c, "type").filter(|_| !own.cfg), at);
                        let name = self.names.get(text(name, at));
                        self.d.impls[i as usize].assoc.push((name, ty));
                    }
                }
                // A macro in a trait can add a method to it.
                "macro_invocation" if matches!(at.owner, Owner::Trait(_)) => {
                    self.any_method(own.cfg, at);
                }
                // A macro here can add methods. A second method of one name
                // does not compile, so it cannot change a proven target.
                _ => {}
            }
            self.generics.truncate(depth);
        }
    }

    /// Notes that the trait around `at` can have methods this pass cannot see.
    fn any_method(&mut self, cfg: bool, at: At) {
        let name = self.names.get(ANY_METHOD);
        self.d.fns.push(FnDecl {
            name,
            id: String::new(),
            scope: at.scope,
            owner: at.owner,
            form: Form::None,
            vis: Vis::Public,
            cfg,
            is_async: false,
            generics: Vec::new(),
            params: Vec::new(),
            ret: None,
        });
    }

    fn add_use(&mut self, path: &[String], local: &str, vis: Vis, cfg: bool, at: At) {
        let path = path.iter().map(|s| self.names.get(s)).collect();
        let local = self.names.get(local);
        self.d.scopes[at.scope as usize].uses.push(UseDecl {
            path,
            local,
            vis,
            cfg,
        });
    }

    fn use_tree(&mut self, n: TsNode, prefix: &[String], how: (Vis, bool), at: At) -> bool {
        let (vis, cfg) = how;
        let full = |n: TsNode| -> Option<Vec<String>> {
            let mut p = prefix.to_vec();
            simple_path(n, at, &mut p)?;
            Some(p)
        };
        match n.kind() {
            "scoped_use_list" => {
                let Some(p) = field(n, "path").map_or(Some(prefix.to_vec()), full) else {
                    return false;
                };
                field(n, "list").is_some_and(|l| self.use_tree(l, &p, how, at))
            }
            "use_list" => {
                // Each entry counts, also after one that is not readable.
                let mut ok = true;
                for c in named(n) {
                    ok &= self.use_tree(c, prefix, how, at);
                }
                ok
            }
            "use_wildcard" => {
                let Some(p) = named(n).first().map_or(Some(prefix.to_vec()), |x| full(*x)) else {
                    return false;
                };
                self.add_use(&p, "*", vis, cfg, at);
                true
            }
            _ => {
                let (whole, alias) = match n.kind() {
                    "use_as_clause" => (field(n, "path"), field(n, "alias")),
                    _ => (Some(n), None),
                };
                let Some(mut p) = whole.and_then(full) else {
                    return false;
                };
                if p.len() > 1 && p.last().map(String::as_str) == Some("self") {
                    p.pop();
                }
                let last = p.last().cloned().unwrap_or_default();
                let local = alias.map_or(last, |a| text(a, at).to_string());
                self.add_use(&p, &local, vis, cfg, at);
                true
            }
        }
    }

    fn macro_def(&mut self, n: TsNode, name: &str, at: At) {
        let (mut words, mut calls, mut plain) = (0, Calls::default(), true);
        calls.names = self.outline.as_ref().map(|_| BTreeSet::new());
        let mut items = true;
        let rules: Vec<TsNode> = named(n)
            .into_iter()
            .filter(|c| c.kind() == "macro_rule")
            .collect();
        if let ([rule], Some(o)) = (&rules[..], &mut self.outline) {
            let parts = (field(*rule, "left"), field(*rule, "right"));
            if let (Some(left), Some(right)) = parts {
                if inside(text(left, at)).trim().is_empty() {
                    let body = inside(text(right, at)).to_string();
                    o.fixed.insert(name.to_string(), body);
                }
            }
        }
        for rule in rules {
            if let Some(l) = field(rule, "left") {
                plain &= plain_arguments(l, at);
                items &= item_arguments(l, at) == Some(true);
            }
            if let Some(r) = field(rule, "right") {
                words |= scan_tokens(r, at, &mut calls, false);
            }
        }
        let mut list = |c: BTreeSet<String>| c.iter().map(|c| self.names.get(c)).collect();
        let names = list(calls.names.unwrap_or_default());
        let heads = list(calls.heads);
        let inner = list(calls.inner.into_iter().collect());
        let calls = list(calls.outer.into_iter().collect());
        if let Some(o) = &mut self.outline {
            o.item_macros.push((name.to_string(), items));
        }
        let name = self.names.get(name);
        self.d.macros.push(MacroDecl {
            name,
            scope: at.scope,
            words,
            plain,
            calls,
            inner,
            names,
            heads,
        });
    }

    /// The path of a macro call and what its arguments can declare.
    fn macro_use(&mut self, n: TsNode, at: At) -> MacroUse {
        let mut path = Vec::new();
        let ok = field(n, "macro").and_then(|m| simple_path(m, at, &mut path));
        if ok.is_none() {
            path = vec!["?".to_string()];
        }
        let mut calls = Calls {
            names: self.outline.as_ref().map(|_| BTreeSet::new()),
            ..Calls::default()
        };
        let words = token_tree(n).map_or(0, |t| scan_tokens(t, at, &mut calls, true));
        let names = calls.names.unwrap_or_default();
        // The macro can put an argument at any place.
        calls.outer.append(&mut calls.inner);
        calls.outer.sort();
        calls.outer.dedup();
        MacroUse {
            path: path.iter().map(|s| self.sym(s, at)).collect(),
            words,
            calls: calls.outer.iter().map(|s| self.sym(s, at)).collect(),
            names: names.iter().map(|s| self.sym(s, at)).collect(),
        }
    }

    fn item_macro(&mut self, n: TsNode, at: At) {
        let used = self.macro_use(n, at);
        self.d.scopes[at.scope as usize].macros.push(used);
        if self.outline.is_some() {
            self.wrapped_items(n, at);
            return;
        }
        if at.rewritten {
            return;
        }
        if !at.in_macro {
            self.source = self.enclosing(n.start_byte());
        }
        let e = self.macro_call(n, At { body: true, ..at });
        let e = self.add_expr(e);
        self.free_body(vec![e], at);
    }

    /// Reads the arguments of the last item macro of the scope as items. When
    /// they are none, the call stays as it is.
    fn wrapped_items(&mut self, n: TsNode, at: At) {
        let call = self.d.scopes[at.scope as usize].macros.len() as u32 - 1;
        let Some(tree) = token_tree(n) else { return };
        let name = field(n, "macro").map_or("", |m| text(m, at));
        let arguments = inside(text(tree, at));
        let mut fixed = String::new();
        if name == "include" && arguments.contains("env!(\"OUT_DIR\")") {
            let file = arguments.rsplit('"').nth(1).unwrap_or("");
            let key = format!("{GENERATED}{}", file.trim_start_matches('/'));
            let text = self.outline.as_ref().and_then(|o| o.fixed.get(&key));
            let Some(text) = text else { return };
            fixed.clone_from(text);
        } else if arguments.trim().is_empty() {
            let Some(o) = &mut self.outline else { return };
            match o.fixed.get(name) {
                Some(body) => fixed.clone_from(body),
                None => {
                    o.unknown.insert(name.to_string());
                    return;
                }
            }
        }
        let is_fixed = !fixed.is_empty();
        // `cfg_if! { if #[cfg(..)] { items } else { items } }`.
        let branches = name.ends_with("cfg_if");
        let parts: Vec<&str> = if is_fixed {
            vec![&fixed]
        } else if branches {
            let mut parts = named(tree);
            parts.retain(|c| c.kind() == "token_tree" && text(*c, at).starts_with('{'));
            parts.into_iter().map(|p| inside(text(p, at))).collect()
        } else {
            vec![inside(text(tree, at))]
        };
        let mut all = Vec::new();
        for inner in parts {
            let Some((parsed, levels)) = parse_inner(self.parser, inner, at) else {
                return;
            };
            if parsed.root_node().has_error() {
                return;
            }
            all.push((inner, parsed, levels));
        }
        let inner = self.new_scope(Some(at.scope), false, true);
        for (src, parsed, levels) in &all {
            let inside = At {
                levels: *levels,
                src,
                row: 0,
                scope: inner,
                in_macro: true,
                ..at
            };
            self.items(parsed.root_node(), inside);
        }
        if let Some(o) = &mut self.outline {
            o.wrapped.push(Wrapped {
                scope: at.scope,
                call,
                inner,
                sure: is_fixed,
            });
        }
    }

    // Types and paths.

    fn add_ty(&mut self, t: TyExpr, at: At) -> TyId {
        let types = if at.body {
            &mut self.b.types
        } else {
            &mut self.d.types
        };
        types.push(t);
        types.len() as u32 - 1
    }

    fn opt_ty(&mut self, n: Option<TsNode>, at: At) -> TyId {
        match n {
            Some(n) => self.ty(n, at),
            None => self.add_ty(TyExpr::Other, at),
        }
    }

    fn ty(&mut self, n: TsNode, at: At) -> TyId {
        let t = match n.kind() {
            "primitive_type" => TyExpr::Path(vec![Seg {
                name: self.sym(text(n, at), at),
                args: Vec::new(),
            }]),
            "type_identifier"
            | "scoped_type_identifier"
            | "generic_type"
            | "identifier"
            | "self"
            | "scoped_identifier" => match self.path(n, at) {
                Some(p) => {
                    self.note_typed(n, at);
                    if text(n, at) == "_" {
                        TyExpr::Infer
                    } else {
                        TyExpr::Path(p)
                    }
                }
                None => TyExpr::Other,
            },
            "reference_type" => {
                let inner = self.opt_ty(field(n, "type"), at);
                TyExpr::Ref(has_child(n, "mutable_specifier"), inner)
            }
            "pointer_type" => TyExpr::Ptr,
            "never_type" => TyExpr::Never,
            "unit_type" => TyExpr::Tuple(Vec::new()),
            "tuple_type" => TyExpr::Tuple(named(n).into_iter().map(|k| self.ty(k, at)).collect()),
            "array_type" => {
                let inner = self.opt_ty(field(n, "element"), at);
                if field(n, "length").is_some() {
                    TyExpr::Array(inner)
                } else {
                    TyExpr::Slice(inner)
                }
            }
            "parenthesized_type" => match named(n).first() {
                Some(k) => return self.ty(*k, at),
                None => TyExpr::Other,
            },
            _ => TyExpr::Other,
        };
        self.add_ty(t, at)
    }

    /// Notes a single name in a type position. No trait can stand there, from
    /// edition 2021 on.
    fn note_typed(&mut self, n: TsNode, at: At) {
        let head = if n.kind() == "generic_type" {
            field(n, "type")
        } else {
            Some(n)
        };
        if let Some(h) = head.filter(|h| h.kind() == "type_identifier" && !at.in_macro) {
            let name = text(h, at);
            if !self.generics.iter().any(|g| g == name) {
                self.typed.insert((at.scope, name.to_string()));
            }
        }
    }

    /// Notes `Kind` of a value `Kind::Variant(..)`. No trait has a variant.
    fn note_owner(&mut self, n: Option<TsNode>, at: At) {
        let head = n.and_then(|n| field(n, "path"));
        if let Some(h) = head.filter(|h| h.kind() == "identifier" && !at.in_macro) {
            self.typed.insert((at.scope, text(h, at).to_string()));
        }
    }

    /// The segments of a path with their type arguments. `None` for a path
    /// that starts with `<T as Tr>`.
    fn path(&mut self, n: TsNode, at: At) -> Option<Vec<Seg>> {
        let mut out = Vec::new();
        self.path_into(n, at, &mut out)?;
        Some(out)
    }

    fn path_into(&mut self, n: TsNode, at: At, out: &mut Vec<Seg>) -> Option<()> {
        match n.kind() {
            "scoped_identifier" | "scoped_type_identifier" => {
                match field(n, "path") {
                    Some(p) => self.path_into(p, at, out)?,
                    None => out.push(Seg {
                        name: self.sym("", at),
                        args: Vec::new(),
                    }),
                }
                let name = text(field(n, "name")?, at);
                out.push(Seg {
                    name: self.sym(name, at),
                    args: Vec::new(),
                });
            }
            "generic_type" | "generic_type_with_turbofish" | "generic_function" => {
                let head = field(n, "type").or_else(|| field(n, "function"))?;
                self.path_into(head, at, out)?;
                let args = self.type_args(n, at);
                out.last_mut()?.args = args;
            }
            "type_identifier" | "identifier" | "self" | "super" | "crate" | "primitive_type"
            | "metavariable" => out.push(Seg {
                name: self.sym(text(n, at), at),
                args: Vec::new(),
            }),
            _ => return None,
        }
        Some(())
    }

    fn type_args(&mut self, n: TsNode, at: At) -> Vec<TyId> {
        field(n, "type_arguments")
            .map(named)
            .unwrap_or_default()
            .into_iter()
            .filter(|k| !matches!(k.kind(), "lifetime" | "type_binding"))
            .map(|k| self.ty(k, at))
            .collect()
    }

    // Patterns.

    fn add_pat(&mut self, p: Pat) -> PatId {
        self.b.pats.push(p);
        self.b.pats.len() as u32 - 1
    }

    fn opt_pat(&mut self, n: Option<TsNode>, at: At) -> PatId {
        match n {
            Some(n) => self.pat(n, at),
            None => self.add_pat(Pat::Other),
        }
    }

    fn pats(&mut self, list: &[TsNode], at: At) -> Vec<PatId> {
        list.iter().map(|k| self.pat(*k, at)).collect()
    }

    fn pat(&mut self, n: TsNode, at: At) -> PatId {
        let kids = pattern_children(n);
        let p = match n.kind() {
            "identifier" => Pat::Bind(self.sym(text(n, at), at)),
            "remaining_field_pattern" => Pat::Rest,
            "mut_pattern" | "match_pattern" | "parenthesized_pattern" => {
                match kids.iter().find(|k| k.kind() != "mutable_specifier") {
                    Some(k) => return self.pat(*k, at),
                    None => Pat::Other,
                }
            }
            "ref_pattern" => match kids.last() {
                Some(k) => {
                    let inner = if k.kind() == "mut_pattern" {
                        pattern_children(*k).last().copied()
                    } else {
                        Some(*k)
                    };
                    let is_mut = k.kind() == "mut_pattern" || has_child(n, "mutable_specifier");
                    match inner.filter(|i| i.kind() == "identifier") {
                        Some(i) => Pat::BindRef(is_mut, self.sym(text(i, at), at)),
                        None => Pat::Other,
                    }
                }
                None => Pat::Other,
            },
            "reference_pattern" => Pat::Ref(self.opt_pat(kids.last().copied(), at)),
            "captured_pattern" => {
                let name = self.opt_pat(kids.first().copied(), at);
                let inner = self.opt_pat(kids.get(1).copied(), at);
                Pat::At(name, inner)
            }
            "or_pattern" => Pat::Or(self.pats(&kids, at)),
            "tuple_pattern" => Pat::Tuple(self.pats(&kids, at)),
            "slice_pattern" => Pat::Slice(self.pats(&kids, at)),
            "tuple_struct_pattern" => {
                let ty = field(n, "type");
                let rest: Vec<TsNode> = kids
                    .into_iter()
                    .filter(|k| Some(k.id()) != ty.map(|t| t.id()))
                    .collect();
                let inner = self.pats(&rest, at);
                let path = ty.and_then(|t| self.path(t, at)).unwrap_or_default();
                self.note_owner(ty, at);
                Pat::TupleStruct(path, inner)
            }
            "struct_pattern" => {
                let path = field(n, "type")
                    .and_then(|t| self.path(t, at))
                    .unwrap_or_default();
                let mut fields = Vec::new();
                for k in kids.iter().filter(|k| k.kind() == "field_pattern") {
                    let Some(name) = field(*k, "name") else {
                        continue;
                    };
                    let sym = self.sym(text(name, at), at);
                    let inner = match field(*k, "pattern") {
                        Some(p) => self.pat(p, at),
                        None if text(*k, at).trim_start().starts_with("ref ") => {
                            self.add_pat(Pat::BindRef(has_child(*k, "mutable_specifier"), sym))
                        }
                        None => self.add_pat(Pat::Bind(sym)),
                    };
                    fields.push((sym, inner));
                }
                Pat::Struct(path, fields)
            }
            _ => Pat::Other,
        };
        self.add_pat(p)
    }

    // Expressions.

    fn add_expr(&mut self, e: Expr) -> ExprId {
        self.b.exprs.push(e);
        self.b.exprs.len() as u32 - 1
    }

    fn opt_expr(&mut self, n: Option<TsNode>, at: At) -> ExprId {
        match n {
            Some(n) => self.expr(n, at),
            None => self.add_expr(Expr::Other(Vec::new())),
        }
    }

    fn exprs(&mut self, list: Vec<TsNode>, at: At) -> Vec<ExprId> {
        list.into_iter()
            .filter(|k| !matches!(k.kind(), "attribute_item" | "label" | "mutable_specifier"))
            .map(|k| self.expr(k, at))
            .collect()
    }

    fn lit(&mut self, name: &str, at: At) -> Expr {
        Expr::Lit(self.sym(name, at))
    }

    fn expr(&mut self, n: TsNode, at: At) -> ExprId {
        let e = self.expr_of(n, at);
        self.add_expr(e)
    }

    fn expr_of(&mut self, n: TsNode, at: At) -> Expr {
        let kids = named(n);
        match n.kind() {
            "identifier" | "self" | "scoped_identifier" => match self.path(n, at) {
                Some(p) => Expr::Path(p),
                None => Expr::Other(Vec::new()),
            },
            "generic_function"
                if field(n, "function").map(|f| f.kind()) != Some("field_expression") =>
            {
                match self.path(n, at) {
                    Some(p) => Expr::Path(p),
                    None => Expr::Other(Vec::new()),
                }
            }
            "string_literal" | "raw_string_literal" => {
                let t = text(n, at);
                let name = match t.as_bytes().first() {
                    Some(b'b') => "&bytes",
                    Some(b'c') => "&cstr",
                    _ => "&str",
                };
                self.lit(name, at)
            }
            "char_literal" => {
                let byte = text(n, at).starts_with('b');
                self.lit(if byte { "u8" } else { "char" }, at)
            }
            "boolean_literal" => self.lit("bool", at),
            "integer_literal" | "float_literal" => {
                let t = text(n, at);
                let kind = [
                    "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64", "i128",
                    "isize", "f32", "f64",
                ]
                .into_iter()
                .find(|k| t.ends_with(k) && !t.starts_with("0x"));
                let rest = if n.kind() == "float_literal" {
                    "{float}"
                } else {
                    "{int}"
                };
                self.lit(kind.unwrap_or(rest), at)
            }
            "parenthesized_expression" | "const_block" => {
                match kids.iter().rfind(|k| k.kind() != "attribute_item") {
                    Some(k) => self.expr_of(*k, at),
                    None => Expr::Other(Vec::new()),
                }
            }
            "unsafe_block" => match kids.last() {
                Some(k) => self.expr_of(*k, at),
                None => Expr::Other(Vec::new()),
            },
            // A `break 'label value` can give the value of such a block.
            "block" if has_child(n, "label") => {
                let b = self.block(n, at);
                let b = self.add_expr(b);
                Expr::Other(vec![b])
            }
            "block" => self.block(n, at),
            "reference_expression" => {
                let v = self.opt_expr(field(n, "value"), at);
                if text(n, at)[1..].trim_start().starts_with("raw ") {
                    Expr::Other(vec![v])
                } else {
                    Expr::Ref(has_child(n, "mutable_specifier"), v)
                }
            }
            "unary_expression" => {
                let v = self.opt_expr(kids.last().copied(), at);
                if text(n, at).starts_with('*') {
                    Expr::Deref(v)
                } else {
                    Expr::Neg(v)
                }
            }
            "binary_expression" => {
                let l = self.opt_expr(field(n, "left"), at);
                let r = self.opt_expr(field(n, "right"), at);
                let op = field(n, "operator").map_or("", |o| text(o, at));
                if matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||") {
                    Expr::Test(l, r)
                } else {
                    Expr::Arith(l, r)
                }
            }
            "let_chain" => {
                let mut parts = self.exprs(kids, at);
                match (parts.pop(), parts.is_empty()) {
                    (Some(last), false) => {
                        let first = parts.remove(0);
                        let rest = parts
                            .into_iter()
                            .fold(first, |a, b| self.add_expr(Expr::Test(a, b)));
                        Expr::Test(rest, last)
                    }
                    (last, _) => Expr::Other(last.into_iter().collect()),
                }
            }
            "let_condition" => {
                let v = self.opt_expr(field(n, "value"), at);
                let p = self.opt_pat(field(n, "pattern"), at);
                Expr::Let(p, v)
            }
            "assignment_expression" | "compound_assignment_expr" => {
                let r = self.opt_expr(field(n, "right"), at);
                let l = self.opt_expr(field(n, "left"), at);
                Expr::Assign(l, r)
            }
            "type_cast_expression" => {
                let v = self.opt_expr(field(n, "value"), at);
                Expr::Cast(v, self.opt_ty(field(n, "type"), at))
            }
            "tuple_expression" => Expr::Tuple(self.exprs(kids, at)),
            "unit_expression" => Expr::Tuple(Vec::new()),
            "array_expression" => self.array(n, false, at),
            "range_expression" => Expr::Range(self.exprs(kids, at)),
            "return_expression" | "break_expression" | "continue_expression" => {
                Expr::Jump(self.exprs(kids, at))
            }
            "if_expression" => {
                let c = self.opt_expr(field(n, "condition"), at);
                let a = self.opt_expr(field(n, "consequence"), at);
                let b = field(n, "alternative").and_then(|e| named(e).last().copied());
                let b = b.map(|b| self.expr(b, at));
                Expr::If(c, a, b)
            }
            "match_expression" => {
                let v = self.opt_expr(field(n, "value"), at);
                let mut arms = Vec::new();
                for a in field(n, "body").map(named).unwrap_or_default() {
                    if a.kind() != "match_arm" {
                        continue;
                    }
                    let whole = field(a, "pattern");
                    let pat = whole.and_then(|p| p.child(0));
                    let pat = self.opt_pat(pat, at);
                    let guard = whole.and_then(|p| field(p, "condition"));
                    let guard = guard.map(|g| self.expr(g, at));
                    let body = self.opt_expr(field(a, "value"), at);
                    arms.push(Arm { pat, guard, body });
                }
                Expr::Match(v, arms)
            }
            "while_expression" => {
                let c = self.opt_expr(field(n, "condition"), at);
                Expr::While(c, self.opt_expr(field(n, "body"), at))
            }
            "loop_expression" => {
                let b = self.opt_expr(field(n, "body"), at);
                if text(n, at).contains("break") {
                    Expr::Other(vec![b])
                } else {
                    Expr::Loop(b)
                }
            }
            "for_expression" => {
                let v = self.opt_expr(field(n, "value"), at);
                let p = self.opt_pat(field(n, "pattern"), at);
                Expr::For(p, v, self.opt_expr(field(n, "body"), at))
            }
            "closure_expression" => {
                let mut params = Vec::new();
                for p in field(n, "parameters")
                    .map(pattern_children)
                    .unwrap_or_default()
                {
                    params.push(if p.kind() == "parameter" {
                        let pat = self.opt_pat(field(p, "pattern"), at);
                        (pat, field(p, "type").map(|t| self.ty(t, at)))
                    } else {
                        (self.pat(p, at), None)
                    });
                }
                Expr::Closure(params, self.opt_expr(field(n, "body"), at))
            }
            "try_expression" => Expr::Try(self.opt_expr(kids.first().copied(), at)),
            "await_expression" => Expr::Await(self.opt_expr(kids.first().copied(), at)),
            "field_expression" => {
                let v = self.opt_expr(field(n, "value"), at);
                let name = field(n, "field").map_or("", |f| text(f, at));
                Expr::Field(v, self.sym(name, at))
            }
            "index_expression" => {
                let a = self.opt_expr(kids.first().copied(), at);
                Expr::Index(a, self.opt_expr(kids.get(1).copied(), at))
            }
            "struct_expression" => self.struct_lit(n, at),
            "call_expression" => self.call(n, at),
            "macro_invocation" => self.macro_call(n, at),
            _ => Expr::Other(self.exprs(kids, at)),
        }
    }

    fn array(&mut self, n: TsNode, is_vec: bool, at: At) -> Expr {
        let len = field(n, "length").map(|l| l.id());
        let (mut items, mut extra) = (Vec::new(), Vec::new());
        for k in named(n) {
            if k.kind() == "attribute_item" {
                continue;
            }
            let e = self.expr(k, at);
            if Some(k.id()) == len {
                extra.push(e);
            } else {
                items.push(e);
            }
        }
        if let (Some(first), false) = (items.first().copied(), extra.is_empty()) {
            // The length gets a visit, but it is no element.
            let block = vec![Stmt::Expr(extra[0], true), Stmt::Expr(first, false)];
            items = vec![self.add_expr(Expr::Block(None, Vec::new(), block))];
        }
        if is_vec {
            Expr::Vec(items)
        } else {
            Expr::Array(items)
        }
    }

    fn struct_lit(&mut self, n: TsNode, at: At) -> Expr {
        let name = field(n, "name");
        let path = name.and_then(|x| self.path(x, at)).unwrap_or_default();
        if let Some(x) = name {
            self.note_typed(x, at);
            self.note_owner(name, at);
        }
        let (mut fields, mut base) = (Vec::new(), None);
        for k in field(n, "body").map(named).unwrap_or_default() {
            match k.kind() {
                "field_initializer" => {
                    let f = field(k, "field").or_else(|| field(k, "name"));
                    let f = f.map_or("", |f| text(f, at));
                    let v = self.opt_expr(field(k, "value"), at);
                    fields.push((self.sym(f, at), v));
                }
                "shorthand_field_initializer" => {
                    let name = named(k).into_iter().rfind(|x| x.kind() == "identifier");
                    if let Some(name) = name {
                        let v = self.expr(name, at);
                        fields.push((self.sym(text(name, at), at), v));
                    }
                }
                "base_field_initializer" => {
                    base = named(k).last().map(|b| self.expr(*b, at));
                }
                _ => {}
            }
        }
        Expr::Struct(path, fields, base)
    }

    fn call(&mut self, n: TsNode, at: At) -> Expr {
        let args = field(n, "arguments").map(named).unwrap_or_default();
        let Some(f) = field(n, "function") else {
            return Expr::Other(self.exprs(args, at));
        };
        let (head, written) = if f.kind() == "generic_function" {
            (field(f, "function").unwrap_or(f), Some(f))
        } else {
            (f, None)
        };
        let line = |x: TsNode| at.row + x.start_position().row as u32 + 1;
        if head.kind() == "field_expression" {
            let recv = self.opt_expr(field(head, "value"), at);
            let name = field(head, "field").unwrap_or(head);
            let sym = self.sym(text(name, at), at);
            let generics = written.map(|w| self.type_args(w, at)).unwrap_or_default();
            let args = self.exprs(args, at);
            return Expr::Method(recv, sym, generics, args, line(name));
        }
        let name = field(head, "name").unwrap_or(head);
        let callee = self.expr(f, at);
        let args = self.exprs(args, at);
        Expr::Call(callee, args, line(name))
    }

    fn block(&mut self, n: TsNode, outer: At) -> Expr {
        let kids = named(n);
        let has_items = kids.iter().any(|k| {
            (k.kind().ends_with("_item") && k.kind() != "attribute_item")
                || matches!(
                    k.kind(),
                    "use_declaration" | "extern_crate_declaration" | "macro_definition"
                )
        });
        let mut at = outer;
        let mut scope = None;
        if has_items {
            let id = self.new_scope(Some(outer.scope), true, false);
            scope = Some(id);
            at.scope = id;
        }
        let (mut stmts, mut macros) = (Vec::new(), Vec::new());
        let mut attrs = Attrs::default();
        let last = kids.last().map(|k| k.id());
        for k in kids {
            match k.kind() {
                "attribute_item" => {
                    attrs.read(text(k, at));
                    continue;
                }
                "label" | "inner_attribute_item" => continue,
                "let_declaration" => {
                    let written = field(k, "type").map(|t| self.ty(t, at));
                    let value = field(k, "value").map(|v| self.expr(v, at));
                    let other = field(k, "alternative").map(|v| self.expr(v, at));
                    let pat = self.opt_pat(field(k, "pattern"), at);
                    // Another `let` of the name can be the one that counts.
                    let written = if attrs.cfg {
                        Some(self.add_ty(TyExpr::Other, at))
                    } else {
                        written
                    };
                    stmts.push(Stmt::Let(pat, written, value, other));
                }
                "expression_statement" | "macro_invocation" => {
                    let inner = if k.kind() == "macro_invocation" {
                        Some(k)
                    } else {
                        named(k).first().copied()
                    };
                    let Some(inner) = inner else { continue };
                    let ends = has_child(k, ";");
                    if inner.kind() == "macro_invocation" && (ends || Some(k.id()) != last) {
                        let used = self.macro_use(inner, at);
                        macros.push(used);
                    }
                    self.statement(inner, ends, attrs.cfg, &mut stmts, at);
                }
                _ => {
                    let own = attrs.clone();
                    if !self.item(k, &own, at) {
                        self.statement(k, false, attrs.cfg, &mut stmts, at);
                    }
                }
            }
            attrs = Attrs::default();
        }
        Expr::Block(scope, macros, stmts)
    }

    fn statement(&mut self, n: TsNode, ends: bool, cfg: bool, out: &mut Vec<Stmt>, at: At) {
        let mut e = self.expr(n, at);
        if cfg {
            e = self.add_expr(Expr::Other(vec![e]));
        }
        out.push(Stmt::Expr(e, ends));
    }

    /// A macro call with its arguments as expressions.
    fn macro_call(&mut self, n: TsNode, at: At) -> Expr {
        let used = self.macro_use(n, at);
        let name = field(n, "macro").map_or("", |m| text(m, at));
        let name = name.rsplit("::").next().unwrap_or("").trim();
        let args = token_tree(n).and_then(|t| self.macro_args(t, name, at));
        match args {
            Some(MacroArgs::Vec(items)) => items,
            Some(MacroArgs::List(args)) => Expr::Macro(used, args),
            None => Expr::Macro(used, Vec::new()),
        }
    }

    /// Parses the argument tokens alone. Gives `None` for tokens that are
    /// no argument list, and for a list with no call.
    fn macro_args(&mut self, tree: TsNode, name: &str, at: At) -> Option<MacroArgs> {
        let whole = text(tree, at);
        let is_vec = name == "vec";
        if !whole.starts_with('(') && !is_vec {
            return None;
        }
        let mut inner = whole.get(1..whole.len().checked_sub(1)?)?;
        if matches!(name, "matches" | "assert_matches" | "debug_assert_matches") {
            // The second argument is a pattern.
            let mut walk = tree.walk();
            let comma = tree.children(&mut walk).find(|c| c.kind() == ",")?;
            inner = at.src.get(tree.start_byte() + 1..comma.start_byte())?;
        }
        if !inner.contains('(') && !is_vec {
            return None;
        }
        let copy = if is_vec {
            format!("fn f(){{[{inner}]}}")
        } else {
            format!("fn f(){{m({inner})}}")
        };
        let (parsed, levels) = parse_inner(self.parser, &copy, at)?;
        let root = parsed.root_node();
        if root.has_error() {
            return None;
        }
        let inside = At {
            src: &copy,
            levels,
            row: at.row + tree.start_position().row as u32,
            in_macro: true,
            ..at
        };
        let body = root.named_child(0).and_then(|f| field(f, "body"))?;
        let mut call = named(body).into_iter().next()?;
        if call.kind() == "expression_statement" {
            call = named(call).into_iter().next()?;
        }
        if is_vec {
            return Some(MacroArgs::Vec(self.array(call, true, inside)));
        }
        let list = field(call, "arguments")?;
        let mut out = Vec::new();
        for a in named(list) {
            // `name = value` in a format macro.
            let a = if a.kind() == "assignment_expression" {
                field(a, "right").unwrap_or(a)
            } else {
                a
            };
            if a.kind() != "attribute_item" {
                out.push(self.expr(a, inside));
            }
        }
        Some(MacroArgs::List(out))
    }
}

/// The arguments of one macro call.
enum MacroArgs {
    /// The whole value of a `vec![..]`.
    Vec(Expr),
    List(Vec<ExprId>),
}

fn token_tree(n: TsNode) -> Option<TsNode> {
    let mut walk = n.walk();
    let found = n
        .named_children(&mut walk)
        .find(|c| c.kind() == "token_tree");
    found
}

/// True when each argument of a macro rule is a whole expression, type,
/// pattern or name. Such an argument cannot declare an item.
fn plain_arguments(n: TsNode, at: At) -> bool {
    named(n).into_iter().all(|k| match k.kind() {
        "token_binding_pattern" => matches!(
            field(k, "type").map(|t| text(t, at)),
            Some(
                "expr"
                    | "expr_2021"
                    | "ident"
                    | "literal"
                    | "ty"
                    | "block"
                    | "pat"
                    | "pat_param"
                    | "lifetime"
            )
        ),
        _ => plain_arguments(k, at),
    })
}

/// The text of a token tree without its brackets.
fn inside(whole: &str) -> &str {
    whole.get(1..whole.len().saturating_sub(1)).unwrap_or("")
}

/// Whether the arguments of a macro rule are whole items, which no macro can
/// change. `None` when the rule takes no argument.
fn item_arguments(n: TsNode, at: At) -> Option<bool> {
    let mut out = None;
    for k in named(n) {
        let one = match k.kind() {
            "token_binding_pattern" => match field(k, "type").map(|t| text(t, at)) {
                Some("item") => Some(true),
                Some("meta") => None,
                _ => Some(false),
            },
            _ => item_arguments(k, at),
        };
        out = match (out, one) {
            (Some(a), Some(b)) => Some(a && b),
            (a, b) => a.or(b),
        };
    }
    out
}

/// Adds the names of a path without generic arguments.
fn simple_path(n: TsNode, at: At, out: &mut Vec<String>) -> Option<()> {
    match n.kind() {
        "scoped_identifier" => {
            match field(n, "path") {
                Some(p) => simple_path(p, at, out)?,
                None => out.push(String::new()),
            }
            out.push(text(field(n, "name")?, at).to_string());
        }
        "identifier" | "self" | "super" | "crate" | "metavariable" | "type_identifier" => {
            out.push(text(n, at).to_string());
        }
        _ => return None,
    }
    Some(())
}

#[cfg(test)]
#[path = "rust_facts_tests.rs"]
mod tests;
