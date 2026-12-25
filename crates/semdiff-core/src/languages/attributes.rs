//! The languages that `.gitattributes` files choose.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError, RwLock};
use std::{fs, io};

use gix::attrs::StateRef;
use gix::worktree::stack::state::attributes::Source;

use semdiff_lang_api::{Language, LanguageSet};

/// The `.gitattributes` of the repository being diffed, which choose the
/// language of paths in it (relative to its root). Looking them up takes the
/// index, so it is only done for an attribute that a file that could apply to
/// the path names. The files are the working tree's: reading the index for a
/// `.gitattributes` deleted from it would cost most of the setup of every
/// external diff call.
pub(super) struct Attributes {
    languages: LanguageSet,
    pub(super) root: PathBuf,
    repository: gix::ThreadSafeRepository,
    /// What `attribute_files` name: they apply anywhere.
    everywhere: Named,
    directories: RwLock<HashMap<String, Named>>,
    asked: RwLock<HashMap<String, Option<Language>>>,
    /// One per thread asking at once, so that parallel lookups never wait on
    /// each other.
    lookups: Mutex<Vec<Lookup>>,
}

/// Finds the attributes of one path after another.
struct Lookup {
    repository: gix::Repository,
    stack: gix::worktree::Stack,
    found: gix::attrs::search::Outcome,
}

impl Lookup {
    fn new(repository: gix::Repository) -> Result<Self, gix::Error> {
        let stack = repository
            .attributes_only(
                &*repository.index_or_empty()?,
                Source::WorktreeThenIdMapping,
            )?
            .detach();
        let found = stack.selected_attribute_matches(["semdiff", "linguist-language"]);
        Ok(Self {
            repository,
            stack,
            found,
        })
    }

    /// The states of `semdiff` and `linguist-language`.
    fn states(&mut self, path: &str) -> io::Result<[StateRef<'_>; 2]> {
        self.found.reset();
        self.stack
            .at_entry(path, None, &self.repository.objects)?
            .matching_attributes(&mut self.found);
        let mut states = self
            .found
            .iter_selected()
            .map(|found| found.assignment.state);
        let mut next = || states.next().unwrap_or(StateRef::Unspecified);
        Ok([next(), next()])
    }
}

/// The unknown `semdiff` attribute values already reported.
static REPORTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// The attributes files outside the working tree that git reads: the
/// system-wide one, `core.attributesFile` (by default
/// `$XDG_CONFIG_HOME/git/attributes`) and `info/attributes`.
pub(crate) fn attribute_files(repository: &gix::Repository) -> Result<Vec<PathBuf>, gix::Error> {
    let mut files = repository.attribute_global_paths()?;
    files.push(repository.common_dir().join("info").join("attributes"));
    Ok(files)
}

fn cached<T: Copy>(map: &RwLock<HashMap<String, T>>, key: &str, compute: impl FnOnce() -> T) -> T {
    if let Some(value) = map.read().unwrap_or_else(PoisonError::into_inner).get(key) {
        return *value;
    }
    let value = compute();
    map.write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.to_owned(), value);
    value
}

/// Which of our attributes an attributes file could set: `semdiff` at all,
/// `linguist-language` to the label of one of our languages.
#[derive(Clone, Copy, Default)]
struct Named {
    semdiff: bool,
    linguist: bool,
}

impl Named {
    fn in_text(languages: LanguageSet, text: &[u8]) -> Self {
        let text = String::from_utf8_lossy(text);
        Self {
            semdiff: text.contains("semdiff"),
            linguist: text
                .split("linguist-language=")
                .skip(1)
                .filter_map(|rest| rest.split_whitespace().next())
                .any(|label| languages.by_label(label).is_some()),
        }
    }

    fn or(self, other: Self) -> Self {
        Self {
            semdiff: self.semdiff || other.semdiff,
            linguist: self.linguist || other.linguist,
        }
    }
}

impl Attributes {
    pub(super) fn new(languages: LanguageSet, repository: &gix::Repository, root: PathBuf) -> Self {
        let everywhere = attribute_files(repository)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|file| fs::read(file).ok())
            .fold(Named::default(), |named, text| {
                named.or(Named::in_text(languages, &text))
            });
        Self {
            languages,
            root,
            repository: repository.clone().into_sync(),
            everywhere,
            directories: RwLock::default(),
            asked: RwLock::default(),
            lookups: Mutex::default(),
        }
    }

    /// `semdiff=<name>` names a language; unset (`-semdiff`) it leaves the
    /// file to its extension. Otherwise `linguist-language`, GitHub's, counts
    /// when it is the label of one of ours: other values describe GitHub's
    /// languages, not a mistake.
    pub(super) fn language_of(&self, path: &str) -> Option<Language> {
        // Only a path relative to the root has attributes here: any other
        // would read attributes files outside the repository.
        if Path::new(path)
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return None;
        }
        let named = std::iter::once("")
            .chain(
                path.match_indices('/')
                    .filter_map(|(end, _)| path.get(..end)),
            )
            .fold(self.everywhere, |named, directory| {
                named.or(cached(&self.directories, directory, || {
                    match fs::read(self.root.join(directory).join(".gitattributes")) {
                        Ok(text) => Named::in_text(self.languages, &text),
                        Err(error) if error.kind() == io::ErrorKind::NotFound => Named::default(),
                        // Unreadable here, so leave it to gix.
                        Err(_) => Named {
                            semdiff: true,
                            linguist: true,
                        },
                    }
                }))
            });
        if !named.semdiff && !named.linguist {
            return None;
        }
        cached(&self.asked, path, || {
            let lookups = || self.lookups.lock().unwrap_or_else(PoisonError::into_inner);
            let pooled = lookups().pop();
            let mut lookup = match pooled {
                Some(lookup) => lookup,
                None => Lookup::new(self.repository.to_thread_local()).ok()?,
            };
            let [semdiff, linguist] = lookup.states(path).ok()?;
            let language = match semdiff {
                StateRef::Unset => None,
                StateRef::Value(name) => {
                    let name = name.as_bstr().to_string();
                    let language = self.languages.by_name(&name);
                    if language.is_none()
                        && REPORTED
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get_or_insert_default()
                            .insert(name.clone())
                    {
                        eprintln!("semdiff: unknown language in .gitattributes: `semdiff={name}`");
                    }
                    language
                }
                _ => match linguist {
                    StateRef::Value(label) => self.languages.by_label(&label.as_bstr().to_string()),
                    _ => None,
                },
            };
            lookups().push(lookup);
            language
        })
    }
}
