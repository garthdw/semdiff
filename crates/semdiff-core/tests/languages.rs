use semdiff_core::{FileChange, Languages, UnknownLanguage, diff_contents};

fn change(languages: &Languages, path: &str) -> FileChange {
    diff_contents(
        languages,
        Some((path.to_owned(), b"def f():\n    return 1\n".to_vec())),
        Some((path.to_owned(), b"def f():\n    return 2\n".to_vec())),
    )
}

#[test]
fn a_disabled_language_falls_back_to_the_line_diff_like_an_unsupported_file()
-> Result<(), UnknownLanguage> {
    let mut languages = Languages::new(semdiff_languages::ALL);
    assert!(languages.names().contains(&"python"));
    let enabled = change(&languages, "a.py");
    assert!(enabled.supported());
    assert_eq!(enabled.language_name(), Some("python"));
    assert!(!enabled.entities.is_empty());

    languages.set_enabled("python", false)?;
    let disabled = change(&languages, "a.py");
    let unsupported = change(&languages, "a.unknown");
    assert!(!disabled.supported());
    assert_eq!(disabled.language_name(), None);
    assert!(disabled.entities.is_empty());
    assert_eq!(
        (disabled.supported(), disabled.entities.len()),
        (unsupported.supported(), unsupported.entities.len())
    );
    assert!(change(&Languages::new(semdiff_languages::ALL), "a.py").supported());

    languages.set_enabled("python", true)?;
    assert!(change(&languages, "a.py").supported());
    Ok(())
}

#[test]
fn an_unknown_language_can_be_neither_disabled_nor_enabled() {
    for enabled in [false, true] {
        assert_eq!(
            Languages::new(semdiff_languages::ALL).set_enabled("cobol", enabled),
            Err(UnknownLanguage("cobol".to_owned()))
        );
    }
}
