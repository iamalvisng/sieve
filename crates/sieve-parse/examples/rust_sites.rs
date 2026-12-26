//! Prints each call in the Rust code of a repo with its target, or the
//! reason it has none. The last column is the reason for a guess:
//! `cargo run --example rust_sites -- <repo>`.

use sieve_parse::build::{build_graph_with_raw, rust_packages_of};
use std::path::Path;

fn main() -> std::io::Result<()> {
    let root = std::env::args().nth(1).unwrap_or_else(|| ".".to_string());
    let root = Path::new(&root);
    let (graph, raw) = build_graph_with_raw(root, Path::new("sieve"))?;
    let (packages, crates) = rust_packages_of(root, Path::new("sieve"))?;
    let start = std::time::Instant::now();
    let sites = sieve_parse::rust_link::sites(&raw, &packages, Some(&crates));
    eprintln!("solved in {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
    let spans: std::collections::HashMap<&str, &str> = graph
        .nodes
        .iter()
        .map(|n| (n.id.as_str(), n.span.as_str()))
        .collect();
    for s in sites {
        let kind = if s.method { "method" } else { "path" };
        let (mark, end) = match &s.target {
            Ok(t) => ("ok", t.as_str()),
            Err(why) => ("no", *why),
        };
        let (mark, end) = match (&s.target, &s.guess) {
            (Err(_), Some(g)) => ("guess", g.as_str()),
            _ => (mark, end),
        };
        let span = spans.get(end).copied().unwrap_or("");
        println!(
            "{}:{}\t{}\t{kind}\t{mark}\t{end}\t{}\t{span}\t{}",
            s.file,
            s.line,
            s.name,
            s.source,
            s.target.as_ref().err().unwrap_or(&"")
        );
    }
    Ok(())
}
