mod support;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use serde_json::Value;

use support::TempDir;

const FILES: [(&str, &str); 7] = [
    (
        "src/store.rs",
        "pub struct Store;\n\nimpl Store {\n    pub fn update_all(&self, rows: &[u32]) -> usize {\n        rows.len()\n    }\n}\n",
    ),
    (
        "src/job.rs",
        "use crate::store::Store;\n\npub fn refresh(store: &Store, rows: &[u32]) {\n    store.update_all(&rows);\n}\n",
    ),
    (
        "web/Widget.tsx",
        "export function Widget() {\n  return <div />;\n}\n",
    ),
    (
        "web/App.tsx",
        "import { Widget } from \"@missing/widget\";\n\nexport function App() {\n  return <Widget />;\n}\n",
    ),
    (
        "lib/defs.ts",
        "export function Bar() {\n  return 1;\n}\n\nexport function bar() {\n  return 2;\n}\n",
    ),
    (
        "lib/use.ts",
        "export function go(a: any, b: any) {\n  a.Bar();\n  b.bar();\n}\n",
    ),
    ("lib/lone.ts", "export function lonely() {\n  return 3;\n}\n"),
];

fn built_repo() -> TempDir {
    let temp = TempDir::new("callers-unlinked");
    for (path, text) in FILES {
        let full = temp.path.join(path);
        fs::create_dir_all(full.parent().expect("parent dir")).expect("create dir");
        fs::write(full, text).expect("write fixture file");
    }
    let output = support::sieve_command()
        .args(["build", "."])
        .current_dir(&temp.path)
        .output()
        .expect("run sieve build");
    assert_eq!(output.status.code(), Some(0));
    temp
}

fn callers(root: &Path, args: &[&str]) -> String {
    let output = support::sieve_command()
        .arg("callers")
        .args(args)
        .arg(".")
        .arg("--no-refresh")
        .current_dir(root)
        .output()
        .expect("run sieve callers");
    assert_eq!(output.status.code(), Some(0), "{args:?}");
    String::from_utf8(output.stdout).expect("utf-8 stdout")
}

fn mcp_callers(root: &Path, symbol: &str) -> String {
    let home = TempDir::new("callers-unlinked-home");
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#;
    let call = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"sieve_callers","arguments":{{"symbol":"{symbol}"}}}}}}"#
    );
    let input = format!("{init}\n{call}\n");
    let mut child = support::sieve_command()
        .arg("mcp")
        .env("HOME", &home.path)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sieve mcp");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(input.as_bytes())
        .expect("write requests");
    let output = child.wait_with_output().expect("wait for sieve mcp");
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|reply| reply["id"] == 2)
        .and_then(|reply| {
            reply["result"]["content"][0]["text"]
                .as_str()
                .map(String::from)
        })
        .expect("callers reply text")
}

fn note_and_last(answer: &str) -> (Vec<&str>, &str) {
    let lines: Vec<&str> = answer.lines().collect();
    let first = lines
        .iter()
        .position(|l| l.contains("not linked —"))
        .expect("first note line");
    let last = lines.len() - 1;
    (lines[first..last].to_vec(), lines[last])
}

#[test]
fn unlinked_uses_in_every_answer_form() {
    let repo = built_repo();
    let root = repo.path.as_path();

    let rust = callers(root, &["update_all"]);
    assert_eq!(
        rust,
        "update_all  fn  src/store.rs:4-6\n\
         no callers found — the index has no incoming links for this symbol. Check the name, or run sieve find update_all\n\
         \n\
         1 use of update_all is not linked — the index cannot prove its target, so this answer can be incomplete\n\
         \x20 src/job.rs:4  store.update_all(&rows);\n\
         \u{1f3af} 1 use not linked\n"
    );
    assert!(!rust.contains("0 exact callers"));

    let tsx = callers(root, &["Widget"]);
    assert!(
        tsx.contains("  web/App.tsx:4  return <Widget />;\n"),
        "{tsx}"
    );
    assert!(tsx.ends_with("\u{1f3af} 1 use not linked\n"), "{tsx}");
    assert!(!tsx.contains("0 exact callers"));

    let upper = callers(root, &["Bar"]);
    assert!(upper.contains("1 use of Bar is not linked"), "{upper}");
    assert!(upper.contains("  lib/use.ts:2  a.Bar();\n"), "{upper}");
    assert!(!upper.contains("b.bar()"), "{upper}");
    assert!(!upper.contains("use of bar"), "{upper}");

    let dotted = callers(root, &["Store.update_all"]);
    assert!(
        dotted.contains("1 use of update_all is not linked"),
        "{dotted}"
    );
    assert!(dotted.contains("  src/job.rs:4  store.update_all(&rows);\n"));

    let out = callers(root, &["update_all", "--direction", "out"]);
    assert!(!out.contains("not linked"), "{out}");

    let json: Value =
        serde_json::from_str(&callers(root, &["update_all", "--json"])).expect("json answer");
    let unlinked = &json["unlinked"];
    assert_eq!(unlinked["name"], "update_all");
    assert_eq!(unlinked["count"], 1);
    assert_eq!(unlinked["files"], 1);
    assert_eq!(unlinked["filesNotChecked"], 0);
    assert_eq!(unlinked["definitions"], 1);
    assert_eq!(unlinked["uses"][0]["path"], "src/job.rs");
    assert_eq!(unlinked["uses"][0]["line"], 4);
    assert_eq!(unlinked["uses"][0]["text"], "store.update_all(&rows);");
    let keys: Vec<&String> = json.as_object().expect("object").keys().collect();
    assert_eq!(keys.last().map(|k| k.as_str()), Some("unlinked"));

    let lone: Value =
        serde_json::from_str(&callers(root, &["lonely", "--json"])).expect("json answer");
    assert!(lone.get("unlinked").is_none(), "{lone}");

    for symbol in ["update_all", "Widget"] {
        let cli = callers(root, &[symbol]);
        let mcp = mcp_callers(root, symbol);
        assert_eq!(note_and_last(&cli), note_and_last(&mcp), "{symbol}");
    }
}
