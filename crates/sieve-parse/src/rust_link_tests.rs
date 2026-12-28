//! Each test is a program that has a way to give a wrong link. The compiler
//! rules say what the call reaches; a doubt must give no exact link.

use super::*;
use crate::generic::GenericExtractor;
use crate::rust_tree::packages;

const MANIFEST: &str =
    "[package]\nname = \"app\"\nedition = \"2021\"\n\n[dependencies]\next = \"1\"\n";

/// The calls of `files` as `name -> target` or `name: reason`, in order.
/// `only` keeps the calls of one name.
fn run_with(manifest: &str, files: &[(&str, &str)], only: &str) -> Vec<String> {
    let mut ex = GenericExtractor::new().unwrap();
    let mut raw = Vec::new();
    for (path, text) in files {
        raw.append(&mut ex.extract_file(path, text, "rust").1);
    }
    let names: Vec<String> = files.iter().map(|f| f.0.to_string()).collect();
    let packages = packages(
        &[(String::new(), manifest.to_string())],
        &names,
        &Default::default(),
    );
    sites(&raw, &packages, None)
        .into_iter()
        .filter(|s| s.name == only)
        .map(|s| match s.target {
            Ok(t) => t,
            Err(why) => format!("no: {why}"),
        })
        .collect()
}

fn run(text: &str, only: &str) -> Vec<String> {
    run_with(MANIFEST, &[("src/lib.rs", text)], only)
}

/// The number of exact links among the calls to `f`.
fn exact(text: &str) -> usize {
    let all = run(text, "f");
    assert!(!all.is_empty(), "the program has no call to `f`");
    all.iter().filter(|t| !t.starts_with("no: ")).count()
}

/// The number of guessed links from `t` to `f`. There is no exact one.
fn guesses(text: &str) -> usize {
    let mut ex = GenericExtractor::new().unwrap();
    let (nodes, raw) = ex.extract_file("src/lib.rs", text, "rust");
    let names = ["src/lib.rs".to_string()];
    let packages = packages(
        &[(String::new(), MANIFEST.to_string())],
        &names,
        &Default::default(),
    );
    let edges = crate::resolve::resolve_edges_with_context(
        &nodes,
        &raw,
        &[],
        &packages,
        None,
        &Default::default(),
    );
    let found: Vec<_> = edges
        .iter()
        .filter(|e| e.relation == Relation::Calls && e.source.ends_with("#t"))
        .filter(|e| e.target == "src/lib.rs#f")
        .map(|e| e.confidence)
        .collect();
    assert!(found.iter().all(|c| *c == Confidence::Inferred));
    found.len()
}

const S: &str = "pub struct S;\nimpl S { pub fn new() -> S { S } pub fn f(&self) {} pub fn me(&self) -> &S { self } }\n";

fn with_s(text: &str) -> String {
    format!("{S}{text}")
}

#[test]
fn a_declared_type_gives_the_method() {
    for body in [
        "fn t(x: S) { x.f(); }",
        "fn t(x: &S) { x.f(); }",
        "fn t(x: &mut S) { x.f(); }",
        "fn t(x: Box<S>) { x.f(); }",
        "fn t(x: std::rc::Rc<S>) { x.f(); }",
        "fn t() { let x = S::new(); x.f(); }",
        "fn t() { S::new().me().me().f(); }",
        "fn t(x: Option<S>) { x.unwrap().f(); }",
        "fn t(x: Option<S>) { if let Some(y) = &x { y.f(); } }",
        "fn t(x: Vec<S>) { for y in &x { y.f(); } }",
        "fn t(x: Vec<S>) { x[0].f(); }",
        "fn t(x: (u8, S)) { let (_, y) = x; y.f(); }",
        "struct P { s: S } fn t(p: P) { p.s.f(); let P { s } = p; s.f(); }",
        "fn t(x: S) { assert_eq!(x.f(), ()); }",
        "fn t(x: Result<S, u8>) -> Result<(), u8> { x?.f(); Ok(()) }",
        "type A = S; fn t(x: A) { x.f(); }",
        "fn id<T>(t: T) -> T { t } fn t(x: S) { id(x).f(); }",
        "fn t(x: S) { let g = || x.me(); g().f(); }",
    ] {
        let all = run(&with_s(body), "f");
        assert!(
            !all.is_empty() && all.iter().all(|t| t == "src/lib.rs#f"),
            "{body}: {all:?}"
        );
    }
}

#[test]
fn external_blanket_trait_stops() {
    assert_eq!(exact(&with_s("use ext::Ext; fn t(x: S) { x.f(); }")), 0);
    // The first try of the compiler is the method itself.
    assert_eq!(exact(&with_s("use ext::Ext; fn t(x: &S) { x.f(); }")), 1);
}

#[test]
fn enclosing_impl_trait_is_in_scope() {
    let text = "struct Q; impl ext::Tr for Q { fn z(&self) { let x = S::new(); x.f(); } }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn anonymous_and_block_trait_imports_count() {
    assert_eq!(
        exact(&with_s("use ext::Ext as _; fn t(x: S) { x.f(); }")),
        0
    );
    let nested = "fn o() { use ext::Ext; fn inner(x: S) { x.f(); } }";
    assert_eq!(exact(&with_s(nested)), 0);
}

#[test]
fn macro_body_with_use_stops_its_arguments() {
    let text =
        "macro_rules! go { ($e:expr) => { { use ext::Ext; $e } } } fn t(x: S) { go!(x.f()); }";
    assert!(run(&with_s(text), "f").is_empty());
    assert!(run(&with_s("fn t(x: S) { ext::run!(x.f()); }"), "f").is_empty());
    let plain = "macro_rules! go { ($e:expr) => { { $e } } } fn t(x: S) { go!(x.f()); }";
    assert_eq!(exact(&with_s(plain)), 1);
}

#[test]
fn unknown_item_or_statement_macro_opens_the_scope() {
    assert_eq!(exact(&with_s("ext::make!{} fn t(x: S) { x.f(); }")), 0);
    assert_eq!(exact(&with_s("fn t(x: S) { ext::make!(); x.f(); }")), 0);
    assert_eq!(exact(&with_s("fn t(x: S) { println!(\"a\"); x.f(); }")), 1);
}

#[test]
fn impl_bound_falls_through_to_trait() {
    let text = "pub struct W<T>(T); impl<T: Copy> W<T> { pub fn f(&self) {} }\n\
        trait L { fn f(&self); } impl<T> L for W<T> { fn f(&self) {} }\n\
        fn t(x: W<String>) { x.f(); }";
    assert_eq!(exact(text), 0);
    let alone =
        "pub struct W<T>(T); impl<T: Copy> W<T> { pub fn f(&self) {} fn g(&self) { self.f(); } }\n\
        fn t(x: W<u8>) { x.f(); }";
    assert_eq!(exact(alone), 2);
}

#[test]
fn unsized_argument_drops_the_inherent_impl() {
    let text = "pub struct W<T: ?Sized>(Box<T>); impl<T> W<T> { pub fn f(&self) {} }\n\
        trait L { fn f(&self); } impl<T: ?Sized> L for W<T> { fn f(&self) {} }\n\
        fn t(x: W<str>) { x.f(); }";
    assert_eq!(exact(text), 0);
}

#[test]
fn private_method_is_not_a_candidate() {
    let text = "mod m { pub struct P; impl P { fn f(&self) {} } }\n\
        trait L { fn f(&self); } impl L for m::P { fn f(&self) {} }\n\
        fn t(x: m::P) { x.f(); }";
    assert_eq!(exact(text), 0);
}

#[test]
fn cfg_twins_give_no_link() {
    let text = "#[cfg(unix)] mod k { pub struct K; impl K { pub fn f(&self) {} } }\n\
        #[cfg(not(unix))] mod k { pub struct K; impl K { pub fn f(&self) {} } }\n\
        fn t(x: k::K) { x.f(); }";
    assert_eq!(exact(text), 0);
    let method =
        "struct K; impl K { #[cfg(unix)] fn f(&self) {} #[cfg(not(unix))] fn f(&self) {} }\n\
        fn t(x: K) { x.f(); }";
    assert_eq!(exact(method), 0);
}

#[test]
fn each_binder_shadows() {
    for body in [
        "fn t(x: S, v: Vec<u8>) { for x in v { x.f(); } }",
        "fn t(x: S) { let g = |x| x.f(); }",
        "struct P { x: u8 } fn t(x: S, w: P) { let P { x, .. } = w; x.f(); }",
        "fn t(x: S) { let x = 3u8; x.f(); }",
        "fn t(x: S, y: Option<u8>) { if let Some(x) = y { x.f(); } }",
        "fn t(x: S, y: Option<u8>) { match y { Some(x) => x.f(), None => {} } }",
    ] {
        assert_eq!(exact(&with_s(body)), 0, "{body}");
    }
    // The inner name ends with its block.
    assert_eq!(exact(&with_s("fn t(x: S) { { let x = 1u8; } x.f(); }")), 1);
}

#[test]
fn type_param_shadows_a_struct() {
    assert_eq!(exact(&with_s("fn t<S: Fn()>(x: S) { x.f(); }")), 0);
}

#[test]
fn external_glob_voids_prelude_names() {
    let text = "use ext::*; fn t(x: Result<S, u8>) { x.unwrap().f(); }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn argument_specific_impls_need_known_arguments() {
    let text = "struct G<T>(T); impl G<u8> { fn f(&self) {} } impl G<u16> { fn f(&self) {} }\n";
    let known = format!("{text}fn t(x: G<u16>) {{ x.f(); }}");
    assert_eq!(exact(&known), 1);
    let open = format!("{text}fn t() {{ let x = G(1); x.f(); }}");
    assert_eq!(exact(&open), 0);
}

#[test]
fn in_repo_deref_stops() {
    let text = "struct D(S); impl std::ops::Deref for D { type Target = S; fn deref(&self) -> &S { &self.0 } }\n\
        fn t(x: D) { x.f(); }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn iterator_type_with_other_form_stops() {
    let text = "struct I; impl Iterator for I { type Item = u8; fn next(&mut self) -> Option<u8> { None } }\n\
        impl I { fn f(&self) {} } fn t(x: I) { x.f(); }";
    assert_eq!(exact(text), 0);
}

#[test]
fn branches_with_different_types_stop() {
    let text = "fn t(c: bool, a: &S, b: &std::rc::Rc<S>) { let v = if c { a } else { b }; v.f(); }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn late_assigned_let_is_unknown() {
    assert_eq!(exact(&with_s("fn t(x: S) { let y; y = x; y.f(); }")), 0);
}

#[test]
fn tt_macro_arguments_stop() {
    let text = "macro_rules! go { ($($t:tt)*) => { $($t)* } } fn t(x: S) { go!(x.f()); }";
    assert!(run(&with_s(text), "f").is_empty());
}

#[test]
fn field_call_is_not_a_method_call() {
    let text = "struct P { f: fn() } impl P { fn f(&self) {} } fn t(p: P) { (p.f)(); p.f(); }";
    assert_eq!(run(text, "f"), ["src/lib.rs#f"]);
}

#[test]
fn edition_2018_type_position_proves_nothing() {
    let text = with_s("use ext::Node; fn t(x: S, n: &Node) { x.f(); }");
    assert_eq!(exact(&text), 1);
    let old = MANIFEST.replace("2021", "2018");
    let all = run_with(&old, &[("src/lib.rs", &text)], "f");
    assert_eq!(all, ["no: an unknown trait can be in scope"]);
}

#[test]
fn type_position_must_name_the_import() {
    for body in [
        "use ext::Node; fn t<Node>(x: S, n: Node) { x.f(); }",
        "use ext::Node; fn t(x: S) { struct Node; let n: Option<Node> = None; x.f(); }",
    ] {
        assert_eq!(exact(&with_s(body)), 0, "{body}");
    }
}

#[test]
fn glob_from_a_module_with_open_macro_opens_the_scope() {
    let files = [
        (
            "src/lib.rs",
            "mod a; mod b; pub struct S; impl S { pub fn f(&self) {} }",
        ),
        ("src/a.rs", "ext::make!{}"),
        (
            "src/b.rs",
            "use crate::S; use crate::a::*; fn t(x: S) { x.f(); }",
        ),
    ];
    let all = run_with(MANIFEST, &files, "f");
    assert!(all.iter().all(|t| t.starts_with("no: ")), "{all:?}");
}

#[test]
fn block_items_shadow_module_items() {
    let text = "fn t() { struct S; impl S { fn f(&self) {} } let x = S; x.f(); }";
    assert_eq!(run(&with_s(text), "f"), ["src/lib.rs#f~2"]);
}

#[test]
fn a_function_as_an_argument_gets_a_link() {
    let text = "fn f(x: u8) -> u8 { x } fn t(v: Vec<u8>) { v.into_iter().map(f); }";
    assert_eq!(exact(text), 1);
    let text =
        "fn f(x: u8) -> u8 { x } fn t(v: Vec<u8>, f: fn(u8) -> u8) { v.into_iter().map(f); }";
    assert!(run(text, "f").is_empty());
    assert_eq!(exact(&with_s("fn t(v: Option<&S>) { v.map(S::f); }")), 1);
}

#[test]
fn a_path_with_no_written_arguments_takes_the_bounded_impl() {
    let text = "pub struct B<T>(T); impl<T: Copy> B<T> { pub fn f(t: T) {} } use ext::Any;";
    assert_eq!(exact(&format!("{text} fn t() {{ B::f(1); }}")), 1);
    assert_eq!(exact(&format!("{text} fn t() {{ B::<String>::f(1); }}")), 0);
}

#[test]
fn a_macro_stays_in_its_module() {
    let text = "mod a { macro_rules! println { ($($t:tt)*) => { use $($t)* } } } fn f() {} ";
    assert_eq!(
        exact(&format!("{text} fn t() {{ println!(\"{{:?}}\", f()); }}")),
        1
    );
    let far = text.replace("mod a", "#[macro_use] mod a");
    let all = run(
        &format!("{far} fn t() {{ println!(\"{{:?}}\", f()); }}"),
        "f",
    );
    assert!(all.is_empty());
}

#[test]
fn a_variable_with_the_name_raw_does_not_hide_its_function() {
    let text = "fn f() {} fn t(raw: Vec<u8>) { for e in &raw { f(); } }";
    assert_eq!(exact(text), 1);
}

#[test]
fn a_reference_behind_a_pointer_needs_a_clear_first_step() {
    let text = "use ext::Ext; fn t(x: std::rc::Rc<&S>) { x.f(); }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn a_std_pointer_has_the_std_traits_of_its_content() {
    // `Box<E>` has a `clone` of its own, and it comes first.
    let text = "pub enum E { A(Box<E>), B } impl Clone for E { fn clone(&self) -> E {\n\
        match *self { E::A(ref e) => E::A(e.clone()), E::B => E::B } } }";
    assert_eq!(run(text, "clone"), ["no: a trait has the name"]);
    let direct =
        "pub struct E; impl Clone for E { fn clone(&self) -> E { E } } fn t(x: &E) { x.clone(); }";
    assert_eq!(run(direct, "clone"), ["src/lib.rs#clone"]);
}

#[test]
fn a_trait_method_needs_the_trait_in_scope() {
    let text = "pub struct S; pub mod m { pub trait Tr { fn f(&self); } impl Tr for crate::S { fn f(&self) {} } }\n";
    let without = format!("{text}fn t(x: S) {{ x.f(); }}");
    assert_eq!(exact(&without), 0);
    let with = format!("{text}use m::Tr; fn t(x: S) {{ x.f(); }}");
    assert_eq!(exact(&with), 1);
    let maybe = format!("{text}#[cfg(any())] use m::Tr; fn t(x: S) {{ x.f(); }}");
    assert_eq!(exact(&maybe), 0);
}

#[test]
fn a_trait_for_a_reference_comes_before_a_later_step() {
    let text = "pub struct S; trait Tr { fn f(&self); } impl Tr for S { fn f(&self) {} }\n\
        impl Tr for &mut S { fn f(&self) {} } fn t(x: &mut S) { x.f(); }";
    assert_eq!(exact(text), 0);
}

#[test]
fn an_attribute_macro_leaves_its_code_unknown() {
    let text = "#[ext::rewrite] fn t(x: S) { x.f(); }";
    assert!(run(&with_s(text), "f").is_empty());
    let method = "pub struct R; impl R { #[ext::rewrite] fn make(&self) -> S { S } } fn t(r: R) { r.make().f(); }";
    assert_eq!(exact(&with_s(method)), 0);
}

#[test]
fn two_crates_must_agree_on_a_shared_file() {
    let files = [
        (
            "tests/a.rs",
            "mod util; pub struct S; impl S { pub fn f(&self) {} }",
        ),
        (
            "tests/b.rs",
            "mod util; pub struct S; impl S { pub fn f(&self) {} }",
        ),
        ("tests/util/mod.rs", "pub fn t(x: crate::S) { x.f(); }"),
    ];
    assert_eq!(
        run_with(MANIFEST, &files, "f"),
        ["no: two crates give two answers"]
    );
    let one = [files[0], ("tests/util/mod.rs", files[2].1)];
    assert_eq!(run_with(MANIFEST, &one, "f"), ["tests/a.rs#f"]);
}

#[test]
fn a_doubt_about_a_trait_leaves_a_guess() {
    let text = with_s("use ext::Ext; fn t(x: S) { x.f(); }");
    assert_eq!(guesses(&text), 1);
}

#[test]
fn a_std_method_tells_the_type_of_a_closure_parameter() {
    for body in [
        "x.iter().map(|y| y.f());",
        "x.iter().enumerate().for_each(|(_, y)| y.f());",
        "x.iter().filter(|y| { y.f(); true }).next().unwrap().f();",
        "x.first().is_some_and(|y| { y.f(); true });",
        "x.iter().map(|y| y.me()).for_each(|y| y.f());",
        "let v: Vec<_> = x.iter().collect(); v[0].f();",
        "x.iter().collect::<Vec<_>>()[0].f();",
        "x.sort_by_key(|y| y.f());",
        "for (_, y) in x.iter().enumerate() { y.f(); }",
        "x.iter().map(|y| (1, y)).collect::<HashMap<_, _>>()[&1].f();",
        "x.iter().fold(0, |n, y| { y.f(); n });",
        "x.get(0).map(|y| y.f());",
    ] {
        let text = with_s(&format!(
            "use std::collections::HashMap; fn t(mut x: Vec<S>) {{ {body} }}"
        ));
        let all = run(&text, "f");
        assert!(!all.is_empty(), "{body}");
        assert!(all.iter().all(|t| t == "src/lib.rs#f"), "{body}: {all:?}");
    }
}

#[test]
fn a_trait_method_stands_before_the_closure_of_std() {
    let text = "trait My: Sized { fn map(self, g: fn(u8)) {} } impl<T> My for Vec<T> {}\n\
        fn t(x: Vec<S>) { x.map(|y| y.f()); }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn a_hole_in_a_type_does_not_name_a_trait() {
    let text = "use ext::Ext as _; fn t(x: S) { let v: Vec<_> = Vec::<u8>::new(); x.f(); }";
    assert_eq!(exact(&with_s(text)), 0);
}

#[test]
fn an_unknown_iterator_type_does_not_rule_out_an_impl() {
    let text = "pub struct W<T>(pub T);\n\
        impl W<std::slice::Iter<'static, u8>> { pub fn f(&self) {} }\n\
        impl W<u8> { pub fn f(&self) {} }\n\
        fn t(v: &'static [u8]) { let x = W(v.iter()); x.f(); }";
    assert!(!run(text, "f").contains(&"src/lib.rs#f~2".to_string()));
}

#[test]
fn an_import_of_a_crate_stands_beside_an_unknown_macro() {
    let lib = ("src/lib.rs", S);
    let test = "use app::S; ext::weird! {} fn t() { S::new(); }";
    let found = run_with(MANIFEST, &[lib, ("tests/a.rs", test)], "new");
    assert_eq!(found, ["src/lib.rs#new"]);
    let own = "mod app {} use app::S; ext::weird! {} fn t() { S::new(); }";
    let found = run_with(MANIFEST, &[lib, ("tests/a.rs", own)], "new");
    assert!(found[0].starts_with("no: "), "{found:?}");
    // A `use` in a block sees the names of the module around it.
    let block = "mod app { pub struct S; impl S { pub fn new() -> S { S } } }\n\
        fn t() { use app::S; S::new(); }";
    let found = run_with(MANIFEST, &[lib, ("tests/a.rs", block)], "new");
    assert_eq!(found, ["tests/a.rs#new"]);
}

#[test]
fn a_trait_in_scope_gives_a_guess_for_an_unknown_receiver() {
    let text = "trait Tr { fn f(&self); } fn t() { ext::make().f(); }";
    assert_eq!(guesses(text), 1);
    let none = "mod m { pub trait Tr { fn f(&self); } } fn t() { ext::make().f(); }";
    assert_eq!(guesses(none), 0);
}

#[test]
fn a_macro_with_no_code_in_it_gives_no_link() {
    for body in [
        "cfg!(not(f()))",
        "cfg!(any(f, not(f)))",
        "stringify!(f())",
        "std::stringify!(f())",
        "offset_of!(f(), a)",
        "assert_matches!(1, f())",
    ] {
        let text = format!("fn f() {{}} fn t() {{ {body}; }}");
        assert!(
            run(&text, "f").iter().all(|t| t.starts_with("no: ")),
            "{body}"
        );
        assert_eq!(guesses(&text), 0, "{body}");
    }
}

/// The calls to `f` in a file that no Cargo package holds: exact or not.
fn alone(text: &str) -> Vec<bool> {
    let found = run_with("", &[("a.rs", text)], "f");
    assert!(!found.is_empty(), "the program has no call to `f`: {text}");
    found.iter().map(|t| t == "a.rs#f").collect()
}

#[test]
fn a_file_without_a_package_links_what_it_holds() {
    for body in [
        "fn t(x: S) { x.f(); }",
        "fn t(x: &S) { x.f(); }",
        "fn t(x: Option<S>) { x.unwrap().f(); }",
        "fn t() { S::new().me().f(); }",
        "fn t(x: S) { S::f(&x); }",
        "use std::fmt; fn t(x: S) { x.f(); }",
        "struct P { s: S } fn t(p: P) { p.s.f(); }",
    ] {
        assert_eq!(alone(&with_s(body)), [true], "{body}");
    }
    assert_eq!(alone("mod m { pub fn f() {} } fn t() { m::f(); }"), [true]);
}

#[test]
fn a_file_without_a_package_can_miss_a_trait() {
    // Each of these names can bring a trait with a method `f(self)`.
    for import in [
        "use super::*;",
        "use crate::x::Y;",
        "use ext::Ext;",
        "use core::x::Y;",
    ] {
        let text = with_s(&format!("{import} fn t(x: S) {{ x.f(); }}"));
        assert_eq!(alone(&text), [false], "{import}");
    }
    // The compiler tries `&self` first here, so no trait comes before it.
    let text = with_s("use super::*; fn t(x: &S) { x.f(); }");
    assert_eq!(alone(&text), [true]);
}

#[test]
fn a_file_without_a_package_can_miss_an_impl() {
    // Another file can hold `impl S { pub fn f(&self) }`, which comes first.
    let own = "pub struct S; trait Tr { fn f(&self); } impl Tr for S { fn f(&self) {} }\n";
    for body in [
        "fn t(x: S) { x.f(); }",
        "fn t(x: &S) { x.f(); }",
        "fn t(x: S) { S::f(&x); }",
    ] {
        assert_eq!(alone(&format!("{own}{body}")), [false], "{body}");
        assert_eq!(exact(&format!("{own}{body}")), 1, "{body}");
    }
    // Another file can hold the `impl` for the case that this one leaves out.
    for own in [
        "pub struct S; impl S { #[cfg(any())] pub fn f(&self) {} }",
        "pub struct S; #[cfg(any())] impl S { pub fn f(&self) {} }",
    ] {
        for body in ["fn t(x: S) { x.f(); }", "fn t(x: S) { S::f(&x); }"] {
            assert_eq!(alone(&format!("{own} {body}")), [false], "{own} {body}");
            assert_eq!(exact(&format!("{own} {body}")), 1, "{own} {body}");
        }
    }
    // Another file can hold the `Deref` that gives a field with this name.
    let field = "mod m { pub struct D { s: super::S } } fn t(d: m::D) { d.s.f(); }";
    assert_eq!(alone(&with_s(field)), [false]);
    // Another file can hold a `clone` that gives another type.
    let clone = "#[derive(Clone)] pub struct C; impl C { pub fn f(&self) {} }\n\
        fn t(x: C) { x.clone().f(); }";
    assert_eq!(alone(clone), [false]);
    assert_eq!(exact(clone), 1);
}

#[test]
fn a_path_from_the_crate_root_needs_a_package() {
    let text = "mod m { pub fn f() {} } fn t() { crate::m::f(); }";
    assert_eq!(alone(text), [false]);
    assert_eq!(exact(text), 1);
}
