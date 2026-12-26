//! `callers` marks a guessed link in its text, its answer line and its JSON.

mod support;

use std::path::Path;
use support::{sieve_command, TempDir};

/// Runs the built binary in `repo` with `home` as `HOME`, and returns stdout.
fn sieve(repo: &Path, home: &Path, args: &[&str]) -> String {
    let out = sieve_command()
        .args(args)
        .current_dir(repo)
        .env("HOME", home)
        .output()
        .expect("the binary runs");
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_call_through_an_unrelated_package_is_a_guess() {
    let root = TempDir::new("callers-guess");
    let (repo, home) = (root.join("repo"), root.join("home"));
    for dir in [repo.join("a"), repo.join("b"), home.clone()] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    std::fs::write(
        repo.join("b/other.js"),
        "function whole2(x) { return x + 1; }\nmodule.exports = whole2;\n",
    )
    .expect("write");
    std::fs::write(
        repo.join("a/g.js"),
        "const whole2 = require(\"unrelated-pkg\");\nfunction run(x) {\n  return whole2(x);\n}\nmodule.exports = { run };\n",
    )
    .expect("write");
    sieve(&repo, &home, &["build"]);

    let text = sieve(&repo, &home, &["callers", "whole2"]);
    let row = text
        .lines()
        .find(|l| l.contains("run  fn  a/g.js"))
        .expect("the caller row");
    assert!(row.ends_with(" \u{b7} guess"), "{text}");
    let last = text.lines().last().expect("an answer line");
    assert!(last.starts_with("\u{1f3af} 1 guessed callers"), "{text}");

    let json = sieve(&repo, &home, &["callers", "whole2", "--json"]);
    assert!(json.contains("\"confidence\": \"inferred\""), "{json}");
}
