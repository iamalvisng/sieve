//! What the methods of the standard library give back and what they pass to a
//! closure, for the types that carry values of the repo.

use crate::rust_infer::{arg, reference, Ty, INT};
use crate::types::Form;

pub const OPTION: &str = "std::option::Option";
pub const RESULT: &str = "std::result::Result";
pub const VEC: &str = "std::vec::Vec";
/// Any iterator of the standard library. Its argument is the item.
pub const ITER: &str = "an iterator";
const DEQUE: &str = "std::collections::VecDeque";
pub const HASH_MAP: &str = "std::collections::HashMap";
pub const TREE_MAP: &str = "std::collections::BTreeMap";
const HASH_SET: &str = "std::collections::HashSet";
const TREE_SET: &str = "std::collections::BTreeSet";
/// The entry of a map, with the key and the value.
pub const ENTRY: &str = "a map entry";

fn hole() -> Ty {
    Ty::Unknown("std result")
}

fn option(t: Ty) -> Ty {
    Ty::Std(OPTION, vec![t])
}

fn iter(t: Ty) -> Ty {
    Ty::Std(ITER, vec![t])
}

fn shared(t: Ty) -> Ty {
    reference(false, t)
}

/// The type behind one `&`, for `cloned` and `copied`.
fn behind(t: Ty) -> Ty {
    match t {
        Ty::Ref(_, t) => *t,
        Ty::Unknown(_) => t,
        _ => hole(),
    }
}

/// The receiver form and the result of a method of a std type. The result is
/// unknown when it depends on an argument.
pub fn std_method(ty: &str, name: &str, a: &[Ty]) -> Option<(Form, Ty)> {
    use Form::{Ref, RefMut, Value};
    let (x, y) = (arg(a, 0), arg(a, 1));
    let both = |m: bool| Ty::Tuple(vec![shared(arg(a, 0)), reference(m, arg(a, 1))]);
    let pair = || Ty::Tuple(vec![arg(a, 0), arg(a, 1)]);
    let truth = || Ty::Prim("bool");
    let size = || Ty::Prim("usize");
    let same = || Ty::Std(ITER, vec![arg(a, 0)]);
    Some(match (ty, name) {
        (
            OPTION | RESULT,
            "unwrap" | "expect" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default",
        ) => (Value, x),
        (OPTION | RESULT, "iter") => (Ref, iter(shared(x))),
        (OPTION | RESULT, "iter_mut") => (RefMut, iter(reference(true, x))),
        (OPTION | RESULT, "into_iter") => (Value, iter(x)),
        (OPTION | RESULT, "map" | "and_then" | "map_or" | "map_or_else") => (Value, hole()),
        (OPTION | RESULT, "inspect") => (Value, Ty::Std(static_name(ty), a.to_vec())),
        (OPTION, "is_some_and" | "is_none_or") | (RESULT, "is_ok_and" | "is_err_and") => {
            (Value, truth())
        }
        (OPTION, "is_some" | "is_none") | (RESULT, "is_ok" | "is_err") => (Ref, truth()),
        (OPTION, "as_ref") => (Ref, option(shared(x))),
        (OPTION, "as_mut") => (RefMut, option(reference(true, x))),
        (OPTION, "as_deref") => (Ref, option(pointed(x, false))),
        (OPTION, "as_deref_mut") => (RefMut, option(pointed(x, true))),
        (OPTION, "take" | "replace") => (RefMut, option(x)),
        (OPTION, "get_or_insert_with" | "get_or_insert" | "insert") => (RefMut, reference(true, x)),
        (OPTION, "filter" | "or" | "or_else" | "xor") => (Value, option(x)),
        (OPTION, "cloned" | "copied") => (Value, option(behind(x))),
        (OPTION, "ok_or" | "ok_or_else") => (Value, Ty::Std(RESULT, vec![x, hole()])),
        (RESULT, "ok") => (Value, option(x)),
        (RESULT, "err") => (Value, option(y)),
        (RESULT, "unwrap_err" | "expect_err") => (Value, y),
        (RESULT, "as_ref") => (Ref, Ty::Std(RESULT, vec![shared(x), shared(y)])),
        (RESULT, "as_mut") => {
            let list = vec![reference(true, x), reference(true, y)];
            (RefMut, Ty::Std(RESULT, list))
        }
        (RESULT, "map_err" | "or_else") => (Value, Ty::Std(RESULT, vec![x, hole()])),

        (VEC | DEQUE, "into_iter") => (Value, iter(x)),
        (VEC, "pop") | (DEQUE, "pop_front" | "pop_back") => (RefMut, option(x)),
        (VEC, "remove" | "swap_remove") => (RefMut, x),
        (VEC | DEQUE, "drain") => (RefMut, iter(x)),
        (VEC, "retain" | "retain_mut" | "dedup_by_key" | "dedup_by") => {
            (RefMut, Ty::Tuple(Vec::new()))
        }
        (DEQUE, "front" | "back") => (Ref, option(shared(x))),
        (DEQUE, "front_mut" | "back_mut") => (RefMut, option(reference(true, x))),
        ("slice" | DEQUE, "iter") => (Ref, iter(shared(x))),
        ("slice" | DEQUE, "iter_mut") => (RefMut, iter(reference(true, x))),
        ("slice", "first" | "last") => (Ref, option(shared(x))),
        ("slice", "first_mut" | "last_mut") => (RefMut, option(reference(true, x))),
        ("slice", "get") => (Ref, hole()),
        ("slice", "get_mut") => (RefMut, hole()),
        ("slice", "len") => (Ref, size()),
        ("slice", "is_empty") => (Ref, truth()),
        ("slice", "windows" | "chunks" | "rchunks" | "chunks_exact") => {
            (Ref, iter(shared(Ty::Slice(Box::new(x)))))
        }
        ("slice", "to_vec") => (Ref, Ty::Std(VEC, vec![x])),
        (
            "slice",
            "sort_by"
            | "sort_by_key"
            | "sort_unstable_by"
            | "sort_unstable_by_key"
            | "sort_by_cached_key",
        ) => (RefMut, Ty::Tuple(Vec::new())),
        ("slice", "partition_point") => (Ref, size()),
        ("slice", "binary_search_by" | "binary_search_by_key") => {
            (Ref, Ty::Std(RESULT, vec![size(), size()]))
        }

        (HASH_MAP | TREE_MAP, "get") => (Ref, option(shared(y))),
        (HASH_MAP | TREE_MAP, "get_mut") => (RefMut, option(reference(true, y))),
        (HASH_MAP | TREE_MAP, "remove" | "insert") => (RefMut, option(y)),
        (HASH_MAP | TREE_MAP, "values") => (Ref, iter(shared(y))),
        (HASH_MAP | TREE_MAP, "values_mut") => (RefMut, iter(reference(true, y))),
        (HASH_MAP | TREE_MAP, "into_values") => (Value, iter(y)),
        (HASH_MAP | TREE_MAP, "keys") => (Ref, iter(shared(x))),
        (HASH_MAP | TREE_MAP, "into_keys") => (Value, iter(x)),
        (HASH_MAP | TREE_MAP, "iter") | (TREE_MAP, "range") => (Ref, iter(both(false))),
        (HASH_MAP | TREE_MAP, "iter_mut") => (RefMut, iter(both(true))),
        (HASH_MAP | TREE_MAP, "into_iter") => (Value, iter(pair())),
        (HASH_MAP | TREE_MAP, "retain") => (RefMut, Ty::Tuple(Vec::new())),
        (HASH_MAP | TREE_MAP, "entry") => (RefMut, Ty::Std(ENTRY, a.to_vec())),
        (TREE_MAP, "first_key_value" | "last_key_value") => (Ref, option(both(false))),
        (ENTRY, "or_default" | "or_insert" | "or_insert_with") => (Value, reference(true, y)),
        (ENTRY, "and_modify") => (Value, Ty::Std(ENTRY, a.to_vec())),
        (HASH_SET | TREE_SET, "iter") => (Ref, iter(shared(x))),
        (HASH_SET | TREE_SET, "into_iter") => (Value, iter(x)),
        (HASH_SET | TREE_SET, "get") | (TREE_SET, "first" | "last") => (Ref, option(shared(x))),
        (HASH_SET | TREE_SET, "retain") => (RefMut, Ty::Tuple(Vec::new())),

        (
            ITER,
            "into_iter" | "filter" | "take" | "skip" | "take_while" | "skip_while" | "rev"
            | "step_by" | "inspect" | "fuse" | "peekable" | "chain" | "cycle",
        ) => (Value, same()),
        (ITER, "by_ref") => (RefMut, reference(true, same())),
        (ITER, "enumerate") => (Value, iter(Ty::Tuple(vec![size(), x]))),
        (ITER, "cloned" | "copied") => (Value, iter(behind(x))),
        (ITER, "map" | "filter_map" | "map_while" | "zip") => (Value, iter(hole())),
        (ITER, "next" | "nth" | "find" | "next_back" | "rfind") => (RefMut, option(x)),
        (
            ITER,
            "last" | "max" | "min" | "max_by" | "min_by" | "max_by_key" | "min_by_key" | "reduce",
        ) => (Value, option(x)),
        (ITER, "peek") => (RefMut, option(shared(x))),
        (ITER, "position") => (RefMut, option(size())),
        (ITER, "any" | "all") => (RefMut, truth()),
        (ITER, "count") => (Value, size()),
        (ITER, "for_each") => (Value, Ty::Tuple(Vec::new())),
        (ITER, "find_map") => (RefMut, hole()),
        (ITER, "fold" | "flat_map" | "partition" | "collect") => (Value, hole()),
        _ => return None,
    })
}

fn static_name(ty: &str) -> &'static str {
    match ty {
        OPTION => OPTION,
        _ => RESULT,
    }
}

/// What `Option<T>::as_deref` gives for `T`.
fn pointed(t: Ty, m: bool) -> Ty {
    match t {
        Ty::Std("std::boxed::Box" | "std::rc::Rc" | "std::sync::Arc", a) => {
            reference(m, arg(&a, 0))
        }
        Ty::Std(VEC, a) => reference(m, Ty::Slice(Box::new(arg(&a, 0)))),
        _ => hole(),
    }
}

/// The result of a method that depends on its arguments. `base` is the type
/// that has the method.
pub fn std_result(base: &Ty, name: &str, args: &[Ty]) -> Option<Ty> {
    let (ty, a) = parts(base)?;
    let x = arg(a, 0);
    let given = |i: usize| match args.get(i) {
        Some(Ty::Closure(t)) => (**t).clone(),
        _ => hole(),
    };
    let inner = |t: Ty| match t {
        Ty::Std(OPTION, b) => arg(&b, 0),
        _ => hole(),
    };
    Some(match (ty, name) {
        (OPTION, "map") => option(given(0)),
        (RESULT, "map") => Ty::Std(RESULT, vec![given(0), arg(a, 1)]),
        (RESULT, "map_err") => Ty::Std(RESULT, vec![x, given(0)]),
        (OPTION | RESULT, "and_then") => given(0),
        (OPTION | RESULT, "map_or") => args.first().cloned().unwrap_or_else(hole),
        (OPTION, "ok_or") => Ty::Std(RESULT, vec![x, args.first().cloned().unwrap_or_else(hole)]),
        (OPTION, "ok_or_else") => Ty::Std(RESULT, vec![x, given(0)]),
        (ITER, "map") => iter(given(0)),
        (ITER, "filter_map" | "map_while") => iter(inner(given(0))),
        (ITER, "find_map") => given(0),
        (ITER, "zip") => iter(Ty::Tuple(vec![x, args.first().map_or_else(hole, item)])),
        ("slice", "get" | "get_mut") if matches!(args, [Ty::Prim(INT | "usize")]) => {
            option(reference(name == "get_mut", x))
        }
        _ => return None,
    })
}

/// The name for the tables here and the arguments of a type.
fn parts(t: &Ty) -> Option<(&str, &[Ty])> {
    match t {
        Ty::Std(p, a) => Some((p, a)),
        Ty::Slice(x) => Some(("slice", std::slice::from_ref(&**x))),
        _ => None,
    }
}

/// The parameter types of a closure that `name` of `base` calls. `before`
/// holds the types of the arguments before the closure.
pub fn closure_params(base: &Ty, name: &str, before: &[Ty]) -> Vec<Ty> {
    let Some((ty, a)) = parts(base) else {
        return Vec::new();
    };
    let (x, y) = (arg(a, 0), arg(a, 1));
    let n = before.len();
    match (ty, name, n) {
        (OPTION | RESULT, "map" | "and_then", 0)
        | (OPTION, "is_some_and" | "is_none_or", 0)
        | (RESULT, "is_ok_and", 0)
        | (OPTION | RESULT, "map_or", 1)
        | (OPTION | RESULT, "map_or_else", 1) => vec![x],
        (RESULT, "map_err" | "or_else" | "unwrap_or_else" | "is_err_and" | "map_or_else", 0) => {
            vec![y]
        }
        (OPTION, "filter", 0) | (OPTION | RESULT, "inspect", 0) => vec![shared(x)],
        (
            ITER,
            "map" | "for_each" | "filter_map" | "flat_map" | "any" | "all" | "find_map"
            | "position" | "map_while",
            0,
        ) => vec![x],
        (
            ITER,
            "filter" | "find" | "rfind" | "take_while" | "skip_while" | "inspect" | "partition"
            | "max_by_key" | "min_by_key",
            0,
        ) => vec![shared(x)],
        (ITER, "max_by" | "min_by", 0) => vec![shared(x.clone()), shared(x)],
        (ITER, "reduce", 0) => vec![x.clone(), x],
        (ITER, "fold", 1) => vec![before[0].clone(), x],
        ("slice", "sort_by" | "sort_unstable_by", 0) => vec![shared(x.clone()), shared(x)],
        (
            "slice",
            "sort_by_key"
            | "sort_unstable_by_key"
            | "sort_by_cached_key"
            | "partition_point"
            | "binary_search_by",
            0,
        )
        | ("slice", "binary_search_by_key", 1)
        | (VEC | HASH_SET | TREE_SET, "retain", 0) => vec![shared(x)],
        (VEC, "retain_mut" | "dedup_by_key", 0) => vec![reference(true, x)],
        (VEC, "dedup_by", 0) => vec![reference(true, x.clone()), reference(true, x)],
        (HASH_MAP | TREE_MAP, "retain", 0) => vec![shared(x), reference(true, y)],
        (ENTRY, "and_modify", 0) => vec![reference(true, y)],
        _ => Vec::new(),
    }
}

/// What a `for` loop over a value of type `t` gives.
pub fn item(t: &Ty) -> Ty {
    let none = Ty::Unknown("iterator");
    match t {
        Ty::Unknown(_) => t.clone(),
        Ty::Std(p, a) => match *p {
            VEC | ITER | DEQUE | HASH_SET | TREE_SET | OPTION => arg(a, 0),
            HASH_MAP | TREE_MAP => Ty::Tuple(vec![arg(a, 0), arg(a, 1)]),
            _ => none,
        },
        Ty::Array(x) => (**x).clone(),
        Ty::Ref(true, x) if matches!(&**x, Ty::Std(ITER, _)) => item(x),
        Ty::Ref(m, x) => match &**x {
            Ty::Std(VEC | DEQUE | HASH_SET | TREE_SET | OPTION, a) => reference(*m, arg(a, 0)),
            Ty::Std(HASH_MAP | TREE_MAP, a) => {
                Ty::Tuple(vec![shared(arg(a, 0)), reference(*m, arg(a, 1))])
            }
            Ty::Slice(y) | Ty::Array(y) => reference(*m, (**y).clone()),
            _ => none,
        },
        _ => none,
    }
}

/// The written type of a `collect` with each `_` filled from the item.
pub fn collected(written: &Ty, x: &Ty) -> Ty {
    let open = |a: &[Ty], i: usize| matches!(arg(a, i), Ty::Unknown("no written type"));
    match (written, x) {
        (Ty::Std(p @ (VEC | DEQUE | HASH_SET | TREE_SET), a), _) if open(a, 0) => {
            Ty::Std(p, vec![x.clone()])
        }
        (Ty::Std(p @ (HASH_MAP | TREE_MAP), a), Ty::Tuple(kv)) if kv.len() == 2 => {
            let fill = |i: usize| if open(a, i) { kv[i].clone() } else { arg(a, i) };
            Ty::Std(p, vec![fill(0), fill(1)])
        }
        (Ty::Std(p @ (OPTION | RESULT), a), Ty::Std(q, b)) if p == q => {
            let mut a = a.clone();
            if let Some(first) = a.first_mut() {
                *first = collected(first, &arg(b, 0));
            }
            Ty::Std(p, a)
        }
        _ => written.clone(),
    }
}
