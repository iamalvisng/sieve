//! Turns the facts of all Rust files into exact `calls` links.
//!
//! A link exists only when the compiler rules give one target, in each
//! crate that the file is part of.

use std::collections::{HashMap, HashSet};

use sieve_core::{Confidence, Edge, Relation};

use crate::extract::{RawEdge, RustRec};
use crate::pack::from_text;
use crate::rust_crates::{CrateSource, FarCrates};
use crate::rust_infer::{Engine, Mode, Site, Solver};
use crate::rust_tree::RustPackage;
use crate::rust_world::World;
use crate::types::{Bodies, Decls};

/// One call in a Rust file, with its target or the reason it has none.
pub struct RustSite {
    pub file: String,
    pub line: u32,
    /// The graph node around the call.
    pub source: String,
    pub name: String,
    /// True for `x.f()`, false for `f()` and `T::f()`.
    pub method: bool,
    pub target: Result<String, &'static str>,
    /// The target that the rules give when a doubt about traits is ignored.
    pub guess: Option<String>,
}

/// Reads the declarations and the packed bodies of each Rust file.
fn read_facts(raw: &[RawEdge]) -> (Vec<(&str, Decls)>, Vec<Bodies>) {
    let mut facts = Vec::new();
    let mut all = Vec::new();
    for e in raw {
        let Some(RustRec::Types { decls, bodies }) = &e.rust else {
            continue;
        };
        if let (Some(d), Some(b)) = (from_text(decls), from_text(bodies)) {
            facts.push((e.file.as_str(), d));
            all.push(b);
        }
    }
    (facts, all)
}

/// Finds the target of each call in each Rust file of the repo.
/// `source` holds the crates outside the repo; without it they are unknown.
pub fn sites(
    raw: &[RawEdge],
    packages: &[RustPackage],
    source: Option<&CrateSource>,
) -> Vec<RustSite> {
    let (facts, bodies) = read_facts(raw);
    if facts.is_empty() {
        return Vec::new();
    }
    let names = bodies.iter().flat_map(|b: &Bodies| &b.names);
    let far = source.map_or_else(FarCrates::default, |s| {
        let near = facts.iter().flat_map(|(_, d)| &d.names);
        let near: HashSet<&str> = near.chain(names.clone()).map(String::as_str).collect();
        s.load(packages, |n| near.contains(n))
    });
    let world = World::build(&facts, packages, &far, names);
    let engine = Engine::new(&world);
    // The instances of each file, so that one thread reads a file once.
    let mut files: Vec<Vec<u32>> = vec![Vec::new(); world.files.len()];
    for (i, inst) in world.insts.iter().enumerate() {
        files[inst.file as usize].push(i as u32);
    }
    let exact = Solver::new(&engine, Mode::Exact);
    let guess = Solver::new(&engine, Mode::Guess);
    let mut out = Vec::new();
    for (f, insts) in files.iter().enumerate().take(bodies.len()) {
        if insts.is_empty() {
            continue;
        }
        let path = world.files[f].path;
        let mut found = solve_file(&exact, &world, path, insts, &bodies[f]);
        let all = solve_file(&guess, &world, path, insts, &bodies[f]);
        for (s, g) in found.iter_mut().zip(all) {
            if s.target.is_err() {
                s.guess = g.target.ok();
            }
        }
        out.append(&mut found);
    }
    out
}

fn solve_file(
    solver: &Solver,
    world: &World,
    path: &str,
    insts: &[u32],
    bodies: &Bodies,
) -> Vec<RustSite> {
    let target = |engine: &Site| -> Result<String, &'static str> {
        let f = engine.target?;
        let decl = world.fn_decl(f);
        if decl.id.is_empty() {
            return Err("the function has no graph node");
        }
        Ok(format!(
            "{}{}",
            world.file_of(world.fns[f as usize]).path,
            decl.id
        ))
    };
    let mut found: Vec<RustSite> = Vec::new();
    let mut place: HashMap<u32, usize> = HashMap::new();
    for (n, inst) in insts.iter().enumerate() {
        for s in solver.solve(*inst, bodies) {
            let t = target(&s);
            match place.get(&s.expr) {
                Some(i) => {
                    if found[*i].target != t {
                        found[*i].target = Err("two crates give two answers");
                    }
                }
                None => {
                    place.insert(s.expr, found.len());
                    let source = &bodies.bodies[s.body as usize].source;
                    found.push(RustSite {
                        file: path.to_string(),
                        line: s.line,
                        source: format!("{path}{source}"),
                        name: bodies.names[s.name as usize].clone(),
                        method: s.method,
                        guess: None,
                        // The crates before this one had no such call.
                        target: if n == 0 {
                            t
                        } else {
                            Err("two crates give two answers")
                        },
                    });
                }
            }
        }
    }
    found
}

/// What the engine knows about the call `name` on one line.
pub(crate) enum Found<'a> {
    Link(&'a str, Confidence),
    /// Each such call runs code that is no function of the repo.
    Outside,
    Unknown,
}

/// The calls of all Rust files, by place.
#[derive(Default)]
pub(crate) struct RustCalls {
    sites: Vec<RustSite>,
    /// The function calls and path calls of a line. A method call has no
    /// raw edge of its own.
    by_place: HashMap<(String, u32), Vec<usize>>,
}

/// The reasons that rule out a function of the repo with the same name.
const OUTSIDE: [&str; 4] = [
    "std function",
    "external function",
    "renamed import",
    "call of a value",
];

impl RustSite {
    fn link(&self) -> Option<(&str, Confidence)> {
        match (&self.target, &self.guess) {
            (Ok(t), _) => Some((t, Confidence::Extracted)),
            (_, Some(t)) => Some((t, Confidence::Inferred)),
            _ => None,
        }
    }
}

impl RustCalls {
    pub fn build(raw: &[RawEdge], packages: &[RustPackage], source: Option<&CrateSource>) -> Self {
        let sites = sites(raw, packages, source);
        let mut by_place: HashMap<(String, u32), Vec<usize>> = HashMap::new();
        for (i, s) in sites.iter().enumerate().filter(|(_, s)| !s.method) {
            let key = (s.file.clone(), s.line);
            by_place.entry(key).or_default().push(i);
        }
        RustCalls { sites, by_place }
    }

    pub fn find(&self, file: &str, line: u32, name: &str) -> Found<'_> {
        let here = self.by_place.get(&(file.to_string(), line));
        let here = here.into_iter().flatten().map(|i| &self.sites[*i]);
        let here: Vec<&RustSite> = here.filter(|s| s.name == name).collect();
        if let Some((t, c)) = here.iter().find_map(|s| s.link()) {
            return Found::Link(t, c);
        }
        let outside = |s: &&RustSite| s.target.as_ref().is_err_and(|w| OUTSIDE.contains(w));
        if !here.is_empty() && here.iter().all(outside) {
            return Found::Outside;
        }
        Found::Unknown
    }

    /// Adds one exact link for each call with a proven target, and a guess
    /// for each call with only a doubt about traits. A link that is already
    /// there becomes exact when it is proven.
    pub fn add_links(&self, edges: &mut Vec<Edge>) {
        let mut at: HashMap<(String, String), usize> = edges
            .iter()
            .enumerate()
            .filter(|(_, e)| e.relation == Relation::Calls)
            .map(|(i, e)| ((e.source.clone(), e.target.clone()), i))
            .collect();
        for s in &self.sites {
            let Some((target, confidence)) = s.link() else {
                continue;
            };
            let key = (s.source.clone(), target.to_string());
            if let Some(i) = at.get(&key) {
                if confidence == Confidence::Extracted {
                    edges[*i].confidence = confidence;
                }
                continue;
            }
            edges.push(Edge {
                source: key.0.clone(),
                target: key.1.clone(),
                relation: Relation::Calls,
                confidence,
            });
            at.insert(key, edges.len() - 1);
        }
    }
}

/// The raw edge that carries a record of a whole file.
pub fn record_edge(path: &str, rec: RustRec) -> RawEdge {
    RawEdge {
        source: path.to_string(),
        relation: Relation::Imports,
        file: path.to_string(),
        target_id: None,
        specifier: None,
        name: None,
        via_member: false,
        recv_type: None,
        arg_count: None,
        kinds: None,
        implicit_self: false,
        direct_export: false,
        import_name: None,
        default_export: false,
        reexport: None,
        ns_export: false,
        by_value: false,
        rust: Some(rec),
        py: None,
        go: None,
        java: None,
        cs: None,
        kt: None,
    }
}

#[cfg(test)]
#[path = "rust_link_tests.rs"]
mod tests;
