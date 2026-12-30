use std::collections::HashMap;

use tree_sitter::Node as TsNode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bound {
    Function(u32),
    Value(u32),
    Other,
    Module,
    Unknown,
}

type Names = HashMap<String, (Bound, usize)>;

#[derive(Default)]
pub(crate) struct Scopes {
    read: HashMap<usize, Names>,
}

impl Scopes {
    pub(crate) fn inner(&mut self, above: &[TsNode], name: &str, source: &str) -> Option<Bound> {
        self.inner_at(above, name, source).map(|(bound, _)| bound)
    }

    pub(crate) fn nearest(&mut self, above: &[TsNode], name: &str, source: &str) -> Option<Bound> {
        self.declared_at(above, name, source)
            .map(|(bound, _)| bound)
    }

    fn inner_at(&mut self, above: &[TsNode], name: &str, source: &str) -> Option<(Bound, usize)> {
        let inner = above.iter().filter(|n| n.kind() != "program");
        inner
            .filter(|n| is_scope(n.kind()))
            .find_map(|n| match n.kind() {
                "with_statement" => Some((Bound::Unknown, n.start_byte())),
                _ => self.names(*n, source).get(name).copied(),
            })
    }

    pub(crate) fn declared_at(
        &mut self,
        above: &[TsNode],
        name: &str,
        source: &str,
    ) -> Option<(Bound, usize)> {
        self.inner_at(above, name, source).or_else(|| {
            let root = above.last().filter(|n| n.kind() == "program")?;
            self.names(*root, source).get(name).copied()
        })
    }

    fn names(&mut self, scope: TsNode, source: &str) -> &Names {
        self.read
            .entry(scope.id())
            .or_insert_with(|| declared(scope, source))
    }
}

pub(crate) fn is_function(kind: &str) -> bool {
    matches!(
        kind,
        "function_declaration"
            | "generator_function_declaration"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            | "function"
            | "generator_function"
    )
}

fn is_block(kind: &str) -> bool {
    matches!(
        kind,
        "program" | "statement_block" | "for_statement" | "switch_body"
    )
}

fn is_scope(kind: &str) -> bool {
    is_function(kind)
        || is_block(kind)
        || matches!(
            kind,
            "for_in_statement" | "catch_clause" | "class" | "with_statement"
        )
}

fn declared(scope: TsNode, source: &str) -> Names {
    let mut names = Names::new();
    let kind = scope.kind();
    let head = match kind {
        "for_in_statement" => scope.child_by_field_name("left"),
        "catch_clause" => scope.child_by_field_name("parameter"),
        _ if is_function(kind) => scope
            .child_by_field_name("parameters")
            .or_else(|| scope.child_by_field_name("parameter")),
        _ => None,
    };
    if let Some(head) = head {
        add_pattern(head, Bound::Other, source, &mut names);
    }
    if matches!(
        kind,
        "function_expression" | "function" | "generator_function" | "class"
    ) {
        add_name(scope, Bound::Function(line_of(scope)), source, &mut names);
    }
    if is_block(kind) {
        add_statements(scope, source, &mut names);
    }
    if kind == "program" || is_function(kind) {
        add_nested_vars(scope, source, &mut names);
    }
    names
}

fn add_statements(block: TsNode, source: &str, names: &mut Names) {
    let mut cursor = block.walk();
    for stmt in block.named_children(&mut cursor) {
        let stmt = match stmt.kind() {
            "export_statement" => stmt.child_by_field_name("declaration").unwrap_or(stmt),
            _ => stmt,
        };
        match stmt.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration" => {
                add_name(stmt, Bound::Function(line_of(stmt)), source, names);
            }
            "enum_declaration" => add_name(stmt, Bound::Other, source, names),
            "lexical_declaration" | "variable_declaration" => {
                add_variables(stmt, source, names);
            }
            "switch_case" | "switch_default" => add_statements(stmt, source, names),
            _ => {}
        }
    }
}

fn add_variables(stmt: TsNode, source: &str, names: &mut Names) {
    let mut cursor = stmt.walk();
    for declarator in stmt.named_children(&mut cursor) {
        let Some(pattern) = declarator.child_by_field_name("name") else {
            continue;
        };
        let value = declarator.child_by_field_name("value");
        let line = line_of(declarator);
        let bound = match value {
            Some(v) if is_module_value(v, source) => Bound::Module,
            _ if pattern.kind() != "identifier" => Bound::Other,
            Some(v) if crate::extract::is_function_value(v) => Bound::Function(line),
            _ => Bound::Value(line),
        };
        add_pattern(pattern, bound, source, names);
    }
}

fn add_nested_vars(scope: TsNode, source: &str, names: &mut Names) {
    crate::deep::each_node(scope, |node, depth| {
        if node.kind() == "variable_declaration" {
            add_variables(node, source, names);
        }
        depth == 0 || !is_function(node.kind())
    });
}

fn add(name: &str, bound: Bound, at: usize, names: &mut Names) {
    let (kept, _) = names.entry(name.to_string()).or_insert((bound, at));
    let two = (*kept, bound);
    if matches!(two, (Bound::Function(a), Bound::Function(b)) if a != b) {
        *kept = Bound::Other;
    }
}

fn line_of(node: TsNode) -> u32 {
    node.start_position().row as u32 + 1
}

fn add_name(node: TsNode, bound: Bound, source: &str, names: &mut Names) {
    let name = node.child_by_field_name("name");
    if let Some(name) = name {
        if let Ok(text) = name.utf8_text(source.as_bytes()) {
            add(text, bound, name.start_byte(), names);
        }
    }
}

fn add_pattern(pattern: TsNode, bound: Bound, source: &str, names: &mut Names) {
    let mut stack = vec![pattern];
    while let Some(n) = stack.pop() {
        if matches!(n.kind(), "type_annotation" | "decorator") {
            continue;
        }
        if matches!(
            n.kind(),
            "identifier" | "shorthand_property_identifier_pattern"
        ) {
            if let Ok(text) = n.utf8_text(source.as_bytes()) {
                add(text, bound, n.start_byte(), names);
            }
        }
        let value = match n.kind() {
            "required_parameter" | "optional_parameter" => n.child_by_field_name("value"),
            "assignment_pattern" | "object_assignment_pattern" => n.child_by_field_name("right"),
            _ => None,
        };
        let mut cursor = n.walk();
        stack.extend(n.named_children(&mut cursor).filter(|c| Some(*c) != value));
    }
}

fn is_module_value(value: TsNode, source: &str) -> bool {
    let mut at = Some(value);
    while let Some(node) = at {
        at = match node.kind() {
            "await_expression" | "parenthesized_expression" | "as_expression" => {
                node.named_child(0)
            }
            "member_expression" => node.child_by_field_name("object"),
            "call_expression" => {
                let callee = node.child_by_field_name("function");
                return callee.is_some_and(|c| {
                    c.kind() == "import" || c.utf8_text(source.as_bytes()) == Ok("require")
                });
            }
            _ => None,
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{Bound, Scopes};

    fn bound_at_call(source: &str) -> Option<Bound> {
        let mut parser = tree_sitter::Parser::new();
        let grammar = tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into();
        parser.set_language(&grammar).expect("grammar loads");
        let tree = parser.parse(source, None).expect("source parses");
        let at = source.rfind("save()").expect("a call of save");
        let root = tree.root_node();
        let call = root.descendant_for_byte_range(at, at + 4).expect("a node");
        let above = crate::deep::above(root, call);
        Scopes::default().nearest(&above, "save", source)
    }

    #[test]
    fn the_nearest_scope_that_declares_the_name_wins() {
        for (source, want) in [
            ("function save() {}\nsave();", Some(Bound::Function(1))),
            ("save();", None),
            ("function f(save) { save(); }", Some(Bound::Other)),
            ("function f(a = save) { save(); }", None),
            (
                "function f(a) {\n const save = () => a; { save(); } }",
                Some(Bound::Function(2)),
            ),
            ("{ const save = () => 1; }\nsave();", None),
            ("{ var save = () => 1; }\nsave();", Some(Bound::Function(1))),
            ("function f() { var save = () => 1; }\nsave();", None),
            ("const save = make();\nsave();", Some(Bound::Value(1))),
            (
                "const { save } = require('a');\nsave();",
                Some(Bound::Module),
            ),
            ("with (o) { save(); }", Some(Bound::Unknown)),
        ] {
            assert_eq!(bound_at_call(source), want, "{source}");
        }
    }

    #[test]
    fn all_cases_of_a_switch_are_one_scope() {
        let source = "function save() {}\nswitch (a) {\n case 0:\n  const save = () => 1;\n default:\n  save();\n}";
        assert_eq!(bound_at_call(source), Some(Bound::Function(4)));
    }
}
