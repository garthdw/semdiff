//! `Registry` state is process-wide, so everything that changes it is one test
//! in this binary of its own.
#![cfg(feature = "lang-python")]

use semdiff_core::{Languages, Registry, UnknownLanguage, diff_contents};

fn change() -> semdiff_core::FileChange {
    diff_contents(
        &Languages::default(),
        Some(("a.py".to_owned(), b"def f():\n    return 1\n".to_vec())),
        Some(("a.py".to_owned(), b"def f():\n    return 2\n".to_vec())),
    )
}

#[test]
fn a_disabled_language_falls_back_to_the_line_diff_like_an_unsupported_file() {
    assert!(Registry::names().contains(&"python"));
    let enabled = change();
    assert!(enabled.supported);
    assert_eq!(enabled.language, Some("python"));
    assert!(!enabled.entities.is_empty());

    Registry::disable("python").expect("known language");
    assert!(!Registry::is_enabled("python"));
    let disabled = change();
    let unsupported = diff_contents(
        &Languages::default(),
        Some(("a.unknown".to_owned(), b"def f():\n    return 1\n".to_vec())),
        Some(("a.unknown".to_owned(), b"def f():\n    return 2\n".to_vec())),
    );
    assert!(!disabled.supported);
    assert_eq!(disabled.language, None);
    assert!(disabled.entities.is_empty());
    assert_eq!(
        (disabled.supported, disabled.entities.len()),
        (unsupported.supported, unsupported.entities.len())
    );

    Registry::enable("python").expect("known language");
    assert!(change().supported);

    assert_eq!(
        Registry::disable("cobol"),
        Err(UnknownLanguage("cobol".to_owned()))
    );
}
