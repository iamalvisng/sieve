//! Links from a JSX tag to the component that it names.

use crate::ts_modules::TsModules;
use crate::Extractor;
use sieve_core::{Confidence, Relation};
use std::path::Path;

/// The `calls` links of `files`, each exact.
fn links(files: &[(&str, &str)]) -> Vec<String> {
    let found = all_links(files);
    assert!(!found.iter().any(|l| l.ends_with(" guess")), "{found:?}");
    found
}

/// Builds the links of `files` and gives the `calls` links as
/// `source -> target`. A config file gives module facts only.
fn all_links(files: &[(&str, &str)]) -> Vec<String> {
    let mut extractor = Extractor::new().expect("grammars");
    let (mut nodes, mut raw, mut configs) = (Vec::new(), Vec::new(), Vec::new());
    for (path, text) in files {
        let Some(lang) = sieve_core::lang::lang_for_path(Path::new(path)) else {
            configs.push((path.to_string(), text.to_string()));
            continue;
        };
        nodes.push(crate::build::generic_file_node(path, text));
        let (n, r) = extractor.extract_file(path, text, lang.grammar);
        nodes.extend(n);
        raw.extend(r);
    }
    let ts = TsModules::build(
        configs,
        Some(&["packages/*".to_string(), "apps/*".to_string()]),
    );
    let edges = crate::resolve::resolve_edges_with_context(&nodes, &raw, &[], &[], None, &ts);
    edges
        .iter()
        .filter(|e| e.relation == Relation::Calls)
        .map(|e| {
            let exact = e.confidence == Confidence::Extracted;
            let mark = if exact { "" } else { " guess" };
            format!("{} -> {}{mark}", e.source, e.target)
        })
        .collect()
}

/// The links of one file `a.tsx`, with no path.
fn alone(text: &str) -> Vec<String> {
    let found = links(&[("a.tsx", text)]);
    found.iter().map(|l| l.replace("a.tsx#", "")).collect()
}

/// The target of `<Button />` in the function `P` of `p.tsx`, which starts
/// with the `import` line, when `files` are in the repo.
fn from(import: &str, files: &[(&str, &str)]) -> Vec<String> {
    let page = format!("{import}\nexport function P() {{ return <Button />; }}\n");
    let mut all = files.to_vec();
    all.push(("p.tsx", &page));
    let start = "p.tsx#P -> ";
    let found = links(&all);
    let of_page = found.iter().filter_map(|l| l.strip_prefix(start));
    of_page.map(str::to_string).collect()
}

const BUTTON: &str = "export function Button() { return <b />; }\n";

#[test]
fn a_tag_links_to_the_component_of_the_file() {
    for def in [
        "function Row() { return <tr />; }",
        "const Row = () => <tr />;",
        "class Row extends C { render() { return <tr />; } }",
        "const Row = memo(() => <tr />);",
        "const Row = React.forwardRef<T, P>((props, ref) => <tr />);",
        "const Row = styled.tr`x`;",
        "const Row = styled(Base)<Props>`x`;",
        "const Row = styled.tr<{ a?: number }>`x`;",
        "const Row = connect(state)(Base);",
        "const Row = Table.Row;",
        "const Row = BaseRow;",
        "const Row = forwardRef(Inner) as RowType;",
        "const Row = factory<F>((props) => { return <tr />; });",
        "const Row = ui.create(function (props) { return <tr />; });",
    ] {
        let found = alone(&format!(
            "{def}\nfunction P() {{ return <Row a={{1}}>x</Row>; }}\n"
        ));
        assert_eq!(found, ["P -> Row"], "{def}");
    }
}

#[test]
fn a_tag_with_no_component_of_its_own_gives_no_link() {
    let row = "function Row() { return <tr />; }\nfunction row() {}\n";
    for body in [
        // An HTML element.
        "function P() { return <row />; }",
        // A component that the caller gives.
        "function P({ Row }) { return <Row />; }",
        "function P({ as: Row = 'tr' }) { return <Row />; }",
        "const P = ({ icon: Row }) => <Row />;",
        "function P(list) { return list.map((Row) => <Row />); }",
        "function P(list) { return list.map(({ Row }) => <Row />); }",
        // A value that no function defines.
        "function P(a) { const Row = a ? A : B; return <Row />; }",
        "function P(a) { const { Row } = a; return <Row />; }",
        "function P(a) { for (const Row of a) { x(<Row />); } }",
        "function P(a) { try {} catch (Row) { return <Row />; } }",
        // A member that is no export.
        "function P() { return <Row.Cell />; }",
    ] {
        assert!(alone(&format!("{row}{body}\n")).is_empty(), "{body}");
    }
    // A type or a default value does not bind the name.
    let typed = "const P = ({ a = Row }: Props<typeof Row>) => <Row />;";
    assert_eq!(alone(&format!("{row}{typed}\n")), ["P -> Row"]);
    // Not a component: a constant, a schema, a value of another call.
    for def in [
        "const ROW_A = memo(x);",
        "const RowSchema = Schema;",
        "const Row = make(x);",
        "const Row = make(() => x);",
    ] {
        let name = def.split(' ').nth(1).expect("name");
        assert!(alone(&format!("{def}\nfunction P() {{ return <{name} />; }}\n")).is_empty());
    }
}

#[test]
fn the_nearest_component_of_a_name_wins() {
    let text = "function Row() {}\n\
        function P() { const Row = () => <tr />; return <Row />; }\n\
        function Q() { if (a) { function Row() {} return <Row />; } return <Row />; }\n";
    assert_eq!(alone(text), ["P -> P.Row", "Q -> Q.Row", "Q -> Row"]);
    // A local name of one function says nothing about another function.
    let other = "import { Row } from 'lib';\n\
        function P() { const Row = () => <tr />; return 1; }\nfunction Q() { return <Row />; }\n";
    assert!(alone(other).is_empty());
}

#[test]
fn an_import_links_to_the_export() {
    let to = |import: &str, file: &str| from(import, &[("ui/button.tsx", file)]);
    let button = ["ui/button.tsx#Button"];
    let named = "import { Button } from './ui/button';";
    assert_eq!(to(named, BUTTON), button);
    assert_eq!(
        to("import { Button as B } from './ui/button';", BUTTON),
        [""; 0]
    );
    for file in [
        "const Button = memo(() => <b />);\nexport { Button };\n",
        "export const Button = styled.b`x`;\n",
        "export class Button extends C {}\n",
        "function B() {}\nexport { B as Button };\nfunction Button() {}\n",
    ] {
        let name = if file.contains("B as") { "B" } else { "Button" };
        assert_eq!(to(named, file), [format!("ui/button.tsx#{name}")], "{file}");
    }
    let default = "import Button from './ui/button';";
    for file in [
        "export default function Button() {}\n",
        "class Button extends C {}\nexport default Button;\n",
        "function Button() {}\nexport default memo(Button);\n",
        "function Button() {}\nexport default connect(a)(withRouter(Button));\n",
        "function Button() {}\nexport default Object.assign(Button, { Group });\n",
    ] {
        assert_eq!(to(default, file), button, "{file}");
    }
    // The export is no component of the file.
    for file in [
        "export const Button = make();\n",
        "const x = 1;\nexport default x;\nfunction Button() {}\n",
        "function Button() {}\n",
    ] {
        assert!(to(named, file).is_empty(), "{file}");
        assert!(to(default, file).is_empty(), "{file}");
    }
}

#[test]
fn an_import_from_outside_the_repo_gives_no_link() {
    let own = [("ui/button.tsx", BUTTON)];
    assert!(from("import { Button } from 'antd';", &own).is_empty());
    assert!(from("import { Button } from './gone';", &own).is_empty());
    assert!(from("", &own).is_empty());
}

#[test]
fn a_barrel_and_a_namespace_lead_to_the_component() {
    let ui = ("ui/button.tsx", BUTTON);
    let button = ["ui/button.tsx#Button"];
    for barrel in [
        "export * from './button';\n",
        "export { Button } from './button';\n",
        "import { Button } from './button';\nexport { Button };\n",
    ] {
        let files = [ui, ("ui/index.ts", barrel)];
        assert_eq!(
            from("import { Button } from './ui';", &files),
            button,
            "{barrel}"
        );
    }
    let default = "import { Button } from './button';\nexport default Button;\n";
    let files = [ui, ("ui/index.ts", default)];
    assert_eq!(from("import Button from './ui';", &files), button);
    let page = "import * as ui from './ui/button';\nexport const P = () => <ui.Button />;\n";
    assert_eq!(
        links(&[ui, ("p.tsx", page)]),
        ["p.tsx#P -> ui/button.tsx#Button"]
    );
}

#[test]
fn an_alias_and_a_workspace_package_lead_to_the_component() {
    let ui = ("packages/ui/src/button.tsx", BUTTON);
    let button = ["packages/ui/src/button.tsx#Button"];
    let config = r#"{"compilerOptions": {"paths": {"@/*": ["./packages/ui/src/*"]}}}"#;
    let alias = "import { Button } from '@/button';";
    assert_eq!(from(alias, &[ui, ("tsconfig.json", config)]), button);
    assert!(from(alias, &[ui]).is_empty());
    let package = r#"{"name": "@acme/ui", "exports": {"./*": "./src/*.tsx"}}"#;
    let files = [
        ui,
        ("package.json", "{}"),
        ("packages/ui/package.json", package),
    ];
    assert_eq!(
        from("import { Button } from '@acme/ui/button';", &files),
        button
    );
    // The code of another platform is not the code of this import.
    let native = r#"{"name": "@acme/ui", "exports": {"./button":
        {"react-native": "./src/button.tsx", "default": "./dist/button.js"}}}"#;
    let files = [
        ui,
        ("package.json", "{}"),
        ("packages/ui/package.json", native),
    ];
    assert!(from("import { Button } from '@acme/ui/button';", &files).is_empty());
    // A plain call uses the same facts.
    let page = "import { Button } from '@/button';\nexport function P() { Button(); }\n";
    let files = [ui, ("tsconfig.json", config), ("p.ts", page)];
    assert_eq!(
        links(&files),
        ["p.ts#P -> packages/ui/src/button.tsx#Button"]
    );
}

#[test]
fn a_default_export_that_a_call_makes_keeps_its_guess() {
    let config = r#"{"compilerOptions": {"paths": {"@/*": ["./*"]}}}"#;
    let run = "function run() {}\nexport default trace({ a: 1 })(run);\n";
    let page = "import run from '@/run';\nexport function p() { run(); }\n";
    let files = [("run.ts", run), ("p.ts", page), ("tsconfig.json", config)];
    let found = all_links(&files);
    assert_eq!(
        found,
        ["run.ts -> run.ts#run", "p.ts#p -> run.ts#run guess"]
    );
}

#[test]
fn a_plain_call_is_no_guess_for_a_wrapped_component() {
    let page = "export function p() { throw Error('no'); }\n";
    let to = |file: &str| all_links(&[("ui/error.tsx", file), ("p.ts", page)]);
    assert!(to("export const Error = styled.p`x`;\n").is_empty());
    assert!(to("export const Error = Base.Error;\n").is_empty());
    // A function keeps its guess.
    let own = to("export const Error = (text) => <p />;\n");
    assert_eq!(own, ["p.ts#p -> ui/error.tsx#Error guess"]);
}

#[test]
fn a_js_file_with_jsx_links_its_tags() {
    let page = "import { Row } from './row';\nexport const P = () => <Row />;\n";
    let row = "export const Row = () => { return <tr></tr>; };\n";
    assert_eq!(
        links(&[("p.js", page), ("row.js", row)]),
        ["p.js#P -> row.js#Row"]
    );
}

#[test]
fn the_signature_of_a_wrapped_component_has_no_body() {
    let mut extractor = Extractor::new().expect("grammars");
    let text = "const A = memo(forwardRef<T>(({ a }, ref) => { return <b />; }));\n\
        const B = styled(A)<P>`color: red`;\nconst C = styled.b`color: red`;\n";
    let (nodes, _) = extractor.extract_file("a.tsx", text, "tsx");
    let signatures: Vec<_> = nodes.iter().filter_map(|n| n.signature.clone()).collect();
    assert_eq!(
        signatures,
        [
            "A = memo(forwardRef<T>(({ a }, ref)",
            "B = styled(A)<P>",
            "C = styled.b"
        ]
    );
}
