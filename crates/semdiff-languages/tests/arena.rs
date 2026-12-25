//! The arena of `semdiff_lang_api::syntax`, checked against tree-sitter on
//! every language.

use std::hash::Hasher;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use semdiff_lang_api::extract::compute_hashes;
use semdiff_lang_api::syntax::{Syntax, SyntaxNode, is_comment};
use semdiff_lang_api::testing::fixture_sources;
use semdiff_lang_api::tokens::parse_tree;
use semdiff_languages::ALL;
use tree_sitter::{FlatNode as Entry, Node, Tree};
use xxhash_rust::xxh3::Xxh3;

/// The arena as a walk of tree-sitter's cursor builds it, to check
/// `Tree::flatten` against. Leaves out the descendants of a node that
/// `enters` refuses.
fn cursor_flatten(tree: &Tree, enters: impl Fn(Node) -> bool) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut open: Vec<u32> = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        let index = u32::try_from(entries.len()).expect("index");
        let offset = |offset: usize| u32::try_from(offset).expect("offset");
        entries.push(Entry {
            start_byte: offset(node.start_byte()),
            end_byte: offset(node.end_byte()),
            parent: open.last().copied().unwrap_or(Entry::NO_PARENT),
            end: index + 1,
            kind: node.kind_id(),
            field: cursor.field_id().map_or(0, u16::from),
            is_named: node.is_named(),
            is_missing: node.is_missing(),
        });
        if enters(node) && cursor.goto_first_child() {
            open.push(index);
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
            let past = u32::try_from(entries.len()).expect("index");
            if let Some(parent) = open
                .pop()
                .and_then(|parent| entries.get_mut(parent as usize))
            {
                parent.end = past;
            }
        }
    }
    entries
}

/// Asserts that `Tree::flatten` builds the arena the cursor walk does,
/// for `source` and for it cut short at a few places, which leaves
/// ERROR and MISSING nodes.
fn assert_flattens_as_the_cursor_does(name: &str, source: &str) {
    let Some(language) = ALL.for_file(name, source) else {
        return;
    };
    let cuts = [
        source.len(),
        source.len() / 2,
        source.len() / 3,
        source.len() * 3 / 4,
    ];
    for cut in cuts.into_iter().filter(|&cut| source.is_char_boundary(cut)) {
        let text = &source[..cut];
        let Some(tree) = parse_tree(language, text) else {
            continue;
        };
        assert_eq!(
            tree.flatten(false),
            cursor_flatten(&tree, |_| true),
            "{name} cut at {cut}"
        );
        assert_eq!(
            tree.flatten(true),
            cursor_flatten(&tree, |node| node.has_error()),
            "{name} cut at {cut}, errors only"
        );
    }
}

fn map_fixtures<R: Send>(work: impl Fn(&(String, String)) -> R + Sync) -> Vec<R> {
    let sources = fixture_sources(ALL);
    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8)
        .min(sources.len().max(1));
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = sources.get(index) else {
                            break;
                        };
                        out.push(work(item));
                    }
                    out
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    })
}

#[test]
fn the_arena_is_the_cursor_walks_for_every_fixture() {
    map_fixtures(|(path, source)| assert_flattens_as_the_cursor_does(path, source));
}

/// `SEMDIFF_FLATTEN_DIR=<dir>`: every file of a known language in it.
#[test]
#[ignore = "reads the directory SEMDIFF_FLATTEN_DIR names"]
fn the_arena_is_the_cursor_walks_for_a_directory() {
    let directory = std::env::var("SEMDIFF_FLATTEN_DIR").expect("set SEMDIFF_FLATTEN_DIR");
    let mut checked = 0;
    for entry in ignore::Walk::new(directory).flatten() {
        let path = entry.path();
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        assert_flattens_as_the_cursor_does(&path.to_string_lossy(), &source);
        checked += 1;
    }
    eprintln!("checked {checked} files");
    assert!(checked > 0);
}

/// Adds the text of `range`, unless it is layout.
fn hash_text(hasher: &mut Xxh3, source: &str, range: Range<usize>) {
    let text = source.as_bytes()[range].trim_ascii();
    if !text.is_empty() {
        hasher.write(text);
        hasher.write(b" ");
    }
}

/// `SyntaxNode::structural_hash` computed over tree-sitter's nodes, to check it against.
fn tree_sitter_hash(node: Node, source: &str) -> String {
    let mut hasher = Xxh3::new();
    let mut read = node.start_byte();
    let end = node.end_byte();
    // A cursor made from `node` never leaves its subtree.
    let mut cursor = node.walk();
    'walk: loop {
        let node = cursor.node();
        hash_text(&mut hasher, source, read..node.start_byte());
        read = node.start_byte();
        if is_comment(node.kind()) {
            read = node.end_byte();
        } else if node.child_count() == 0 {
            hash_text(&mut hasher, source, node.byte_range());
            read = node.end_byte();
        } else {
            hasher.write(node.kind().as_bytes());
            hasher.write(b":");
            cursor.goto_first_child();
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    hash_text(&mut hasher, source, read..end);
    format!("{:016x}", hasher.finish())
}

fn assert_same(node: Node, flat: SyntaxNode, source: &str, fields: &[&str]) {
    let range = |node: Node| Node::byte_range(&node);
    assert_eq!(node.kind(), flat.kind());
    assert_eq!(node.kind_id(), flat.kind_id());
    assert_eq!(range(node), flat.byte_range());
    assert_eq!(Node::is_named(&node), flat.is_named());
    assert_eq!(node.is_error(), flat.is_error());
    assert_eq!(node.is_missing(), flat.is_missing());
    assert_eq!(node.child_count() > 0, flat.has_children());
    assert_eq!(
        Node::parent(&node).map(range),
        flat.parent().map(SyntaxNode::byte_range)
    );
    // Against the cursor: `Node::child_by_field_name` answers otherwise
    // around hidden nodes (`field_lookups_answer_as_the_cursor_does`).
    let mut cursor = node.walk();
    for field in fields {
        assert_eq!(
            node.children_by_field_name(field, &mut cursor)
                .next()
                .map(range),
            flat.child_by_field_name(field).map(SyntaxNode::byte_range),
            "field {field} of {} at {:?}",
            flat.kind(),
            flat.byte_range()
        );
    }
    assert_eq!(
        Node::named_child(&node, 0).map(range),
        flat.named_child(0).map(SyntaxNode::byte_range)
    );
    assert_eq!(tree_sitter_hash(node, source), flat.structural_hash(&[]));
    let children: Vec<_> = node.children(&mut node.walk()).collect();
    let flat_children: Vec<_> = flat.children().collect();
    assert_eq!(children.len(), flat_children.len());
    // Against the cursor's order: tree-sitter's own `prev_sibling` skips
    // zero-width nodes (tree-sitter-md's `block_continuation`).
    for (at, child) in flat_children.iter().enumerate() {
        let earlier = flat_children.get(..at).unwrap_or_default();
        assert!(child.prev_sibling() == earlier.last().copied());
        assert!(child.next_sibling() == flat_children.get(at + 1).copied());
        assert!(
            child.prev_named_sibling()
                == earlier
                    .iter()
                    .rev()
                    .find(|sibling| sibling.is_named())
                    .copied()
        );
    }
    for (child, flat_child) in children.into_iter().zip(flat_children) {
        assert_same(child, flat_child, source, fields);
    }
}

fn assert_matches_tree_sitter(name: &str, source: &str) -> Syntax {
    let language = ALL.for_file(name, source).expect("a language");
    let tree = parse_tree(language, source).expect("tree");
    let grammar = language.grammar();
    let fields: Vec<&str> = (1..=grammar.field_count())
        .filter_map(|id| grammar.field_name_for_id(u16::try_from(id).ok()?))
        .collect();
    let syntax = Syntax::new(tree.clone(), source, language.grammar());
    assert_eq!(syntax.nodes().count(), syntax.tree().flatten(false).len());
    // Not empty ranges: for one, tree-sitter can stop in a hidden zero-width
    // node, which the arena does not keep. Staging asks for entity spans.
    let root = tree.root_node();
    // Spans, and the last byte of a span as `diff` asks for it.
    let ranges = syntax
        .nodes()
        .filter(|node| !node.byte_range().is_empty())
        .flat_map(|node| [node.byte_range(), node.end_byte() - 1..node.end_byte()]);
    for Range { start, end } in ranges {
        assert_eq!(
            root.descendant_for_byte_range(start, end)
                .map(|found| Node::byte_range(&found)),
            syntax
                .descendant_for_byte_range(start, end)
                .map(SyntaxNode::byte_range),
            "{name}: {start}..{end}"
        );
    }
    assert_same(tree.root_node(), syntax.root(), source, &fields);
    syntax
}

/// tree-sitter-python gives an escape in a string a node, and the text
/// around it none.
#[test]
fn text_outside_every_child_node_counts_in_the_hash() {
    let hash = |source: &str| {
        let language = ALL.by_extension("a.py").expect("Python");
        let tree = parse_tree(language, source).expect("parse");
        Syntax::new(tree, source, language.grammar())
            .root()
            .structural_hash(&[])
    };
    assert_ne!(hash("x = 'one\\n'"), hash("x = 'two\\n'"));
    assert_eq!(hash("x = 'one\\n'"), hash("x  =  'one\\n'"));
}

#[test]
fn the_shape_of_a_name_does_not_count_in_the_hash() {
    let hash = |name: &str| {
        let source = format!("impl {name} {{ fn f() {{}} }}");
        let language = ALL.by_extension("a.rs").expect("Rust");
        let tree = parse_tree(language, &source).expect("parse");
        let named = 5..5 + name.len();
        Syntax::new(tree, source.as_str(), language.grammar())
            .root()
            .structural_hash(std::slice::from_ref(&named))
    };
    assert_eq!(hash("Cart"), hash("Cart<Vec<u8>>"));
}

#[test]
fn the_arena_answers_as_tree_sitter_does_for_every_fixture() {
    map_fixtures(|(path, source)| assert_matches_tree_sitter(path, source));
}

/// Asserts that every entity's hash, computed after the arena was
/// released, is the one computed before; returns how many.
fn assert_hashes_outlive_a_release(path: &str, source: &str) -> usize {
    let Some(language) = ALL
        .for_file(path, source)
        .filter(|language| !language.info().is_data)
    else {
        return 0;
    };
    let Some(tree) = parse_tree(language, source) else {
        return 0;
    };
    let mut syntax = Syntax::new(tree, source, language.grammar());
    let extract = |syntax: &Syntax| language.extract_entities(path, syntax).expect("entities");
    let mut before = extract(&syntax);
    compute_hashes(&mut before, &syntax);
    let mut after = extract(&syntax);
    syntax.release();
    compute_hashes(&mut after, &syntax);
    assert_eq!(before.len(), after.len(), "{path}");
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(before.id, after.id, "{path}");
        assert!(before.computed_hash().is_some(), "{path}: {}", before.id);
        assert_eq!(
            before.computed_hash(),
            after.computed_hash(),
            "{path}: {}",
            before.id
        );
    }
    before.len()
}

#[test]
fn deferred_hashes_outlive_a_release_for_every_fixture() {
    let checked: usize =
        map_fixtures(|(path, source)| assert_hashes_outlive_a_release(path, source))
            .into_iter()
            .sum();
    assert!(checked > 0);
}

#[test]
fn hashes_of_composed_names_and_nested_entities_outlive_a_release() {
    let sources = [
        (
            "a.rs",
            "mod m {\n    impl<T> Trait<T> for Type<T> {\n        fn f(&self) -> T { g() }\n    }\n}\n",
        ),
        (
            "a.ts",
            "export class C {\n  m() { return 1 }\n  get x() { return 2 }\n}\nexport { a as b };\ndescribe('s', () => { it('t', () => {}) })\n",
        ),
        (
            "a.lua",
            "local M = {}\nfunction M.sub.f(a) return a end\nfunction M:g() end\nreturn M\n",
        ),
        (
            "a.go",
            "type T struct{}\nfunc (t *T) M() int { return 1 }\n",
        ),
        (
            "a.py",
            "class C:\n    @property\n    def p(self):\n        def inner():\n            pass\n",
        ),
    ];
    for (path, source) in sources {
        assert!(assert_hashes_outlive_a_release(path, source) > 1, "{path}");
    }
}

#[test]
fn the_arena_keeps_error_and_missing_nodes() {
    let syntax = assert_matches_tree_sitter("a.rs", "fn a() { b(; }\nfn c( {\n");
    assert!(syntax.nodes().any(SyntaxNode::is_error));
    let syntax = assert_matches_tree_sitter("a.rs", "fn a() { let x = 1 }\n");
    assert!(syntax.nodes().any(SyntaxNode::is_missing));
}

/// The node at `path` (named child indexes from the root) of `source`
/// answers `field` with `arena`, where tree-sitter's own lookup answers
/// `tree_sitter`.
#[expect(clippy::disallowed_methods)]
fn assert_field(
    name: &str,
    source: &str,
    path: &[u32],
    field: &str,
    arena: Option<Range<usize>>,
    tree_sitter: Option<Range<usize>>,
) {
    let syntax = assert_matches_tree_sitter(name, source);
    let flat = path
        .iter()
        .try_fold(syntax.root(), |node, &index| node.named_child(index))
        .expect("arena node");
    assert_eq!(
        flat.child_by_field_name(field).map(SyntaxNode::byte_range),
        arena
    );
    let node = path
        .iter()
        .try_fold(syntax.tree().root_node(), |node, &index| {
            node.named_child(index)
        })
        .expect("tree-sitter node");
    assert_eq!(
        node.child_by_field_name(field)
            .map(|child| Node::byte_range(&child)),
        tree_sitter,
        "tree-sitter's lookup changed: if it now answers as the cursor \
         does, its entries in clippy.toml's `disallowed-methods` can go"
    );
}

/// tree-sitter's `child_by_field_name` misses a field set in a hidden rule
/// that sits in a repeat, and reaches through a node aliased from a hidden
/// rule to a field of its children. The arena answers as the cursor does.
#[test]
fn field_lookups_answer_as_the_cursor_does() {
    // Lua's hidden `declaration` sets `local_declaration`, repeated in a
    // chunk and in a block.
    let source = "local M = {}\n\nlocal function r()\n  local x = 1\nend\n";
    assert_field("a.lua", source, &[], "local_declaration", Some(0..12), None);
    assert_field(
        "a.lua",
        source,
        &[1, 2],
        "local_declaration",
        Some(35..46),
        None,
    );

    // `x = 1`: the `name` is the variable list's, not the assignment's.
    assert_field("a.lua", "x = 1\n", &[0], "name", None, Some(0..1));

    // A nested section's `heading_content` is its heading's.
    assert_field(
        "a.md",
        "# A\n\n## B\n",
        &[0, 1],
        "heading_content",
        None,
        Some(8..9),
    );

    // In `typeof a.b.c` the member's `property` is `c`, not its object's `b`.
    assert_field(
        "a.ts",
        "let x: typeof a.b.c;\n",
        &[0, 0, 1, 0, 0],
        "property",
        Some(18..19),
        Some(16..17),
    );
}
