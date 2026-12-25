//! `semdiff impact` on tests/fixtures/m4.
#![cfg_attr(not(feature = "lang-typescript"), allow(dead_code, unused_imports))]

use std::collections::BTreeSet;

use anyhow::Result;
use semdiff_core::repository::{ReasonCode, Repository};
use semdiff_core::{
    DiffSource, ImpactReport, ImpactSummary, Languages, RenderOptions, diff, impact_diff,
    impact_entity, render,
};

#[path = "support/harness.rs"]
mod harness;
use harness::{TestRepo, git};

const FORMAT_PRICE: &str = "src/cart.ts::function::formatPrice";
const ADD_ITEM: &str = "src/cart.ts::class::Cart::addItem";
const LEGACY_TOTAL: &str = "src/cart.ts::function::legacyTotal";

fn ids<Reach>(items: &[semdiff_core::ImpactItem<Reach>]) -> BTreeSet<&str> {
    items.iter().map(|item| item.entity.id.as_str()).collect()
}

fn consumers(case: &TestRepo, id: &str, depth: usize) -> Result<ImpactReport> {
    impact_entity(
        &Repository::discover(&Languages::default(), case.path())?,
        id,
        depth,
    )
}

#[cfg(feature = "lang-typescript")]
#[test]
fn direct_consumers_tests_and_possible_callers() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let report = consumers(&case, FORMAT_PRICE, 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from([
            "src/checkout.ts::function::onAdd",
            "src/events.ts::function::lazyFormat",
            "src/quick-add.ts::function::submit",
        ])
    );
    assert!(report.dependents.iter().all(|item| item.reach.depth == 1));
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from([
            "src/cart.spec.ts::test_suite::cart::formats prices",
            "src/checkout.spec.ts::test::renders",
        ])
    );
    assert!(!report.complete());
    assert_eq!(report.incomplete_reasons[0].code, ReasonCode::ValueRefs);
    assert_eq!(report.possible_callers.len(), 1);
    let possible = &report.possible_callers[0];
    assert_eq!(
        (possible.name.as_str(), possible.file.as_str()),
        ("register", "src/events.ts")
    );
    assert_eq!(possible.sites[0].line, 9);

    let on_add = report
        .dependents
        .iter()
        .find(|item| item.entity.name == "onAdd")
        .expect("onAdd");
    assert_eq!(on_add.entity.breadcrumb, ["src/checkout.ts", "onAdd"]);
    assert_eq!(
        (on_add.entity.file.as_str(), on_add.line),
        ("src/checkout.ts", 3)
    );
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn depth_adds_transitive_dependents() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let deeper = consumers(&case, FORMAT_PRICE, 2)?;
    let render = deeper
        .dependents
        .iter()
        .find(|item| item.entity.name == "render")
        .expect("render");
    assert_eq!(render.reach.depth, 2);
    assert_eq!(deeper.dependents.len(), 4);
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn deleted_entity_lists_what_still_mentions_it() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let report = consumers(&case, LEGACY_TOTAL, 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from(["src/checkout.ts::function::summary"])
    );
    assert_eq!(report.dependents[0].line, 8);
    assert_eq!(report.basis, semdiff_core::ImpactBasis::Textual);
    assert!(report.tests.is_empty());
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_deleted_repeat_or_accessor_is_searched_by_its_name_not_its_id_suffix() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    for suffix in ["#2", ".static", ".setter", ".static.setter#3"] {
        let report = consumers(&case, &format!("{LEGACY_TOTAL}{suffix}"), 1)?;
        assert_eq!(
            ids(&report.dependents),
            BTreeSet::from(["src/checkout.ts::function::summary"]),
            "{suffix}"
        );
    }
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn diff_gives_one_report_per_changed_entity() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let report = impact_diff(
        &Repository::discover(&Languages::default(), case.path())?,
        case.path(),
        &DiffSource::WorkingTreeVsIndex,
        1,
    )?;
    let targets: Vec<&str> = report
        .reports
        .iter()
        .map(|report| report.entity.id.as_str())
        .collect();
    assert_eq!(targets, [FORMAT_PRICE, LEGACY_TOTAL, ADD_ITEM]);
    insta::assert_json_snapshot!("impact_consumers_diff", report);
    Ok(())
}

/// The reports on `source`, as JSON so that they can be compared.
fn diff_reports(case: &TestRepo, source: &DiffSource) -> Result<serde_json::Value> {
    let repository = Repository::of_diff(&Languages::default(), case.path(), source)?;
    let report = impact_diff(&repository, case.path(), source, 0)?;
    Ok(serde_json::to_value(report)?)
}

#[cfg(feature = "lang-typescript")]
#[test]
fn a_range_has_the_consumers_of_its_last_commit_whatever_is_checked_out() -> Result<()> {
    let case = TestRepo::with_changes("consumers", true)?;
    let expected = diff_reports(&case, &DiffSource::Staged(None))?;
    case.commit("after")?;
    git(case.path(), &["branch", "after"])?;
    git(case.path(), &["checkout", "--quiet", "HEAD~1"])?;
    std::fs::write(
        case.path().join("src/untracked.ts"),
        "import { formatPrice } from \"./cart\";\nexport const shown = () => formatPrice(1);\n",
    )?;

    let (from, to) = ("after~1".to_owned(), "after".to_owned());
    for source in [
        DiffSource::Range {
            from: from.clone(),
            to: to.clone(),
        },
        DiffSource::MergeBase { from, to },
    ] {
        assert_eq!(diff_reports(&case, &source)?, expected, "{source:?}");
    }
    Ok(())
}

#[test]
fn badge_wording() {
    let badge = |consumers, tests, possible, approximate, deleted| {
        ImpactSummary {
            consumers,
            tests,
            possible,
            approximate,
        }
        .badge(deleted)
    };
    assert_eq!(badge(4, 0, 0, false, false).as_deref(), Some("4 consumers"));
    assert_eq!(
        badge(2, 1, 0, false, false).as_deref(),
        Some("2 consumers · 1 test")
    );
    assert_eq!(
        badge(3, 2, 1, false, false).as_deref(),
        Some("3 consumers · 2 tests · 1 possible")
    );
    assert_eq!(
        badge(1, 0, 99, false, false).as_deref(),
        Some("1 consumer · 99 possible")
    );
    assert_eq!(
        badge(1, 0, 380, false, false).as_deref(),
        Some("1 consumer · 99+ possible")
    );
    assert_eq!(badge(0, 2, 0, false, false).as_deref(), Some("2 tests"));
    assert_eq!(
        badge(1, 0, 0, true, true).as_deref(),
        Some("~1 consumer still references it")
    );
    assert_eq!(
        badge(2, 0, 0, true, true).as_deref(),
        Some("~2 consumers still reference it")
    );
    assert_eq!(badge(0, 0, 0, false, false), None);
}

#[cfg(feature = "lang-typescript")]
#[test]
fn tests_say_whether_they_are_direct() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let report = consumers(&case, FORMAT_PRICE, 1)?;
    let direct = |name: &str| {
        report
            .tests
            .iter()
            .find(|test| test.entity.name == name)
            .map(|test| test.reach.direct)
    };
    assert_eq!(direct("formats prices"), Some(true));
    assert_eq!(direct("renders"), Some(false));
    Ok(())
}

#[cfg(feature = "lang-typescript")]
#[test]
fn headers_carry_the_badge_of_a_warm_summary() -> Result<()> {
    let case = TestRepo::unstaged("consumers")?;
    let source = DiffSource::WorkingTreeVsIndex;
    let impact = impact_diff(
        &Repository::discover(&Languages::default(), case.path())?,
        case.path(),
        &source,
        1,
    )?
    .reports
    .into_iter()
    .map(|report| (report.entity.id.clone(), report.summary()))
    .collect();
    let report = diff(&Languages::default(), case.path(), &source, &[])?;
    let rendered = render(
        &report,
        &RenderOptions {
            impact,
            ..RenderOptions::default()
        },
    );
    let headers: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("── "))
        .collect();
    assert_eq!(
        headers,
        [
            "── L1–3  ↳ 3 consumers · 1 test · 1 possible",
            "── L5–7 deleted  ↳ ~1 consumer still references it",
            "── Cart L8–10  ↳ 1 consumer",
        ]
    );
    assert!(!render(&report, &RenderOptions::default()).contains('↳'));
    Ok(())
}

#[cfg(feature = "lang-rust")]
#[test]
fn rust_test_functions_count_as_tests_not_consumers() -> Result<()> {
    let case = TestRepo::unstaged("rust_consumers")?;
    let report = consumers(&case, "src/cart.rs::function::format_price", 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from([
            "src/cart.rs::impl::std::fmt::Display for Cart::fmt",
            "src/cart.rs::module::tests::helper",
            "src/checkout.rs::function::on_add",
        ])
    );
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from([
            "src/cart.rs::module::tests::formats_two_decimals",
            "src/cart.rs::module::tests::uses_the_helper",
            "tests/checkout.rs::function::prices_render",
        ])
    );
    assert!(report.complete());
    assert_eq!(report.summary().tests, 2);
    Ok(())
}

#[cfg(feature = "lang-rust")]
#[test]
fn rust_entity_breadcrumbs_keep_paths_in_impl_names_whole() -> Result<()> {
    let case = TestRepo::unstaged("rust_consumers")?;
    let report = consumers(&case, "src/cart.rs::function::format_price", 1)?;
    let display = report
        .dependents
        .iter()
        .find(|item| item.entity.name == "fmt")
        .expect("fmt");
    assert_eq!(
        display.entity.breadcrumb,
        ["src/cart.rs", "std::fmt::Display for Cart", "fmt"]
    );
    Ok(())
}

#[cfg(feature = "lang-go")]
#[test]
fn go_test_benchmark_and_example_functions_count_as_tests() -> Result<()> {
    let case = TestRepo::unstaged("go_consumers")?;
    let report = consumers(&case, "cart/cart.go::function::FormatPrice", 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from([
            "cart/cart.go::type::Cart::Label",
            "checkout/checkout.go::function::Receipt",
        ])
    );
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from([
            "cart/cart_test.go::function::BenchmarkFormatPrice",
            "cart/cart_test.go::function::ExampleFormatPrice",
            "cart/cart_test.go::function::TestFormatPrice",
        ])
    );
    assert!(report.tests.iter().all(|test| test.reach.direct));
    assert_eq!(report.summary().tests, 3);
    Ok(())
}

#[cfg(feature = "lang-swift")]
#[test]
fn swift_consumers_reach_across_targets_and_into_tests() -> Result<()> {
    let case = TestRepo::unstaged("swift_consumers")?;
    let report = consumers(
        &case,
        "Sources/Shop/Cart.swift::function::formatPrice(_:)",
        1,
    )?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from([
            "Sources/Checkout/Checkout.swift::function::receipt(for:)",
            "Sources/Shop/Cart.swift::class::Cart::label()",
        ])
    );
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from([
            "Tests/ShopTests/CartTests.swift::class::CartTests::testFormatPrice()",
            "Tests/ShopTests/CartTests.swift::function::formatsTwo()",
        ])
    );
    let total = consumers(&case, "Sources/Shop/Cart.swift::class::Cart::total()", 1)?;
    assert!(total.complete());
    assert_eq!(
        ids(&total.dependents),
        BTreeSet::from([
            "Sources/Checkout/Checkout.swift::function::receipt(for:)",
            "Sources/Checkout/Checkout.swift::function::sum(of:)",
            "Sources/Shop/Cart.swift::class::Cart::label()",
        ])
    );
    Ok(())
}

#[cfg(feature = "lang-csharp")]
#[test]
fn csharp_consumers_reach_across_namespaces_and_partial_classes() -> Result<()> {
    let case = TestRepo::unstaged("csharp_consumers")?;
    let money = "src/Shop/Pricing/Money.cs::namespace::Shop.Pricing::Money";
    let format = consumers(&case, &format!("{money}::Format(decimal)"), 1)?;
    assert_eq!(
        ids(&format.dependents),
        BTreeSet::from([
            "src/Checkout/Checkout.cs::namespace::Checkout::Till::Receipt(Cart)",
            "src/Shop/Cart.cs::namespace::Shop::Cart::Label()",
        ])
    );
    assert_eq!(
        ids(&format.tests),
        BTreeSet::from(["tests/Shop.Tests/CartTests.cs::class::CartTests::Formats()"])
    );
    assert!(
        format.complete(),
        "the other overload, its declaration and its call are accounted for: {:?}",
        format.possible_callers
    );
    let total = consumers(
        &case,
        "src/Shop/Cart.Totals.cs::namespace::Shop::Cart::Total()",
        1,
    )?;
    assert_eq!(
        ids(&total.dependents),
        BTreeSet::from([
            "src/Checkout/Checkout.cs::namespace::Checkout::Till::Export(Cart)",
            "src/Checkout/Checkout.cs::namespace::Checkout::Till::Receipt(Cart)",
            "src/Checkout/Checkout.cs::namespace::Checkout::Till::Sum(IPriced)",
            "src/Shop/Cart.cs::namespace::Shop::Cart::Label()",
        ])
    );
    assert!(total.complete(), "{:?}", total.possible_callers);
    let namespace = consumers(
        &case,
        "src/Shop/Pricing/Money.cs::namespace::Shop.Pricing",
        1,
    )?;
    assert!(!namespace.complete());
    assert!(namespace.possible_callers.is_empty());
    Ok(())
}

#[cfg(feature = "lang-go")]
#[test]
fn go_interface_method_calls_are_resolved_through_the_interface() -> Result<()> {
    let case = TestRepo::unstaged("go_consumers")?;
    let report = consumers(&case, "cart/cart.go::type::Cart::Total", 1)?;
    assert!(report.complete());
    assert!(report.possible_callers.is_empty());
    assert!(
        report
            .dependents
            .iter()
            .any(|item| item.entity.id == "checkout/checkout.go::function::Sum")
    );
    assert_eq!(report.summary().possible, 0);
    assert_eq!(report.entity.breadcrumb, ["cart/cart.go", "Cart", "Total"]);
    Ok(())
}

#[cfg(feature = "lang-go")]
#[test]
fn go_headers_carry_test_and_possible_badges() -> Result<()> {
    let case = TestRepo::unstaged("go_consumers")?;
    let source = DiffSource::WorkingTreeVsIndex;
    let impact = impact_diff(
        &Repository::discover(&Languages::default(), case.path())?,
        case.path(),
        &source,
        1,
    )?
    .reports
    .into_iter()
    .map(|report| (report.entity.id.clone(), report.summary()))
    .collect();
    let report = diff(&Languages::default(), case.path(), &source, &[])?;
    let options = RenderOptions {
        impact,
        ..RenderOptions::default()
    };
    let rendered = render(&report, &options);
    let headers: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("── "))
        .collect();
    assert_eq!(
        headers,
        [
            "── L13–15  ↳ 2 consumers · 3 tests",
            "── Cart L21–27  ↳ 3 consumers",
            "── L33 deleted",
        ]
    );
    Ok(())
}

/// Reports name a method declared outside its type's file by the id that
/// extracting its own file gives, for the target and its dependents alike.
#[cfg(feature = "lang-go")]
#[test]
fn go_methods_outside_their_type_file_have_consumers() -> Result<()> {
    let case = TestRepo::new()?;
    std::fs::write(
        case.path().join("state.go"),
        "package app\n\ntype State struct{}\n",
    )?;
    std::fs::write(
        case.path().join("vouch.go"),
        "package app\n\nfunc (s *State) Vouch() int {\n\treturn 1\n}\n\nfunc (s *State) Page() int {\n\treturn s.Vouch()\n}\n",
    )?;
    let report = consumers(&case, "vouch.go::type::State::Vouch", 1)?;
    assert_eq!(report.entity.breadcrumb, ["vouch.go", "State", "Vouch"]);
    let page = report.dependents.first().expect("Page");
    assert_eq!(page.entity.id, "vouch.go::type::State::Page");
    assert_eq!(page.entity.name, "Page");
    assert_eq!(page.entity.file, "vouch.go");
    assert_eq!(page.entity.breadcrumb, ["vouch.go", "State", "Page"]);
    Ok(())
}

#[cfg(feature = "lang-python")]
#[test]
fn python_test_functions_and_testcase_methods_count_as_tests() -> Result<()> {
    let case = TestRepo::unstaged("py_consumers")?;
    let report = consumers(&case, "cart/cart.py::function::format_price", 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from([
            "cart/cart.py::class::Cart::label",
            "checkout/checkout.py::function::receipt",
            "tests/test_cart.py::function::helper_for_tests",
        ])
    );
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from([
            "tests/test_cart.py::class::CartCase::test_price",
            "tests/test_cart.py::class::TestCart::test_label",
            "tests/test_cart.py::function::test_format_price",
        ])
    );
    assert!(report.tests.iter().all(|test| test.reach.direct));
    assert_eq!(report.summary().tests, 3);
    Ok(())
}

#[cfg(feature = "lang-python")]
#[test]
fn python_calls_on_an_untyped_receiver_are_possible_callers() -> Result<()> {
    let case = TestRepo::unstaged("py_consumers")?;
    let report = consumers(&case, "cart/cart.py::class::Cart::total", 1)?;
    assert!(!report.complete());
    assert_eq!(report.possible_callers[0].name, "tally");
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from(["tests/test_cart.py::class::TestCart::test_total"])
    );
    assert_eq!(report.entity.breadcrumb, ["cart/cart.py", "Cart", "total"]);
    Ok(())
}

#[cfg(feature = "lang-python")]
#[test]
fn python_headers_carry_test_and_possible_badges() -> Result<()> {
    let case = TestRepo::unstaged("py_consumers")?;
    let source = DiffSource::WorkingTreeVsIndex;
    let impact = impact_diff(
        &Repository::discover(&Languages::default(), case.path())?,
        case.path(),
        &source,
        1,
    )?
    .reports
    .into_iter()
    .map(|report| (report.entity.id.clone(), report.summary()))
    .collect();
    let report = diff(&Languages::default(), case.path(), &source, &[])?;
    let options = RenderOptions {
        impact,
        ..RenderOptions::default()
    };
    let rendered = render(&report, &options);
    let headers: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("── "))
        .collect();
    assert_eq!(
        headers,
        [
            "── L8–9  ↳ 3 consumers · 3 tests",
            "── Cart L19–20  ↳ 2 consumers · 1 test · 1 possible",
            "── L26–27 deleted",
        ]
    );
    Ok(())
}

#[cfg(feature = "lang-lua")]
#[test]
fn lua_callers_through_required_tables_are_consumers_and_never_complete() -> Result<()> {
    let case = TestRepo::unstaged("lua_consumers")?;
    let report = consumers(&case, "lua/cart/init.lua::function::M.format_price", 1)?;
    assert!(!report.complete());
    assert_eq!(
        report.incomplete_reasons[0].code,
        ReasonCode::UntypedMemberCalls
    );
    assert_eq!(report.incomplete_reasons[1].code, ReasonCode::NameSearch);
    let possible: BTreeSet<_> = report
        .possible_callers
        .iter()
        .map(|caller| (caller.file.as_str(), caller.name.as_str()))
        .collect();
    assert_eq!(
        possible,
        BTreeSet::from([("spec/cart_spec.lua", "<module level>")])
    );
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from(["lua/checkout/init.lua::function::M.receipt"])
    );
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from([
            "spec/cart_spec.lua::function::helper",
            "spec/cart_spec.lua::module::imports",
        ])
    );
    assert!(report.tests.iter().all(|test| test.reach.direct));
    assert_eq!(
        report.entity.breadcrumb,
        ["lua/cart/init.lua", "M", "format_price"]
    );
    Ok(())
}

#[cfg(feature = "lang-lua")]
#[test]
fn lua_calls_sem_resolves_stay_consumers_and_the_report_stays_incomplete() -> Result<()> {
    let case = TestRepo::unstaged("lua_consumers")?;
    let report = consumers(&case, "lua/cart/init.lua::function::round", 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from(["lua/cart/init.lua::function::M:total"])
    );
    assert!(!report.complete());
    assert!(report.possible_callers.is_empty());
    Ok(())
}

#[cfg(feature = "lang-lua")]
#[test]
fn lua_headers_carry_possible_badges() -> Result<()> {
    let case = TestRepo::unstaged("lua_consumers")?;
    let source = DiffSource::WorkingTreeVsIndex;
    let impact = impact_diff(
        &Repository::discover(&Languages::default(), case.path())?,
        case.path(),
        &source,
        1,
    )?
    .reports
    .into_iter()
    .map(|report| (report.entity.id.clone(), report.summary()))
    .collect();
    let report = diff(&Languages::default(), case.path(), &source, &[])?;
    let options = RenderOptions {
        impact,
        ..RenderOptions::default()
    };
    let rendered = render(&report, &options);
    let headers: Vec<&str> = rendered
        .lines()
        .filter(|line| line.starts_with("── "))
        .collect();
    assert_eq!(
        headers,
        [
            "── M L7–9  ↳ 1 consumer · 2 tests · 1 possible",
            "── M › total L11–17  ↳ 1 consumer · 2 possible",
            "── M L19–21 deleted",
        ]
    );
    Ok(())
}

#[cfg(feature = "lang-shell")]
#[test]
fn shell_callers_through_sourced_files_are_consumers_and_never_complete() -> Result<()> {
    let case = TestRepo::unstaged("shell_consumers")?;
    let report = consumers(&case, "lib/log.sh::function::log", 1)?;
    assert_eq!(
        ids(&report.dependents),
        BTreeSet::from([
            "bin/ship::function::ship",
            "deploy.sh::function::release",
            "lib/log.sh::function::warn",
        ])
    );
    assert_eq!(
        ids(&report.tests),
        BTreeSet::from(["test/log_test.sh::function::test_log"])
    );
    assert!(!report.complete());
    assert_eq!(report.entity.breadcrumb, ["lib/log.sh", "log"]);
    Ok(())
}

#[cfg(feature = "lang-shell")]
#[test]
fn a_changed_script_without_an_extension_has_impact_by_its_hashbang() -> Result<()> {
    let case = TestRepo::unstaged("shell_consumers")?;
    let source = DiffSource::WorkingTreeVsIndex;
    let reports = impact_diff(
        &Repository::discover(&Languages::default(), case.path())?,
        case.path(),
        &source,
        1,
    )?
    .reports;
    let changed: BTreeSet<_> = reports
        .iter()
        .map(|report| report.entity.id.as_str())
        .collect();
    assert_eq!(
        changed,
        BTreeSet::from(["bin/ship::function::ship", "lib/log.sh::function::log"])
    );
    Ok(())
}

#[cfg(feature = "lang-go")]
#[test]
fn a_deleted_entity_nothing_mentions_has_no_dependents() -> Result<()> {
    let case = TestRepo::unstaged("go_consumers")?;
    let report = consumers(&case, "cart/cart.go::function::Unused", 1)?;
    assert_eq!(report.basis, semdiff_core::ImpactBasis::Textual);
    assert!(report.dependents.is_empty());
    Ok(())
}
