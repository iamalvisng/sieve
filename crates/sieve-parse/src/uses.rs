use std::collections::HashSet;
use std::path::Path;

use tree_sitter::{Language, Node, Parser};

type Scope = (usize, usize);

const FILE_SCOPE: Scope = (usize::MAX, usize::MAX);
const DECL_WORDS: [&str; 5] = [
    "declaration",
    "definition",
    "declarator",
    "signature",
    "spec",
];
const DECL_KINDS: [&str; 20] = [
    "class",
    "function_expression",
    "generator_function",
    "required_parameter",
    "optional_parameter",
    "type_parameter",
    "enum_variant",
    "const_parameter",
    "formal_parameter",
    "parameter",
    "local_function_statement",
    "default_parameter",
    "typed_default_parameter",
    "method_elem",
    "type_alias",
    "enum_constant",
    "enum_assignment",
    "internal_module",
    "module",
    "associated_type",
];
const FUNC_KINDS: [&str; 10] = [
    "function_item",
    "closure_expression",
    "function_declaration",
    "function_expression",
    "arrow_function",
    "method_definition",
    "generator_function",
    "generator_function_declaration",
    "function_definition",
    "lambda",
];
const PATTERN_LISTS: [&str; 6] = [
    "closure_parameters",
    "lambda_parameters",
    "pattern_list",
    "match_pattern",
    "as_pattern_target",
    "typed_parameter",
];
const PARAM_LISTS: [&str; 2] = ["parameters", "formal_parameters"];
const LEFT_BINDERS: [&str; 4] = [
    "for_in_statement",
    "for_statement",
    "for_in_clause",
    "assignment",
];
const VALUE_FIELDS: [&str; 9] = [
    "type",
    "value",
    "right",
    "body",
    "arguments",
    "return_type",
    "condition",
    "function",
    "object",
];
const BINDING_DECLS: [&str; 5] = [
    "variable_declarator",
    "function_declaration",
    "generator_function_declaration",
    "function_item",
    "function_definition",
];
const LAZY_IMPORTS: [&[u8]; 3] = [b"require(", b"await import(", b"import("];
const SHORTHAND_PATTERN: &str = "shorthand_property_identifier_pattern";
const MAX_BINDING_DEPTH: usize = 8;
const MAX_LAZY_DEPTH: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pos {
    Bare,
    Call,
    Jsx,
    Macro,
    Member,
    MemberCall,
    Key,
    Type,
    MacroName,
    Scoped,
}

enum Outcome {
    Binds(Scope),
    Direct,
    Local(Vec<Scope>),
}

struct Ctx<'a> {
    source: &'a [u8],
    is_rust: bool,
    name_upper: bool,
}

#[derive(Default)]
struct Chain<'t> {
    nodes: Vec<Node<'t>>,
    fields: Vec<Option<&'static str>>,
}

impl<'t> Chain<'t> {
    fn load(&mut self, root: Node<'t>, leaf: Node<'t>) -> bool {
        self.nodes.clear();
        self.nodes.push(root);
        let mut node = root;
        while node != leaf {
            let Some(child) = node.child_with_descendant(leaf) else {
                return false;
            };
            self.nodes.push(child);
            node = child;
        }
        self.nodes.reverse();
        self.fields.clear();
        self.fields.resize(self.nodes.len(), None);
        true
    }

    fn leaf(&self) -> Node<'t> {
        self.nodes[0]
    }

    fn kind_at(&self, index: usize) -> &'static str {
        self.nodes.get(index).map_or("-", |n| n.kind())
    }

    fn field(&mut self, index: usize) -> &'static str {
        if let Some(Some(found)) = self.fields.get(index).copied() {
            return found;
        }
        let (Some(&node), Some(&parent)) = (self.nodes.get(index), self.nodes.get(index + 1))
        else {
            return "-";
        };
        let found = field_in(parent, node);
        if let Some(slot) = self.fields.get_mut(index) {
            *slot = Some(found);
        }
        found
    }

    fn functions_above(&self) -> impl Iterator<Item = Scope> + '_ {
        self.nodes
            .iter()
            .skip(1)
            .filter(|n| FUNC_KINDS.contains(&n.kind()))
            .map(|n| (n.start_byte(), n.end_byte()))
    }

    fn innermost(&self, skip: usize) -> Scope {
        self.functions_above().nth(skip).unwrap_or(FILE_SCOPE)
    }
}

fn field_in(parent: Node<'_>, node: Node<'_>) -> &'static str {
    let mut cursor = parent.walk();
    if cursor.goto_first_child() {
        loop {
            if cursor.node() == node {
                return cursor.field_name().unwrap_or("-");
            }
            if !cursor.goto_next_sibling() {
                break;
            }
        }
    }
    "-"
}

fn decl_parent(kind: &str) -> bool {
    DECL_WORDS.iter().any(|w| kind.contains(w))
        || kind.ends_with("_item")
        || DECL_KINDS.contains(&kind)
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn grammar_of(path: &str, source: &str) -> Option<(Language, bool)> {
    match sieve_core::lang::lang_for_path(Path::new(path)) {
        Some(lang) => match lang.grammar {
            "typescript" if crate::extract::is_js_with_jsx(path, source) => {
                Some((crate::comments::depth_language("tsx")?, false))
            }
            "typescript" | "tsx" | "python" => {
                Some((crate::comments::depth_language(lang.grammar)?, false))
            }
            _ => None,
        },
        None => {
            let generic = sieve_core::lang::generic_lang_of(path)?;
            if generic.name != "rust" {
                return None;
            }
            Some((crate::generic::language_for("rust")?, true))
        }
    }
}

fn lazy_import(chain: &Chain<'_>, source: &[u8]) -> bool {
    let leaf_end = chain.leaf().end_byte();
    for index in 1..=MAX_LAZY_DEPTH {
        let Some(parent) = chain.nodes.get(index) else {
            return false;
        };
        if parent.kind() == "variable_declarator" {
            return parent.child_by_field_name("value").is_some_and(|value| {
                leaf_end <= value.start_byte()
                    && source
                        .get(value.start_byte()..value.end_byte())
                        .is_some_and(|text| LAZY_IMPORTS.iter().any(|p| text.starts_with(p)))
            });
        }
    }
    false
}

fn is_binding(chain: &mut Chain<'_>, ctx: &Ctx<'_>) -> bool {
    if chain.leaf().kind() == SHORTHAND_PATTERN {
        return true;
    }
    if ctx.is_rust && ctx.name_upper {
        return false;
    }
    for index in 0..MAX_BINDING_DEPTH {
        let Some(&parent) = chain.nodes.get(index + 1) else {
            return false;
        };
        let field = chain.field(index);
        if let Some(answer) = binding_step(parent, parent.kind(), field) {
            return answer;
        }
    }
    false
}

fn binding_step(parent: Node<'_>, kind: &str, field: &str) -> Option<bool> {
    if matches!(kind, "tuple_struct_pattern" | "struct_pattern") && field == "type" {
        return Some(false);
    }
    match kind {
        "pair_pattern" => return (field == "key").then_some(false),
        "field_pattern" => {
            let renamed = field == "name" && parent.child_by_field_name("pattern").is_some();
            return renamed.then_some(false);
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            return (field != "left").then_some(false);
        }
        _ => {}
    }
    let binds = PARAM_LISTS.contains(&kind)
        || matches!(field, "pattern" | "parameter" | "alias")
        || (field == "parameters"
            && matches!(kind, "closure_expression" | "lambda" | "arrow_function"))
        || (field == "left" && LEFT_BINDERS.contains(&kind));
    if binds {
        return Some(true);
    }
    if VALUE_FIELDS.contains(&field) {
        return Some(false);
    }
    if kind.ends_with("_pattern") || PATTERN_LISTS.contains(&kind) {
        return None;
    }
    Some(field == "name" && decl_parent(kind))
}

fn is_member(kind: &str, field: &str) -> bool {
    matches!(
        (kind, field),
        ("member_expression", "property")
            | ("field_expression", "field")
            | ("attribute", "attribute")
    )
}

fn position(chain: &mut Chain<'_>, text: &str, at: usize, end: usize) -> Pos {
    let Some(&parent) = chain.nodes.get(1) else {
        return Pos::Bare;
    };
    let field = chain.field(0);
    let kind = parent.kind();
    let grand = chain.nodes.get(2).copied();
    if is_member(kind, field) {
        let grand_kind = grand.map_or("-", |g| g.kind());
        if matches!(
            grand_kind,
            "jsx_opening_element" | "jsx_self_closing_element"
        ) {
            return Pos::Jsx;
        }
        let callee = grand.is_some_and(|g| {
            matches!(g.kind(), "call_expression" | "call" | "generic_function")
                && g.child_by_field_name("function") == Some(parent)
        });
        return if callee { Pos::MemberCall } else { Pos::Member };
    }
    if kind == "keyword_argument" && field == "name" {
        return Pos::Key;
    }
    if kind == "jsx_attribute" {
        return Pos::Key;
    }
    let leaf_kind = chain.leaf().kind();
    if matches!(leaf_kind, "property_identifier" | "field_identifier") {
        return Pos::Key;
    }
    if matches!(kind, "jsx_opening_element" | "jsx_self_closing_element") {
        return Pos::Jsx;
    }
    if matches!(leaf_kind, "type_identifier" | "nested_type_identifier") {
        return Pos::Type;
    }
    if kind == "macro_invocation" && field == "macro" {
        return Pos::MacroName;
    }
    if kind == "token_tree" {
        let after = text
            .get(end..)
            .unwrap_or("")
            .trim_start_matches(|c: char| c.is_ascii_whitespace());
        let before = text
            .get(..at)
            .unwrap_or("")
            .trim_end_matches(|c: char| c.is_ascii_whitespace());
        if after.starts_with(':') && !after.starts_with("::") {
            return Pos::Key;
        }
        if before.ends_with('.') && !after.starts_with('(') {
            return Pos::Member;
        }
        return Pos::Macro;
    }
    if matches!(kind, "scoped_identifier" | "scoped_type_identifier") {
        return Pos::Scoped;
    }
    if matches!(
        kind,
        "call_expression" | "call" | "new_expression" | "generic_function"
    ) && matches!(field, "function" | "constructor")
    {
        return Pos::Call;
    }
    Pos::Bare
}

fn classify(
    chain: &mut Chain<'_>,
    ctx: &Ctx<'_>,
    text: &str,
    at: usize,
    end: usize,
) -> Option<Outcome> {
    let imported = chain.nodes.iter().skip(1).any(|n| {
        n.kind().contains("import")
            || matches!(n.kind(), "use_declaration" | "extern_crate_declaration")
    });
    if imported || lazy_import(chain, ctx.source) {
        return None;
    }
    let parent_kind = chain.kind_at(1);
    if parent_kind == "-" || parent_kind == "jsx_closing_element" {
        return None;
    }
    if chain.field(0) == "name" && decl_parent(parent_kind) {
        let own_function = usize::from(FUNC_KINDS.contains(&parent_kind));
        let binds = BINDING_DECLS.contains(&parent_kind)
            || matches!(parent_kind, "default_parameter" | "typed_default_parameter");
        return binds.then(|| Outcome::Binds(chain.innermost(own_function)));
    }
    if is_binding(chain, ctx) {
        return Some(Outcome::Binds(chain.innermost(0)));
    }
    match position(chain, text, at, end) {
        Pos::Key | Pos::MacroName | Pos::Member => None,
        Pos::Bare | Pos::Call | Pos::Jsx | Pos::Macro => Some(Outcome::Local(
            chain
                .functions_above()
                .chain(std::iter::once(FILE_SCOPE))
                .collect(),
        )),
        Pos::MemberCall | Pos::Type | Pos::Scoped => Some(Outcome::Direct),
    }
}

pub fn code_use_lines(path: &str, source: &str, name: &str, lines: &[u32]) -> Option<Vec<u32>> {
    let (language, is_rust) = grammar_of(path, source)?;
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    let tree = parser.parse(source, None)?;
    if name.is_empty() {
        return Some(Vec::new());
    }
    let root = tree.root_node();
    let ctx = Ctx {
        source: source.as_bytes(),
        is_rust,
        name_upper: name.chars().next().is_some_and(char::is_uppercase),
    };
    let mut chain = Chain::default();
    let mut found: Vec<u32> = Vec::new();
    let mut local: Vec<(u32, Vec<Scope>)> = Vec::new();
    let mut bound: HashSet<Scope> = HashSet::new();
    let mut wanted = lines.iter().copied().peekable();
    let mut offset = 0usize;
    for (index, text) in source.split('\n').enumerate() {
        let number = u32::try_from(index + 1).ok()?;
        while wanted.next_if(|&w| w < number).is_some() {}
        let Some(&next) = wanted.peek() else {
            break;
        };
        if next == number {
            while wanted.next_if_eq(&number).is_some() {}
            let bytes = text.as_bytes();
            for (at, _) in text.match_indices(name) {
                let end = at + name.len();
                let word_before = at
                    .checked_sub(1)
                    .and_then(|i| bytes.get(i))
                    .is_some_and(|&b| is_word(b));
                let word_after = bytes.get(end).is_some_and(|&b| is_word(b));
                if word_before || word_after {
                    continue;
                }
                let start = offset + at;
                let Some(leaf) = root.descendant_for_byte_range(start, offset + end) else {
                    continue;
                };
                let kind = leaf.kind();
                if leaf.start_byte() != start
                    || leaf.end_byte() != offset + end
                    || !(kind.ends_with("identifier") || kind == SHORTHAND_PATTERN)
                {
                    continue;
                }
                if !chain.load(root, leaf) {
                    continue;
                }
                match classify(&mut chain, &ctx, text, at, end) {
                    Some(Outcome::Binds(scope)) => {
                        bound.insert(scope);
                    }
                    Some(Outcome::Direct) => found.push(number),
                    Some(Outcome::Local(scopes)) => local.push((number, scopes)),
                    None => {}
                }
            }
        }
        offset += text.len() + 1;
    }
    found.extend(
        local
            .into_iter()
            .filter(|(_, scopes)| !scopes.iter().any(|s| bound.contains(s)))
            .map(|(line, _)| line),
    );
    found.sort_unstable();
    found.dedup();
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(path: &str, source: &str, name: &str) -> Vec<u32> {
        let count = u32::try_from(source.split('\n').count()).unwrap();
        let lines: Vec<u32> = (1..=count).collect();
        code_use_lines(path, source, name, &lines).unwrap()
    }

    fn rust(name: &str, stmt: &str) -> Vec<u32> {
        used("a.rs", &format!("fn f() {{\n{stmt}\n}}\n"), name)
    }

    fn ts(name: &str, stmt: &str) -> Vec<u32> {
        used("a.ts", &format!("function f() {{\n{stmt}\n}}\n"), name)
    }

    fn py(name: &str, stmt: &str) -> Vec<u32> {
        used("a.py", &format!("def f():\n    {stmt}\n"), name)
    }

    #[test]
    fn rust_uses_stay() {
        let cases = [
            ("name", "name(1);"),
            ("name", "x.name();"),
            ("name", "module::name();"),
            ("name", "name::<u8>();"),
            ("Name", "Name { a: 1 };"),
            ("name", "Type::name;"),
            ("Name", "let y: Name = z;"),
            ("Name", "let y: Vec<Name> = z;"),
            ("name", "map(name);"),
            ("name", "let f = name;"),
            ("name", "assert!(name(x));"),
            ("NAME", "match x { NAME => 1, _ => 2 };"),
            ("flush", "out.flush();"),
            ("new", "Vec::new();"),
            ("env", "std::env::var(\"a\");"),
            ("name", "m!(name(1));"),
        ];
        for (name, stmt) in cases {
            assert_eq!(rust(name, stmt), [2], "{stmt}");
        }
    }

    #[test]
    fn rust_non_uses_go() {
        let cases = [
            ("name", "// name(1)"),
            ("name", "/* name(1) */"),
            ("name", "let s = \"name(1)\";"),
            ("name", "let name = 1;"),
            ("name", "let (a, name) = x;"),
            ("name", "if let Some(name) = x {}"),
            ("name", "for name in xs {}"),
            ("name", "let g = |name| 1;"),
            ("name", "S { name: 1 };"),
            ("name", "x.name;"),
            ("name", "name!(1);"),
            ("name", "m!(name: 1);"),
            ("name", "m!(x.name);"),
            ("NAME", "const NAME: u8 = 1;"),
            ("name", "fn name() {}"),
            ("name", "fn g(name: u8) {}"),
        ];
        for (name, stmt) in cases {
            assert!(rust(name, stmt).is_empty(), "{stmt}");
        }
        assert!(used("a.rs", "use a::name;\n", "name").is_empty());
        assert!(used("a.rs", "use a::{b, name};\n", "name").is_empty());
    }

    #[test]
    fn rust_let_hides_later_uses_in_its_function_only() {
        let src = "fn f() {\n let name = 1;\n name(1);\n g(name);\n}\nfn h() {\n name(2);\n}\n";
        assert_eq!(used("a.rs", src, "name"), [7]);
    }

    #[test]
    fn rust_binding_after_the_use_hides_it() {
        let src = "fn f() {\n name(1);\n let name = 1;\n}\n";
        assert!(used("a.rs", src, "name").is_empty());
    }

    #[test]
    fn ts_uses_stay() {
        let cases = [
            ("name", "name(1);"),
            ("name", "x.name();"),
            ("Name", "new Name();"),
            ("Name", "let y: Name = z;"),
            ("Name", "let y: Name<T> = z;"),
            ("name", "map(name);"),
            ("name", "const f = name;"),
            ("name", "const t = typeof name;"),
            ("name", "const s = `a ${name} b`;"),
            ("flush", "out.flush();"),
        ];
        for (name, stmt) in cases {
            assert_eq!(ts(name, stmt), [2], "{stmt}");
        }
    }

    #[test]
    fn ts_non_uses_go() {
        let cases = [
            ("name", "// name(1)"),
            ("name", "/* name(1) */"),
            ("name", "const s = \"name(1)\";"),
            ("name", "const s = `name`;"),
            ("name", "const name = 1;"),
            ("name", "const { name } = x;"),
            ("name", "const { name } = require(\"x\");"),
            ("name", "for (const name of xs) {}"),
            ("name", "const o = { name: 1 };"),
            ("name", "x.name;"),
            ("name", "const g = (name) => 1;"),
            ("name", "function name() {}"),
            ("Name", "class Name {}"),
            ("method", "list.map(obj.method);"),
            ("name", "const h = ({ name = 1 }) => name(2);"),
        ];
        for (name, stmt) in cases {
            assert!(ts(name, stmt).is_empty(), "{stmt}");
        }
        assert!(used("a.ts", "import { name } from \"x\";\n", "name").is_empty());
        assert!(used("a.ts", "import name from \"x\";\n", "name").is_empty());
        assert!(used("a.ts", "function g(name) {}\n", "name").is_empty());
    }

    #[test]
    fn ts_local_binding_hides_later_uses_in_its_function_only() {
        let src =
            "function f() {\n const name = 1;\n name(1);\n g(name);\n}\nfunction h() {\n name(2);\n}\n";
        assert_eq!(used("a.ts", src, "name"), [7]);
    }

    #[test]
    fn ts_shorthand_parameter_binds_its_function() {
        let src = "function C({ name }) {\n name(1);\n}\nfunction D() {\n name(2);\n}\n";
        assert_eq!(used("a.ts", src, "name"), [5]);
    }

    #[test]
    fn ts_shorthand_declaration_binds_its_function() {
        let src = "function F() {\n const { name } = props;\n name(1);\n}\nfunction G() {\n name(2);\n}\n";
        assert_eq!(used("a.ts", src, "name"), [6]);
    }

    #[test]
    fn ts_require_pattern_binds_nothing() {
        let src = "function F() {\n const { name } = require(\"x\");\n name(1);\n}\n";
        assert_eq!(used("a.ts", src, "name"), [3]);
    }

    #[test]
    fn js_path_uses_the_typescript_grammar() {
        assert_eq!(used("a.js", "function f() {\n name(1);\n}\n", "name"), [2]);
        assert!(used(
            "a.js",
            "function f() {\n const name = 1;\n name(1);\n}\n",
            "name"
        )
        .is_empty());
        assert!(used("a.js", "const o = { name: 1 };\n", "name").is_empty());
    }

    #[test]
    fn tsx_tags_stay_and_attributes_go() {
        for path in ["a.tsx", "a.jsx", "a.js"] {
            assert_eq!(
                used(path, "const a = <Button />;\n", "Button"),
                [1],
                "{path}"
            );
            assert_eq!(
                used(
                    path,
                    "const a = (\n  <Button>\n    x\n  </Button>\n);\n",
                    "Button"
                ),
                [2],
                "{path}"
            );
            assert_eq!(
                used(path, "const a = <ui.Button />;\n", "Button"),
                [1],
                "{path}"
            );
            assert!(
                used(path, "const a = <A name={x} />;\n", "name").is_empty(),
                "{path}"
            );
        }
    }

    #[test]
    fn tsx_file_binding_hides_tags() {
        let src = "const Foo = lazy(() => import(\"./Foo\"));\nconst a = <Foo />;\n";
        assert!(used("a.tsx", src, "Foo").is_empty());
    }

    #[test]
    fn python_uses_stay() {
        let cases = [
            "name(1)",
            "x.name()",
            "g(name)",
            "y = name",
            "x: Name = 1",
            "y = f\"{name}\"",
            "y = {name: 1}",
        ];
        for stmt in cases {
            let word = if stmt.contains("Name") {
                "Name"
            } else {
                "name"
            };
            assert_eq!(py(word, stmt), [2], "{stmt}");
        }
    }

    #[test]
    fn python_non_uses_go() {
        let cases = [
            ("name", "# name(1)"),
            ("name", "y = \"name(1)\""),
            ("name", "import name"),
            ("name", "from a import name"),
            ("name", "def name(): pass"),
            ("Name", "class Name: pass"),
            ("name", "def g(name): pass"),
            ("name", "name = 1"),
            ("name", "for name in xs: pass"),
            ("name", "f(name=1)"),
            ("name", "x.name"),
        ];
        for (name, stmt) in cases {
            assert!(py(name, stmt).is_empty(), "{stmt}");
        }
    }

    #[test]
    fn python_local_binding_hides_later_uses_in_its_function_only() {
        let src = "def f():\n    name = 1\n    name(1)\n    g(name)\ndef h():\n    name(2)\n";
        assert_eq!(used("a.py", src, "name"), [6]);
    }

    #[test]
    fn python_module_assignment_hides_uses_in_every_function() {
        let src = "name = 1\ndef g():\n    name(2)\n";
        assert!(used("a.py", src, "name").is_empty());
    }

    #[test]
    fn python_default_parameter_binds_its_function() {
        let src = "def f(name=None):\n    name(1)\ndef g():\n    name(2)\n";
        assert_eq!(used("a.py", src, "name"), [4]);
        let typed = "def f(name: int = 1):\n    name(1)\ndef g():\n    name(2)\n";
        assert_eq!(used("a.py", typed, "name"), [4]);
    }

    #[test]
    fn declaration_binds_only_when_its_line_is_sent() {
        let src = "function name() {}\nname(1);\n";
        assert_eq!(code_use_lines("a.ts", src, "name", &[2]), Some(vec![2]));
        assert_eq!(code_use_lines("a.ts", src, "name", &[1, 2]), Some(vec![]));
    }

    #[test]
    fn non_ascii_text_keeps_byte_offsets_right() {
        let src = "const s = \"é\"; name(1);\néname(2);\nname(3); // é\n";
        assert_eq!(used("a.ts", src, "name"), [1, 3]);
    }

    #[test]
    fn line_past_the_end_gives_no_line() {
        let src = "name(1);\n";
        assert_eq!(
            code_use_lines("a.ts", src, "name", &[99, 100]),
            Some(vec![])
        );
        assert_eq!(code_use_lines("a.ts", src, "name", &[1, 99]), Some(vec![1]));
    }

    #[test]
    fn other_grammars_give_none() {
        for path in ["a.go", "a.java", "a.kt", "a.cs", "a.txt"] {
            assert_eq!(
                code_use_lines(path, "name(1)\n", "name", &[1]),
                None,
                "{path}"
            );
        }
    }
}
