//! The languages a build of semdiff has: each is a crate behind the Cargo
//! feature `lang-<name>`.
//!
//! To add one, follow `docs/contributing/adding-a-language.md`.

use semdiff_lang_api::LanguageSet;

/// Only descriptors live here: a language's grammar is built the first time a
/// file of it is parsed.
pub static ALL: LanguageSet = LanguageSet::new(
    &[
        #[cfg(feature = "lang-typescript")]
        semdiff_lang_typescript::PLUGINS,
        #[cfg(feature = "lang-rust")]
        semdiff_lang_rust::PLUGINS,
        #[cfg(feature = "lang-go")]
        semdiff_lang_go::PLUGINS,
        #[cfg(feature = "lang-python")]
        semdiff_lang_python::PLUGINS,
        #[cfg(feature = "lang-json")]
        semdiff_lang_json::PLUGINS,
        #[cfg(feature = "lang-yaml")]
        semdiff_lang_yaml::PLUGINS,
        #[cfg(feature = "lang-markdown")]
        semdiff_lang_markdown::PLUGINS,
        #[cfg(feature = "lang-lua")]
        semdiff_lang_lua::PLUGINS,
        #[cfg(feature = "lang-ferric-content")]
        semdiff_lang_ferric_content::PLUGINS,
        #[cfg(feature = "lang-toml")]
        semdiff_lang_toml::PLUGINS,
        #[cfg(feature = "lang-css")]
        semdiff_lang_css::PLUGINS,
        #[cfg(feature = "lang-html")]
        semdiff_lang_html::PLUGINS,
        #[cfg(feature = "lang-swift")]
        semdiff_lang_swift::PLUGINS,
        #[cfg(feature = "lang-shell")]
        semdiff_lang_shell::PLUGINS,
        #[cfg(feature = "lang-csharp")]
        semdiff_lang_csharp::PLUGINS,
        #[cfg(feature = "lang-cpp")]
        semdiff_lang_cpp::PLUGINS,
        #[cfg(feature = "lang-just")]
        semdiff_lang_just::PLUGINS,
        #[cfg(feature = "lang-make")]
        semdiff_lang_make::PLUGINS,
        #[cfg(feature = "lang-wgsl")]
        semdiff_lang_wgsl::PLUGINS,
        #[cfg(feature = "lang-dockerfile")]
        semdiff_lang_dockerfile::PLUGINS,
    ],
    env!("SEMDIFF_LANGUAGES_ID"),
);
