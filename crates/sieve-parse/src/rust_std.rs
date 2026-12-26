//! The names of the Rust standard library. `rust_std.txt` holds them, and
//! `scripts/gen-rust-std.py` writes that file. A path that is not in the
//! table is not known, and then no exact link depends on it.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::types::Form;

const TEXT: &str = include_str!("rust_std.txt");

/// What a path of the standard library names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StdKind {
    Mod,
    Type,
    Trait,
}

/// A method of a trait or a type, with its receiver form.
type Methods = Vec<(&'static str, Form)>;

#[derive(Default)]
pub struct StdTable {
    /// A path to its kind and its main path. The two namespaces of one name
    /// never hold two of these kinds.
    paths: HashMap<String, (StdKind, &'static str)>,
    /// The traits of each module, by main path.
    traits: HashMap<&'static str, Vec<&'static str>>,
    methods: HashMap<&'static str, Methods>,
    own: HashMap<&'static str, Methods>,
    preludes: HashMap<u16, HashMap<&'static str, (StdKind, &'static str)>>,
    macros: Vec<&'static str>,
}

/// The table, read once.
pub fn table() -> &'static StdTable {
    static TABLE: OnceLock<StdTable> = OnceLock::new();
    TABLE.get_or_init(StdTable::read)
}

fn method_list(words: &[&'static str]) -> Methods {
    words
        .iter()
        .filter_map(|w| {
            let (name, form) = w.split_once('/')?;
            let form = match form {
                "v" => Form::Value,
                "r" => Form::Ref,
                "m" => Form::RefMut,
                "t" => Form::Typed,
                _ => Form::None,
            };
            Some((name, form))
        })
        .collect()
}

impl StdTable {
    fn read() -> Self {
        let mut t = Self::default();
        // A main path needs a `&'static str`, so the names come from here.
        let mut main: HashMap<String, &'static str> = HashMap::new();
        for line in TEXT.lines() {
            let words: Vec<&'static str> = line.split(' ').collect();
            if let ["methods", path, ..] = words[..] {
                main.insert(path.to_string(), path);
            }
            for w in &words {
                if let Some((_, path)) = w.split_once('=') {
                    main.insert(path.to_string(), path);
                }
            }
        }
        let mut main_of = |path: String| -> &'static str {
            main.entry(path.clone())
                .or_insert_with(|| Box::leak(path.into_boxed_str()))
        };
        for root in ["std", "core", "alloc"] {
            t.paths.insert(root.to_string(), (StdKind::Mod, root));
        }
        for line in TEXT.lines() {
            let words: Vec<&'static str> = line.split(' ').collect();
            let [head, scope, names @ ..] = &words[..] else {
                continue;
            };
            let kind = match *head {
                "mod" => StdKind::Mod,
                "type" => StdKind::Type,
                "trait" => StdKind::Trait,
                "methods" => {
                    t.methods
                        .entry(scope)
                        .or_default()
                        .extend(method_list(names));
                    continue;
                }
                "own" => {
                    t.own.entry(scope).or_default().extend(method_list(names));
                    continue;
                }
                "macros" => {
                    t.macros.extend(&words[1..]);
                    continue;
                }
                "prelude" => {
                    let Ok(year) = scope.parse() else { continue };
                    let names = names.iter().filter_map(|w| w.split_once('='));
                    let list: Vec<_> = names.collect();
                    t.preludes.entry(year).or_default().extend(
                        list.into_iter()
                            .map(|(name, path)| (name, (StdKind::Type, path))),
                    );
                    continue;
                }
                _ => continue,
            };
            for name in names {
                let (name, path) = match name.split_once('=') {
                    Some((name, path)) => (name, path),
                    None => (*name, main_of(format!("{scope}::{name}"))),
                };
                t.paths.insert(format!("{scope}::{name}"), (kind, path));
                if kind == StdKind::Trait {
                    t.traits.entry(scope).or_default().push(path);
                }
            }
        }
        let methods = &t.methods;
        for names in t.preludes.values_mut() {
            for (kind, path) in names.values_mut() {
                if methods.contains_key(path) {
                    *kind = StdKind::Trait;
                }
            }
        }
        t
    }

    /// What `path` names, with the main path of it.
    pub fn find(&self, path: &str) -> Option<(StdKind, &'static str)> {
        if let Some(hit) = self.paths.get(path) {
            return Some(*hit);
        }
        // The table lists `core` and `alloc` only where `std` differs.
        let rest = path
            .strip_prefix("core::")
            .or_else(|| path.strip_prefix("alloc::"))?;
        self.paths.get(&format!("std::{rest}")).copied()
    }

    /// The traits that a glob import of the module `path` brings.
    pub fn traits_of(&self, path: &str) -> &[&'static str] {
        self.traits.get(path).map_or(&[], Vec::as_slice)
    }

    /// The methods and associated functions of a trait, by main path.
    pub fn methods(&self, path: &str) -> &[(&'static str, Form)] {
        self.methods.get(path).map_or(&[], Vec::as_slice)
    }

    /// The methods that `Box`, `Rc` and `Arc` have of their own.
    pub fn own_methods(&self, path: &str) -> &[(&'static str, Form)] {
        self.own.get(path).map_or(&[], Vec::as_slice)
    }

    /// The names that each module of an edition sees without an import.
    pub fn prelude(&self, edition: u16) -> Option<&HashMap<&'static str, (StdKind, &'static str)>> {
        let year = match edition {
            ..2018 => return None,
            2018..2021 => 2018,
            2021..2024 => 2021,
            _ => 2024,
        };
        self.preludes.get(&year)
    }

    /// True for a macro that declares no item. `include!` can declare any.
    pub fn is_macro(&self, name: &str) -> bool {
        // The table has no macro of a module, such as `ptr::addr_of!`.
        let in_ptr = matches!(name, "addr_of" | "addr_of_mut");
        name != "include" && (in_ptr || self.macros.contains(&name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_path_gives_the_same_main_path() {
        let t = table();
        let vec = Some((StdKind::Type, "std::vec::Vec"));
        assert_eq!(t.find("std::vec::Vec"), vec);
        assert_eq!(t.find("alloc::vec::Vec"), vec);
        assert_eq!(t.prelude(2021).unwrap().get("Vec").copied(), vec);
        let write = Some((StdKind::Trait, "std::io::Write"));
        assert_eq!(t.find("std::io::prelude::Write"), write);
        assert!(t.traits_of("std::io::prelude").contains(&"std::io::Write"));
        assert_eq!(t.find("std::io"), Some((StdKind::Mod, "std::io")));
    }

    #[test]
    fn a_name_that_is_not_in_the_table_is_not_known() {
        assert_eq!(table().find("std::io::NoSuchTrait"), None);
        assert_eq!(table().find("std::mem::swap"), None);
        assert!(table().prelude(2015).is_none());
    }

    #[test]
    fn a_trait_has_its_methods_with_their_forms() {
        let t = table();
        assert!(t
            .methods("std::fmt::Write")
            .contains(&("write_str", Form::RefMut)));
        assert!(t
            .methods("std::default::Default")
            .contains(&("default", Form::None)));
        assert!(t
            .methods("std::iter::Iterator")
            .contains(&("map", Form::Value)));
        let prelude = t.prelude(2018).unwrap();
        assert_eq!(prelude["Iterator"].0, StdKind::Trait);
        assert!(!prelude.contains_key("TryFrom"));
        assert!(t.prelude(2021).unwrap().contains_key("TryFrom"));
        assert!(t
            .own_methods("std::boxed::Box")
            .contains(&("downcast", Form::Value)));
        assert!(t.is_macro("matches"));
    }
}
