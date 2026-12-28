//! Code that nests very deep. The extractors call themselves once for each
//! level of the tree, so a tree with thousands of levels could use up the
//! stack, and that stops the whole process. A depth limit and a large stack
//! prevent it.

use std::sync::{Mutex, PoisonError};
use tree_sitter::{Node as TsNode, Parser, Tree};

/// The most levels that a tree can have. The deepest of 103,416 real source
/// files has 713. The time and the memory for one file grow with the square of
/// its depth, so the limit keeps both low.
pub const MAX_DEPTH: usize = 5_000;

/// The stack of a thread that walks trees. One level needs about 3 KB in a
/// release build. The system takes memory only for the part in use.
const STACK_BYTES: usize = 256 << 20;

/// Visits `root` and each node below it, parents first, with no recursion.
/// `visit` gets the node and its depth, and gives `false` to skip what is
/// below the node.
pub(crate) fn each_node<'t>(root: TsNode<'t>, mut visit: impl FnMut(TsNode<'t>, usize) -> bool) {
    let mut cursor = root.walk();
    let mut depth = 0;
    loop {
        if visit(cursor.node(), depth) && cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
            depth -= 1;
        }
    }
}

/// Each node above `node`, the nearest first and `root` last. `Node::parent`
/// starts at the root for each call, so a climb with it needs the square of
/// the depth. This walks down one time.
pub(crate) fn above<'t>(root: TsNode<'t>, node: TsNode<'t>) -> Vec<TsNode<'t>> {
    let mut out = Vec::new();
    let mut at = root;
    while at.id() != node.id() {
        out.push(at);
        match at.child_with_descendant(node) {
            Some(next) => at = next,
            None => break,
        }
    }
    out.reverse();
    out
}

/// The levels below `root`.
pub(crate) fn depth(root: TsNode) -> usize {
    let mut most = 0;
    each_node(root, |_, at| {
        most = most.max(at);
        true
    });
    most
}

/// Whether the tree has more than [`MAX_DEPTH`] levels. A branch with few
/// nodes cannot be deep, so the check skips it.
pub(crate) fn too_deep(root: TsNode) -> bool {
    let mut found = false;
    each_node(root, |node, at| {
        found |= at > MAX_DEPTH;
        !found && at + node.descendant_count() > MAX_DEPTH
    });
    found
}

/// Parses `text`. Gives `None` for a tree with more than [`MAX_DEPTH`]
/// levels, and for a parser with no language.
pub(crate) fn parse(parser: &mut Parser, text: &str) -> Option<Tree> {
    parser
        .parse(text, None)
        .filter(|tree| !too_deep(tree.root_node()))
}

/// The message for a file that is too deep.
pub(crate) fn message(path: &str) -> String {
    format!(
        "{path}: the code nests more than {MAX_DEPTH} levels deep, so its symbols are not in \
         the index \u{2014} the other files are indexed"
    )
}

/// Runs `work` on a thread with a large stack, and waits for it. When the
/// system gives no such thread, `work` runs on the caller.
pub(crate) fn with_stack<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    let slot = Mutex::new(Some(work));
    let run = || {
        let work = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        work.map(|work| work())
    };
    let done = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn_scoped(scope, run)
            .ok()
            .and_then(|thread| match thread.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            })
    });
    match done.or_else(run) {
        Some(done) => done,
        None => unreachable!("the work runs one time"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(source: &str) -> Tree {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("grammar");
        parser.parse(source, None).expect("tree")
    }

    fn nested(levels: usize) -> String {
        format!(
            "fn f() {{ {}1{}; }}",
            "(".repeat(levels),
            ")".repeat(levels)
        )
    }

    #[test]
    fn each_node_visits_parents_first_with_the_depth() {
        let tree = tree("fn a() { b(); }");
        let mut seen = Vec::new();
        each_node(tree.root_node(), |node, depth| {
            if node.is_named() {
                seen.push((node.kind(), depth));
            }
            node.kind() != "call_expression"
        });
        assert_eq!(
            seen,
            [
                ("source_file", 0),
                ("function_item", 1),
                ("identifier", 2),
                ("parameters", 2),
                ("block", 2),
                ("expression_statement", 3),
                ("call_expression", 4),
            ]
        );
    }

    #[test]
    fn above_gives_the_chain_of_parent() {
        let tree = tree("mod m { fn a() { let x = |y| b(y, c()); } }");
        let root = tree.root_node();
        each_node(root, |node, depth| {
            let mut chain = Vec::new();
            let mut up = node.parent();
            while let Some(p) = up {
                chain.push(p);
                up = p.parent();
            }
            assert_eq!(above(root, node), chain, "{}", node.kind());
            assert_eq!(chain.len(), depth);
            true
        });
    }

    #[test]
    fn the_limit_counts_the_deepest_branch() {
        let few = tree(&nested(100));
        let base = depth(few.root_node()) - 100;
        let most = MAX_DEPTH - base;
        assert!(!too_deep(tree(&nested(most)).root_node()));
        assert!(too_deep(tree(&nested(most + 1)).root_node()));
        // Many nodes with no depth are fine.
        let wide = format!("fn f() {{ {} }}", "a();".repeat(3 * MAX_DEPTH));
        assert!(!too_deep(tree(&wide).root_node()));
    }

    #[test]
    fn with_stack_gives_the_result_and_the_panic() {
        assert_eq!(with_stack(|| 7), 7);
        let caught = std::panic::catch_unwind(|| with_stack(|| panic!("boom")));
        assert!(caught.is_err());
    }
}
