//! Which old entity a diff takes for which new one.

use semdiff_core::{ChangeKind, diff_contents};
use semdiff_lang_api::testing::entities;
use semdiff_test_support::every_language;

/// Namesakes edited in place keep their own partners: ranking them by
/// likeness must not cross them into moves.
#[test]
fn edited_namesakes_pair_in_place() {
    let old = "# Guide\n\n## Example\n\nInstall the tool with cargo.\n\n## Usage\n\nRun it in a repository.\n\n## Example\n\nRun it on a diff of two commits.\n";
    let new = "# Guide\n\n## Example\n\nInstall the tool with cargo or brew.\n\n## Usage\n\nRun it in a repository.\n\n## Example\n\nRun it on a diff of two branches.\n";
    let file = |text: &str| Some(("README.md".to_owned(), text.as_bytes().to_vec()));
    let changed: Vec<(ChangeKind, bool, String)> =
        diff_contents(&every_language(), file(old), file(new))
            .entities
            .into_iter()
            .map(|entity| (entity.change, entity.moved, entity.id))
            .collect();
    assert_eq!(
        changed,
        [
            (
                ChangeKind::Modified,
                false,
                "README.md::section::Guide::Example#1".to_owned()
            ),
            (
                ChangeKind::Modified,
                false,
                "README.md::section::Guide::Example#2".to_owned()
            ),
        ]
    );
}

/// Array-table elements pair only within their own `[[header]]`: the
/// removed `bin` must not pair with the added `test`.
#[test]
fn array_table_elements_do_not_pair_across_headers() {
    let file = |text: &str| Some(("Cargo.toml".to_owned(), text.as_bytes().to_vec()));
    let changed: Vec<(ChangeKind, String)> = diff_contents(
        &every_language(),
        file("[[bin]]\nname = \"a\"\n\n[[test]]\nname = \"b\"\n"),
        file("[[test]]\nname = \"b\"\n\n[[test]]\nname = \"c\"\n"),
    )
    .entities
    .into_iter()
    .filter(|entity| entity.kind == "item")
    .map(|entity| (entity.change, entity.id))
    .collect();
    assert!(
        changed
            .iter()
            .all(|(change, _)| !matches!(change, ChangeKind::Modified | ChangeKind::Renamed)),
        "{changed:?}"
    );
}

fn changes(old: &str, new: &str) -> Vec<(ChangeKind, String)> {
    let file = |text: &str| Some(("a.ts".to_owned(), text.as_bytes().to_vec()));
    diff_contents(&every_language(), file(old), file(new))
        .entities
        .into_iter()
        .map(|entity| (entity.change, entity.id))
        .collect()
}

#[test]
fn a_renamed_class_keeps_its_member_beside_a_new_namesake_function() {
    let changes = changes(
        "export class b {\n  load() {\n    const a = 0;\n  }\n}\n",
        "export function load() {\n}\nexport class total {\n  load() {\n    const a = 0;\n  }\n}\n",
    );
    assert_eq!(
        changes,
        [
            (ChangeKind::Added, "a.ts::function::load".to_owned()),
            (ChangeKind::Renamed, "a.ts::class::total".to_owned()),
        ]
    );
}

#[test]
fn a_renamed_class_keeps_its_edited_member_beside_a_new_namesake_function() {
    let changes = changes(
        "export class b { load() { const a = 0; } }\n",
        "export function load() {}\nexport class total { load() { const a = 1; } }\n",
    );
    let expected = [
        (ChangeKind::Added, "a.ts::function::load"),
        (ChangeKind::Renamed, "a.ts::class::total"),
        (ChangeKind::Modified, "a.ts::class::total::load"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn a_renamed_class_keeps_its_member_beside_a_deleted_namesake_function() {
    let changes = changes(
        "export function load() { return 7; }\nexport class b { load() { const a = 0; } }\n",
        "export class total { load() { const a = 0; } }\n",
    );
    let expected = [
        (ChangeKind::Renamed, "a.ts::class::total"),
        (ChangeKind::Deleted, "a.ts::function::load"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn a_renamed_class_keeps_its_member_beside_a_deleted_class_with_the_same_one() {
    let changes = changes(
        "class Wishlist { owner: User; total() { return 1; } }\nclass Basket { coupon: Coupon; currency: string; total() { return 1; } }\n",
        "class Cart { coupon: Coupon; currency: string; total() { return 1; } }\n",
    );
    let expected = [
        (ChangeKind::Renamed, "a.ts::class::Cart"),
        (ChangeKind::Deleted, "a.ts::class::Wishlist"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn members_follow_containers_renamed_at_every_depth() {
    let changes = changes(
        "namespace one { class Basket { load() { const limit = 10; return fetch(limit); } } }\n",
        "function load() {}\nnamespace two { class Cart { load() { const limit = 20; return fetch(limit); } } }\n",
    );
    let expected = [
        (ChangeKind::Added, "a.ts::function::load"),
        (ChangeKind::Renamed, "a.ts::internal_module::two"),
        (ChangeKind::Renamed, "a.ts::internal_module::two::Cart"),
        (
            ChangeKind::Modified,
            "a.ts::internal_module::two::Cart::load",
        ),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn a_class_moved_into_a_namespace_is_not_renamed_to_one_that_looks_alike() {
    let changes = changes(
        "class Basket { load() { const limit = 10; return fetch(limit); } }\n",
        "class Other { load() { const limit = 11; return fetch(limit); } }\nnamespace shop { class Basket { load() { const limit = 10; return fetch(limit); } } }\n",
    );
    assert!(
        changes.contains(&(
            ChangeKind::Moved,
            "a.ts::internal_module::shop::Basket".to_owned()
        )),
        "{changes:?}"
    );
}

/// A Go method lies outside its type, which is its owner all the same.
#[test]
fn methods_follow_their_renamed_receiver_type() {
    let file = |text: &str| Some(("a.go".to_owned(), text.as_bytes().to_vec()));
    let changes: Vec<(ChangeKind, bool, String)> = diff_contents(
        &every_language(),
        file(
            "package p\n\ntype Wishlist struct{ owner User }\n\nfunc (b *Wishlist) Total() int { return 1 }\n\ntype Basket struct{ coupon Coupon }\n\nfunc (b *Basket) Total() int { return 1 }\n",
        ),
        file(
            "package p\n\ntype Cart struct{ coupon Coupon }\n\nfunc (b *Cart) Total() int { return 1 }\n",
        ),
    )
    .entities
    .into_iter()
    .map(|entity| (entity.change, entity.moved, entity.id))
    .collect();
    let expected = [
        (ChangeKind::Deleted, "a.go::type::Wishlist"),
        (ChangeKind::Deleted, "a.go::type::Wishlist::Total"),
        (ChangeKind::Renamed, "a.go::type::Cart"),
        // Its receiver names the type.
        (ChangeKind::Modified, "a.go::type::Cart::Total"),
    ]
    .map(|(change, id)| (change, false, id.to_owned()));
    assert_eq!(changes, expected);
}

/// Whether a leftover twin counts as renamed must not depend on the
/// order the same-name groups pair in, which follows the names' hashes.
#[test]
fn a_leftover_twin_pairs_the_same_whatever_the_names() {
    let expected = [
        (ChangeKind::Deleted, "a.ts::function::twin#1"),
        (ChangeKind::Modified, "a.ts::function::other"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    let named = |twin: &str, other: &str| {
        let old = format!(
            "export function {twin}() {{ return 1; }}\nexport function {twin}() {{ return 2; }}\nexport function {other}() {{ return 3; }}\n"
        );
        let new = format!(
            "export function {twin}() {{ return 2; }}\nexport function {other}() {{ return 1; }}\n"
        );
        // The ids compare equal whatever the names.
        changes(&old, &new)
            .into_iter()
            .map(|(change, id)| (change, id.replace(twin, "twin").replace(other, "other")))
            .collect::<Vec<_>>()
    };
    for (twin, other) in [("foo", "bar"), ("aa", "bb"), ("load", "save"), ("x", "y")] {
        assert_eq!(named(twin, other), expected, "{twin} {other}");
        assert_eq!(named(other, twin), expected, "{other} {twin}");
    }
}

#[test]
fn a_twin_renamed_beside_entities_of_its_new_name_is_renamed() {
    let changes = changes(
        "export function foo() { return 1; }\nexport function foo() { return 2; }\nexport function bar() { return 3; }\n",
        "export function foo() { return 2; }\nexport function bar() { return 3; }\nexport function bar() { return 1; }\n",
    );
    assert_eq!(
        changes,
        [(ChangeKind::Renamed, "a.ts::function::bar#2".to_owned())]
    );
}

/// Its id is the surviving twin's, so a twin whose rename target pairs
/// by name elsewhere is not the deleted one.
#[test]
fn a_twin_is_not_deleted_under_a_surviving_id() {
    let changes = changes(
        "class A { x() { return 1; } x() { return 2; } }\nclass B { z() { return 1; } }\n",
        "class A { x() { return 2; } }\nclass B {}\nclass C { z() { return 1; } }\n",
    );
    let deleted: Vec<_> = changes
        .iter()
        .filter(|(change, _)| *change == ChangeKind::Deleted)
        .map(|(_, id)| id.as_str())
        .collect();
    assert_eq!(deleted, ["a.ts::class::A::x#1"], "{changes:?}");
}

#[test]
fn a_twin_moved_under_its_name_is_moved() {
    let changes = changes(
        "class A { x() { return 1; } x() { return 2; } }\nclass B {}\n",
        "class A { x() { return 2; } }\nclass B { x() { return 1; } }\n",
    );
    assert_eq!(
        changes,
        [(ChangeKind::Moved, "a.ts::class::B::x".to_owned())]
    );
}

/// The entity a twin could be renamed to can be taken by another one.
#[test]
fn a_twin_is_not_deleted_under_a_surviving_id_when_its_rename_is_taken() {
    let changes = changes(
        "function y() { return 1; }\nfunction x() { return 1; }\nfunction x() { return 2; }\n",
        "function t() { return 1; }\nfunction x() { return 2; }\n",
    );
    let deleted: Vec<_> = changes
        .iter()
        .filter(|(change, _)| *change == ChangeKind::Deleted)
        .map(|(_, id)| id.as_str())
        .collect();
    assert_eq!(deleted, ["a.ts::function::x#1"], "{changes:?}");
}

#[test]
fn a_twin_left_by_its_group_pairs_in_order() {
    let changes = changes(
        "function a() { return 0; }\nfunction a() { return 3; }\n",
        "function a() { return 2; }\nfunction a() { return 0; }\n",
    );
    assert_eq!(
        changes,
        [
            (ChangeKind::Modified, "a.ts::function::a#1".to_owned()),
            (ChangeKind::Modified, "a.ts::function::a#2".to_owned()),
        ]
    );
}

#[test]
fn edited_twins_pair_by_their_blocks() {
    let changes = changes(
        "const a = 1;\nif (b) {\n  const a = 2;\n}\n",
        "if (b) {\n  const a = 2;\n}\nconst a = 3;\n",
    );
    assert_eq!(
        changes,
        [(ChangeKind::Modified, "a.ts::variable::a#2".to_owned())]
    );
}

/// The statements above a twin in its block are no part of what names the
/// block, also where no brace opens it.
#[test]
fn twins_pair_by_their_blocks_below_an_edited_statement() {
    let (old, new) = (
        "if a:\n    go(1)\n    def x():\n        return 1\nif b:\n    go(2)\n    def x():\n        return 2\n",
        "if b:\n    go(3)\n    def x():\n        return 2\nif a:\n    go(4)\n    def x():\n        return 5\n",
    );
    assert_eq!(
        functions_changed("a.py", old, new),
        [(ChangeKind::Modified, "a.py::function::x#2".to_owned())]
    );
}

/// What names a block can start with a node of its own: a tag, a call's
/// arguments, a label.
#[test]
fn twins_move_with_blocks_of_any_header() {
    let swapped = |path: &str, block: &dyn Fn(&str, u8) -> String| {
        functions_changed(
            path,
            &(block("a", 1) + &block("b", 2)),
            &(block("b", 2) + &block("a", 1)),
        )
    };
    let html = swapped("a.html", &|name, value| {
        format!("<div class=\"{name}\">\n  <form>{value}</form>\n</div>\n")
    });
    assert!(
        html.iter()
            .all(|(change, _)| *change != ChangeKind::Modified),
        "{html:?}"
    );
    let swift = swapped("a.swift", &|name, value| {
        format!("describe(\"{name}\") {{\n  func x() -> Int {{\n    return {value}\n  }}\n}}\n")
    });
    assert_eq!(
        swift,
        [(ChangeKind::Moved, "a.swift::function::x()#2".to_owned())]
    );
}

#[test]
fn a_twin_wrapped_in_a_block_leaves_the_other_alone() {
    let changes = changes(
        "function x() { return 1; }\nfunction x() { return 2; }\n",
        "if (c) {\n  function x() { return 1; }\n}\nfunction x() { return 2; }\n",
    );
    assert!(
        changes.iter().all(|(_, id)| !id.contains("function::x#2")),
        "{changes:?}"
    );
}

fn functions_changed(path: &str, old: &str, new: &str) -> Vec<(ChangeKind, String)> {
    let file = |text: &str| Some((path.to_owned(), text.as_bytes().to_vec()));
    diff_contents(&every_language(), file(old), file(new))
        .entities
        .into_iter()
        .filter(|entity| entity.kind != "module")
        .map(|entity| (entity.change, entity.id))
        .collect()
}

#[test]
fn twins_that_their_blocks_leave_pair_in_order() {
    let changes = changes(
        "if (a) {\n  function x() { return 1; }\n  function x() { return 2; }\n}\nif (b) {\n  function x() { return 3; }\n}\n",
        "if (b) {\n  function x() { return 3; }\n  function x() { return 4; }\n}\nif (a) {\n  function x() { return 1; }\n}\n",
    );
    assert!(
        changes.contains(&(ChangeKind::Modified, "a.ts::function::x#2".to_owned())),
        "{changes:?}"
    );
}

fn deleted_ids_that_survive(old: &str, new: &str) -> Vec<String> {
    let typescript = semdiff_languages::ALL.by_path("a.ts").expect("TypeScript");
    let new_ids: Vec<String> = entities(typescript, "a.ts", new)
        .into_iter()
        .map(|entity| entity.id)
        .collect();
    changes(old, new)
        .into_iter()
        .filter(|(change, id)| *change == ChangeKind::Deleted && new_ids.contains(id))
        .map(|(_, id)| id)
        .collect()
}

#[test]
fn a_deleted_twin_leaves_the_others_paired() {
    let changes = changes(
        "function a() { one(); }\nfunction a() { two(); }\nfunction a() { three(); }\n",
        "function a() { one(); }\nfunction a() { three(); }\n",
    );
    assert_eq!(
        changes,
        [(ChangeKind::Deleted, "a.ts::function::a#-2".to_owned())]
    );
}

/// A member keeps its twin parent's ordinal in its id.
#[test]
fn a_member_of_a_twin_is_not_deleted_under_a_surviving_id() {
    let clashes = deleted_ids_that_survive(
        "class K { d() { return 2; } }\nclass K { d() { return 1; } a() { return 2; } }\nfunction a() { return 2; }\nclass K { }\n",
        "class K { a() { return 0; } }\nclass K { d() { return 2; } }\nfunction b() { return 1; }\n",
    );
    assert_eq!(clashes, Vec::<String>::new());
}

/// The twin parent pairs across ordinals, though not out of order.
#[test]
fn a_member_of_a_twin_paired_across_ordinals_is_not_deleted_under_a_surviving_id() {
    let clashes = deleted_ids_that_survive(
        "class K { d() { return 2; } d() { return 1; } }\nclass L { a() { return 1; } a() { return 2; } }\nclass L { a() { return 0; } a() { return 0; } }\nfunction b() { return 1; }\n",
        "class L { }\nfunction a() { return 0; }\nclass L { a() { return 1; } a() { return 2; } }\nclass L { d() { return 1; } d() { return 2; } }\n",
    );
    assert_eq!(clashes, Vec::<String>::new());
}

/// Static and instance members count their ordinals apart.
#[test]
fn static_and_instance_twins_are_not_deleted_under_a_surviving_id() {
    let clashes = deleted_ids_that_survive(
        "class A { get foo() { return 1; } static foo() { return 0; } static foo() { return 1; } foo() { return 2; } }\nclass B { static foo() { return 1; } foo() { return 2; } foo() { return 3; } }\n",
        "class A { foo() { return 0; } static foo() { return 2; } static foo() { return 0; } static foo() { return 2; } }\nclass B { foo() { return 3; } }\n",
    );
    assert_eq!(clashes, Vec::<String>::new());
}

#[test]
fn a_getter_is_not_deleted_under_a_surviving_methods_id() {
    let clashes = deleted_ids_that_survive(
        "class A { get foo() { return 1; } foo() { return 1; } }\n",
        "class A { foo() { return 1; } foo() { return 0; } }\n",
    );
    assert_eq!(clashes, Vec::<String>::new());
}

#[test]
fn a_function_renamed_beside_a_wrapper_of_its_old_name_is_renamed() {
    let changes = changes(
        "export function edge() { return build(1); }\n",
        "export function synth() { return build(1); }\nexport function edge() { return cached ?? synth(); }\n",
    );
    let expected = [
        (ChangeKind::Renamed, "a.ts::function::synth"),
        (ChangeKind::Added, "a.ts::function::edge"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn a_renamed_name_with_punctuation_is_found_in_its_wrapper() {
    let changes = changes(
        "export const $edge = () => build(1);\n",
        "export const $synth = () => build(1);\nexport const $edge = () => cached ?? $synth();\n",
    );
    assert_eq!(
        changes.first().map(|(change, _)| *change),
        Some(ChangeKind::Renamed),
        "{changes:?}"
    );
}

#[test]
fn a_class_renamed_beside_a_wrapper_keeps_its_members() {
    let changes = changes(
        "export class Edge { a() { return build(1); } }\n",
        "export class Synth { a() { return build(1); } }\nexport class Edge extends Synth { a() { return super.a(); } }\n",
    );
    let expected = [
        (ChangeKind::Renamed, "a.ts::class::Synth"),
        (ChangeKind::Added, "a.ts::class::Edge"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn a_new_entity_that_only_looks_like_an_edited_one_is_added() {
    // The new `getB` has the old `getA`'s body, but `getA` does not
    // call it: `getA` was edited.
    let changes = changes(
        "class C { getA() { return null; } }\n",
        "class C { getA() { return this.a; } getB() { return null; } }\n",
    );
    let expected = [
        (ChangeKind::Modified, "a.ts::class::C::getA"),
        (ChangeKind::Added, "a.ts::class::C::getB"),
    ]
    .map(|(change, id)| (change, id.to_owned()));
    assert_eq!(changes, expected);
}

#[test]
fn a_rename_beside_a_wrapper_stays_in_its_twin_parent() {
    let changes = changes(
        "class A { f() { return 1; } }\nclass A { f() { return 2; } }\n",
        "class A { f() { return g(); } }\nclass A { g() { return 2; } }\n",
    );
    assert!(
        changes
            .iter()
            .all(|(change, _)| *change != ChangeKind::Moved),
        "{changes:?}"
    );
}

#[test]
fn swapped_blocks_pair_twins_even_when_block_headers_reformat() {
    let old = "\
if (sale) {
  const rate = 0.2;
}
if (member) {
  const rate = 0.1;
}
";
    let new = "\
if (member) { // loyalty
  const rate = 0.1;
}
if (
  sale
) {
  const rate = 0.2;
}
";
    let changes = changes(old, new);
    // Each `rate` pairs with the one in the same block (so neither is
    // modified or formatting-only); only the moved block's `rate` moves.
    assert!(
        changes
            .iter()
            .all(|(change, id)| !id.contains("rate") || *change == ChangeKind::Moved),
        "expected unchanged twins to stay paired with their blocks, got: {changes:?}"
    );
}
