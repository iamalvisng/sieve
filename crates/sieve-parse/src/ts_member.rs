use std::collections::HashMap;
use std::ops::Range;

use tree_sitter::Node as TsNode;

use crate::ts_bind::{Bound, Scopes};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Member {
    Method { line: u32, class: String },
    NoMethod,
    Unknown,
}

#[derive(Clone, Copy)]
struct Receiver<'t> {
    class: TsNode<'t>,
    is_static: bool,
}

enum Found<'t> {
    Method(TsNode<'t>),
    Field(TsNode<'t>),
    Bodiless,
    Several,
    Nothing,
}

enum Parent<'t> {
    Class(TsNode<'t>),
    Nothing,
    Unknown,
}

const MAX_STEPS: usize = 16;

pub(crate) struct Members<'t, 's> {
    pub(crate) root: TsNode<'t>,
    pub(crate) source: &'s str,
    pub(crate) scopes: &'s mut Scopes,
    pub(crate) facts: Facts,
}

#[derive(Default)]
pub(crate) struct Facts {
    class_tests: Vec<(String, Range<usize>)>,
    untyped_writes: Option<HashMap<String, Vec<Write>>>,
}

struct Write {
    at: usize,
    class: Option<String>,
}

pub(crate) fn facts(root: TsNode, source: &str, is_js: bool) -> Facts {
    let mut class_tests = Vec::new();
    let mut writes: HashMap<String, Vec<Write>> = HashMap::new();
    let mut functions: Vec<(usize, Range<usize>)> = Vec::new();
    let text = |n: TsNode| n.utf8_text(source.as_bytes()).unwrap_or("").to_string();
    crate::deep::each_node(root, |node, depth| {
        functions.retain(|(at, _)| *at < depth);
        let kind = node.kind();
        if crate::ts_bind::is_function(kind) {
            functions.push((depth, node.byte_range()));
        }
        let target = match kind {
            "binary_expression" => {
                let is_test = node
                    .child_by_field_name("operator")
                    .is_some_and(|o| o.kind() == "instanceof");
                if let Some(left) = node.child_by_field_name("left").filter(|_| is_test) {
                    let within = functions.last().map(|(_, bytes)| bytes.clone());
                    class_tests.push((text(left), within.unwrap_or_else(|| root.byte_range())));
                }
                None
            }
            "variable_declarator" => node
                .child_by_field_name("value")
                .and_then(|_| node.child_by_field_name("name")),
            "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" => {
                node.child_by_field_name("left")
            }
            _ => None,
        };
        if let Some(target) = target.filter(|_| is_js) {
            let value = match kind {
                "variable_declarator" => node.child_by_field_name("value"),
                "assignment_expression" => node.child_by_field_name("right"),
                _ => None,
            };
            let class = value
                .filter(|v| v.kind() == "new_expression")
                .and_then(|v| v.child_by_field_name("constructor"))
                .map(text);
            crate::deep::each_node(target, |n, _| {
                let name = match n.kind() {
                    "member_expression" => n
                        .child_by_field_name("property")
                        .map(|p| format!(".{}", text(p))),
                    "identifier" | "shorthand_property_identifier_pattern" => Some(text(n)),
                    _ => None,
                };
                if let Some(name) = name {
                    writes.entry(name).or_default().push(Write {
                        at: n.start_byte(),
                        class: class.clone(),
                    });
                }
                n.kind() != "member_expression"
            });
        }
        true
    });
    Facts {
        class_tests,
        untyped_writes: is_js.then_some(writes),
    }
}

impl<'t> Members<'t, '_> {
    pub(crate) fn find(&mut self, object: TsNode<'t>, name: &str) -> Member {
        let Some(receiver) = self.receiver(object, MAX_STEPS) else {
            return Member::Unknown;
        };
        match self.member(receiver, name) {
            Some((class, Found::Method(method))) => Member::Method {
                line: line_of(method),
                class: declared_name(class).map_or(String::new(), |n| self.text(n).to_string()),
            },
            Some((_, Found::Field(_) | Found::Bodiless | Found::Nothing)) => Member::NoMethod,
            Some((_, Found::Several)) | None => Member::Unknown,
        }
    }

    fn text(&self, node: TsNode) -> &str {
        node.utf8_text(self.source.as_bytes()).unwrap_or("")
    }

    fn receiver(&mut self, node: TsNode<'t>, steps: usize) -> Option<Receiver<'t>> {
        let steps = steps.checked_sub(1)?;
        match node.kind() {
            "this" => self.this(node),
            "parenthesized_expression" | "non_null_expression" if node.named_child_count() == 1 => {
                self.receiver(node.named_child(0)?, steps)
            }
            "identifier" => {
                if self.is_narrowed(node) {
                    return None;
                }
                let name = self.declaration(node)?;
                let owner = name.parent()?;
                if let Some(class) = class_at(owner) {
                    return Some(Receiver {
                        class,
                        is_static: true,
                    });
                }
                self.typed(owner)
            }
            "member_expression" => {
                if self.is_narrowed(node) {
                    return None;
                }
                let on = self.receiver(node.child_by_field_name("object")?, steps)?;
                let property = node.child_by_field_name("property")?;
                let property = self.text(property).to_string();
                match self.member(on, &property)? {
                    (_, Found::Field(field)) => self.typed(field),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn typed(&mut self, declaration: TsNode<'t>) -> Option<Receiver<'t>> {
        if !matches!(
            declaration.kind(),
            "variable_declarator"
                | "required_parameter"
                | "optional_parameter"
                | "public_field_definition"
        ) {
            return None;
        }
        if let Some(annotation) = declaration.child_by_field_name("type") {
            let mut written = annotation.named_child(0)?;
            if written.kind() == "generic_type" {
                written = written.child_by_field_name("name")?;
            }
            if written.kind() != "type_identifier" || self.is_type_parameter(written) {
                return None;
            }
            return self.instance_of(written);
        }
        let is_parameter = declaration.kind().ends_with("_parameter");
        if is_parameter && self.facts.untyped_writes.is_some() {
            return None;
        }
        let made = self.made_by(declaration.child_by_field_name("value")?)?;
        self.has_one_class(declaration, made.class).then_some(made)
    }

    fn has_one_class(&self, declaration: TsNode<'t>, class: TsNode<'t>) -> bool {
        let Some(writes) = &self.facts.untyped_writes else {
            return true;
        };
        let Some(name) = declaration.child_by_field_name("name") else {
            return false;
        };
        let is_const = declaration
            .parent()
            .and_then(|p| p.child_by_field_name("kind"))
            .is_some_and(|k| k.kind() == "const");
        if is_const {
            return true;
        }
        let is_field = declaration.kind() == "public_field_definition";
        let (key, within) = if is_field {
            (format!(".{}", self.text(name)), self.root.byte_range())
        } else {
            let above = crate::deep::above(self.root, declaration);
            let function = above
                .iter()
                .find(|n| crate::ts_bind::is_function(n.kind()))
                .unwrap_or(&self.root);
            (self.text(name).to_string(), function.byte_range())
        };
        let class = declared_name(class).map(|n| self.text(n));
        writes.get(&key).is_none_or(|all| {
            all.iter()
                .filter(|w| within.contains(&w.at))
                .all(|w| w.class.is_some() && w.class.as_deref() == class)
        })
    }

    fn made_by(&mut self, value: TsNode<'t>) -> Option<Receiver<'t>> {
        if value.kind() == "this" {
            return self.this(value);
        }
        if value.kind() != "new_expression" {
            return None;
        }
        let class = value.child_by_field_name("constructor")?;
        match class.kind() {
            "identifier" => self.instance_of(class),
            _ => None,
        }
    }

    fn instance_of(&mut self, name: TsNode<'t>) -> Option<Receiver<'t>> {
        let class = self.class_named(name)?;
        Some(Receiver {
            class,
            is_static: false,
        })
    }

    fn class_named(&mut self, name: TsNode<'t>) -> Option<TsNode<'t>> {
        class_at(self.declaration(name)?.parent()?)
    }

    fn declaration(&mut self, name: TsNode<'t>) -> Option<TsNode<'t>> {
        let above = crate::deep::above(self.root, name);
        let text = name.utf8_text(self.source.as_bytes()).ok()?;
        let (bound, at) = self.scopes.declared_at(&above, text, self.source)?;
        if matches!(bound, Bound::Module | Bound::Unknown) {
            return None;
        }
        self.root.descendant_for_byte_range(at, at + text.len())
    }

    fn is_type_parameter(&self, name: TsNode<'t>) -> bool {
        let text = self.text(name);
        crate::deep::above(self.root, name).iter().any(|n| {
            let Some(list) = n.child_by_field_name("type_parameters") else {
                return false;
            };
            let mut cursor = list.walk();
            let found = list.named_children(&mut cursor).any(|p| {
                p.child_by_field_name("name")
                    .is_some_and(|n| self.text(n) == text)
            });
            found
        })
    }

    fn is_narrowed(&self, node: TsNode<'t>) -> bool {
        let text = self.text(node);
        self.facts
            .class_tests
            .iter()
            .any(|(tested, within)| tested == text && within.contains(&node.start_byte()))
    }

    fn this(&self, node: TsNode<'t>) -> Option<Receiver<'t>> {
        let above = crate::deep::above(self.root, node);
        for (at, n) in above.iter().enumerate() {
            let is_static = match n.kind() {
                "method_definition" | "public_field_definition" => is_static(*n),
                "class_static_block" => true,
                "function_declaration"
                | "generator_function_declaration"
                | "function_expression"
                | "function"
                | "generator_function"
                | "class_body" => return None,
                _ => continue,
            };
            let class = above.get(at + 2).and_then(|n| class_at(*n))?;
            let in_class = above.get(at + 1)?.kind() == "class_body";
            return in_class.then_some(Receiver { class, is_static });
        }
        None
    }

    fn named(&self, node: TsNode<'t>, field: &str, name: &str) -> bool {
        node.child_by_field_name(field)
            .is_some_and(|n| self.text(n) == name)
    }

    fn member(&mut self, on: Receiver<'t>, name: &str) -> Option<(TsNode<'t>, Found<'t>)> {
        let mut class = on.class;
        for _ in 0..MAX_STEPS {
            match self.own_member(class, on.is_static, name) {
                Found::Nothing => {}
                found => return Some((class, found)),
            }
            class = match self.parent_of(class) {
                Parent::Class(parent) => parent,
                Parent::Nothing => return Some((class, Found::Nothing)),
                Parent::Unknown => return None,
            };
        }
        None
    }

    fn own_member(&self, class: TsNode<'t>, on_static: bool, name: &str) -> Found<'t> {
        let Some(body) = class.child_by_field_name("body") else {
            return Found::Nothing;
        };
        let mut methods = Vec::new();
        let mut bodiless = false;
        let mut cursor = body.walk();
        for entry in body.named_children(&mut cursor) {
            if !on_static && self.named(entry, "name", "constructor") {
                if let Some(field) = self.parameter_property(entry, name) {
                    return Found::Field(field);
                }
            }
            if !self.named(entry, "name", name) || is_static(entry) != on_static {
                continue;
            }
            match entry.kind() {
                "method_definition" if !has_token(entry, "set") => methods.push(entry),
                "public_field_definition" => return Found::Field(entry),
                "abstract_method_signature" => bodiless = true,
                _ => {}
            }
        }
        match methods.as_slice() {
            [one] => Found::Method(*one),
            [] if bodiless => Found::Bodiless,
            [] => Found::Nothing,
            _ => Found::Several,
        }
    }

    fn parameter_property(&self, constructor: TsNode<'t>, name: &str) -> Option<TsNode<'t>> {
        let list = constructor.child_by_field_name("parameters")?;
        let mut cursor = list.walk();
        let found = list.named_children(&mut cursor).find(|p| {
            let mut inner = p.walk();
            let is_property = p.children(&mut inner).any(|c| {
                matches!(
                    c.kind(),
                    "accessibility_modifier" | "readonly" | "override_modifier"
                )
            });
            is_property && self.named(*p, "pattern", name)
        });
        found
    }

    fn parent_of(&mut self, class: TsNode<'t>) -> Parent<'t> {
        let mut cursor = class.walk();
        let heritage = class
            .named_children(&mut cursor)
            .find(|c| c.kind() == "class_heritage");
        let Some(heritage) = heritage else {
            return Parent::Nothing;
        };
        let mut cursor = heritage.walk();
        let clause = heritage
            .named_children(&mut cursor)
            .find(|c| c.kind() == "extends_clause");
        let value = match clause {
            Some(clause) => clause.child_by_field_name("value"),
            None => return Parent::Nothing,
        };
        match value.filter(|v| v.kind() == "identifier") {
            Some(name) => match self.class_named(name) {
                Some(parent) if parent.id() != class.id() => Parent::Class(parent),
                _ => Parent::Unknown,
            },
            None => Parent::Unknown,
        }
    }
}

fn class_at(node: TsNode) -> Option<TsNode> {
    match node.kind() {
        "class_declaration" | "abstract_class_declaration" | "class" => Some(node),
        "variable_declarator" => node
            .child_by_field_name("value")
            .filter(|v| v.kind() == "class"),
        _ => None,
    }
}

fn declared_name(class: TsNode) -> Option<TsNode> {
    class.child_by_field_name("name").or_else(|| {
        class
            .parent()
            .filter(|p| p.kind() == "variable_declarator")?
            .child_by_field_name("name")
    })
}

fn line_of(node: TsNode) -> u32 {
    node.start_position().row as u32 + 1
}

fn is_static(entry: TsNode) -> bool {
    has_token(entry, "static")
}

fn has_token(entry: TsNode, token: &str) -> bool {
    let mut cursor = entry.walk();
    let found = entry.children(&mut cursor).any(|c| c.kind() == token);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(line: u32) -> Member {
        Member::Method {
            line,
            class: String::new(),
        }
    }

    fn find(source: &str, call: &str) -> Member {
        find_in(source, call, false)
    }

    fn find_in(source: &str, call: &str, is_js: bool) -> Member {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
            .expect("set typescript language");
        let tree = parser.parse(source, None).expect("parse");
        let root = tree.root_node();
        let at = source.find(call).expect("the call");
        let node = root
            .descendant_for_byte_range(at, at + call.len())
            .expect("the callee");
        assert_eq!(node.kind(), "member_expression", "{call}");
        let object = node.child_by_field_name("object").expect("an object");
        let name = call.rsplit('.').next().expect("a name");
        let found = Members {
            root,
            source,
            scopes: &mut Scopes::default(),
            facts: facts(root, source, is_js),
        }
        .find(object, name);
        match found {
            Member::Method { line, .. } => method(line),
            other => other,
        }
    }

    #[test]
    fn a_call_on_a_new_object_takes_the_instance_method_and_not_the_static_one() {
        let source = "class A {\n  static load(c) {\n    const a = new A();\n    a.load(c);\n  }\n  load(c) {}\n}\nA.load(1);\n";
        assert_eq!(find(source, "a.load"), method(6));
        assert_eq!(find(source, "A.load"), method(2));
    }

    #[test]
    fn this_is_the_class_instance_or_the_class_itself() {
        let source = "class A {\n  f() {}\n  static f() {}\n  g() { [1].map(() => this.f()); }\n  static h() { return this\n.f(); }\n}\n";
        assert_eq!(find(source, "this.f"), method(2));
        assert_eq!(find(source, "this\n.f"), method(3));
    }

    #[test]
    fn this_in_an_object_literal_is_not_the_class_around_it() {
        let source = "class A {\n  stop() {}\n  run() {\n    return {\n      read() { this.stop(); this.end(); },\n      end() {},\n    };\n  }\n}\n";
        assert_eq!(find(source, "this.stop"), Member::Unknown);
        assert_eq!(find(source, "this.end"), Member::Unknown);
    }

    #[test]
    fn this_in_a_plain_function_is_not_known() {
        let source = "class A {\n  f() {}\n  g() { on(function () { this.f(); }); }\n}\n";
        assert_eq!(find(source, "this.f"), Member::Unknown);
    }

    #[test]
    fn the_nearest_declaration_gives_the_class() {
        let source = "class A { f() {} }\nclass B {\n  f() {}\n}\nconst x = new A();\nfunction g() {\n  const x: B = make();\n  x.f();\n}\nfunction h(x) { x\n.f(); }\n";
        assert_eq!(find(source, "x.f"), method(3));
        assert_eq!(find(source, "x\n.f"), Member::Unknown);
    }

    #[test]
    fn a_member_of_a_parent_class_is_found_and_an_unknown_parent_is_not() {
        let source = "class A {\n  f() {}\n}\nclass B extends A {}\nclass C extends Outside {}\nconst b = new B();\nb.f();\nconst c = new C();\nc.f();\n";
        assert_eq!(find(source, "b.f"), method(2));
        assert_eq!(find(source, "c.f"), Member::Unknown);
    }

    #[test]
    fn a_class_with_no_such_member_has_no_method() {
        let source = "class A { f() {} }\nclass B {}\nfunction g(b: B) { b.f(); }\n";
        assert_eq!(find(source, "b.f"), Member::NoMethod);
    }

    #[test]
    fn a_field_with_a_written_class_gives_the_next_receiver() {
        let source = "class A {\n  f() {}\n}\nclass B {\n  private a: A;\n  constructor(private readonly c: A) {}\n  g() { this.a.f(); this.c.f(); }\n}\n";
        assert_eq!(find(source, "this.a.f"), method(2));
        assert_eq!(find(source, "this.c.f"), method(2));
    }

    #[test]
    fn a_class_test_in_the_same_function_makes_the_class_unknown() {
        let source = "class A { f() {} }\nclass B extends A { f() {} }\nfunction g(a: A) {\n  if (!(a instanceof B)) return;\n  a.f();\n}\nfunction h(a: A) { a\n.f(); }\n";
        assert_eq!(find(source, "a.f"), Member::Unknown);
        assert_eq!(find(source, "a\n.f"), method(1));
    }

    #[test]
    fn a_javascript_value_with_two_classes_proves_none() {
        let classes = "class A { f() {} }\nclass B { f() {} }\n";
        for body in [
            "let a = new A(); a = other(); a.f();",
            "let a = new A(); [a] = other(); a.f();",
            "let a = new A(); for (a of all) a.f();",
            "if (c) { var a = new A(); } else { var a = new B(); } a.f();",
            "function g(a = new A()) { a.f(); }",
        ] {
            let source = format!("{classes}{body}\n");
            assert_eq!(find_in(&source, "a.f", true), Member::Unknown, "{body}");
        }
        let source = "class A { f() {} }\nclass C {\n  a = new A();\n  g() { this.a.f(); }\n  h(b) { this.a = b; }\n}\n";
        assert_eq!(find_in(source, "this.a.f", true), Member::Unknown);
    }

    #[test]
    fn a_javascript_value_with_one_class_is_proven() {
        let source = "class A {\n  f() {}\n}\nfunction g() {\n  let a = new A();\n  a = new A();\n  a.f();\n}\nfunction h(a) { a = 1; }\n";
        assert_eq!(find_in(source, "a.f", true), method(2));
    }

    #[test]
    fn a_constant_that_holds_this_is_the_class() {
        let source = "class A {\n  f() {}\n  g() {\n    const self = this;\n    on(function () { self.f(); });\n  }\n  h() {\n    let that = this;\n    that = other();\n    that.f();\n  }\n}\n";
        for is_js in [false, true] {
            assert_eq!(find_in(source, "self.f", is_js), method(2));
        }
        assert_eq!(find_in(source, "that.f", true), Member::Unknown);
    }

    #[test]
    fn a_type_parameter_is_not_the_class_of_the_same_name() {
        let source = "class T { f() {} }\nfunction g<T>(x: T) { x.f(); }\n";
        assert_eq!(find(source, "x.f"), Member::Unknown);
    }

    #[test]
    fn two_members_of_one_name_prove_none() {
        let source = "class A {\n  f() {}\n  f() {}\n}\nconst a = new A();\na.f();\n";
        assert_eq!(find(source, "a.f"), Member::Unknown);
    }

    #[test]
    fn a_call_on_a_type_with_an_error_proves_none() {
        let source = "class A { f() {} }\nclass B extends A {\n  f() {}\n}\nconst b = new B();\n(b: A).f();\n";
        assert_eq!(find(source, "(b: A).f"), Member::Unknown);
    }
}
