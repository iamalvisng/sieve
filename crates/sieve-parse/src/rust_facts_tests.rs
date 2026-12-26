use super::*;
use crate::pack::{from_text, to_text};

fn facts(text: &str) -> (Decls, Bodies) {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .unwrap();
    let tree = parser.parse(text, None).unwrap();
    extract_facts(tree.root_node(), "a.rs", text, &[], &mut parser)
}

#[test]
fn facts_survive_a_round_trip() {
    let text = "use a::{b, c::*}; #[derive(Clone)] pub struct P<'a, T: Copy> { x: &'a mut T, y: [u8; 3] }\n\
        impl<T: Copy> P<'_, T> { fn f(&self, (a, _): (u8, u8)) -> Option<Vec<T>> { vec![1, 2]; None } }\n\
        fn g() { let x = |a: u8| a + 1; match x { Some(1..=3) => loop {}, _ if true => return } }";
    let (d, b) = facts(text);
    assert_eq!(from_text::<Decls>(&to_text(&d)), Some(d));
    assert_eq!(from_text::<Bodies>(&to_text(&b)), Some(b));
}

/// The lines and names of the method calls.
fn methods(b: &Bodies) -> Vec<(u32, &str)> {
    b.exprs
        .iter()
        .filter_map(|e| match e {
            Expr::Method(_, name, _, _, line) => Some((*line, b.names[*name as usize].as_str())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_call_in_a_macro_argument_has_its_own_line() {
    let text = "fn g() {\n  assert!(\n    a.f(),\n    \"{}\",\n    b.h()\n  );\n  x.k()\n}";
    assert_eq!(methods(&facts(text).1), [(3, "f"), (5, "h"), (7, "k")]);
}

#[test]
fn only_the_value_of_a_matches_call_is_an_expression() {
    let (_, b) = facts("fn g() { matches!(a.f(), Some(x) if x.h()); }");
    assert_eq!(methods(&b), [(1, "f")]);
}

#[test]
fn an_edit_of_a_body_leaves_the_declarations_as_they_are() {
    let a = facts("pub fn f(x: u8) -> u8 { x }\nfn g() {}").0;
    let b = facts("pub fn f(x: u8) -> u8 {\n  h(x.y());\n  let z = Q::new();\n  x\n}\nfn g() {}").0;
    assert_eq!(a, b);
}
