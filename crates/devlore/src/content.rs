//! Finding bundled content: skills, roles and presets from `content/`.
//!
//! Lookup order (issue #7, "How content is found"):
//!
//! 1. `DEVLORE_CONTENT_DIR` set: read from that directory.
//! 2. Debug build: read from the repo's `content/` on disk, so editing a skill
//!    needs no rebuild (rust-embed does this in debug builds).
//! 3. Otherwise: read the copy embedded in the binary.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use rust_embed::RustEmbed;

/// The environment variable that points any build at content on disk.
pub const CONTENT_DIR_ENV: &str = "DEVLORE_CONTENT_DIR";

#[derive(RustEmbed)]
#[folder = "../../content/"]
struct Bundled;

/// Where content is read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A directory on disk, from `DEVLORE_CONTENT_DIR`.
    Dir(PathBuf),
    /// The content bundled with the binary (read from disk in debug builds).
    Bundled,
}

impl Source {
    /// Picks the source from the process environment.
    pub fn from_env() -> Self {
        Self::from_env_value(std::env::var_os(CONTENT_DIR_ENV).map(PathBuf::from))
    }

    /// Picks the source given the value of `DEVLORE_CONTENT_DIR`. An empty
    /// value counts as unset.
    pub fn from_env_value(value: Option<PathBuf>) -> Self {
        match value {
            Some(dir) if !dir.as_os_str().is_empty() => Self::Dir(dir),
            _ => Self::Bundled,
        }
    }

    /// Reads the content file at `rel`, a `/`-separated path relative to the
    /// content root such as `skills/hello/SKILL.md`.
    pub fn read(&self, rel: &str) -> Result<Vec<u8>, ContentError> {
        if !is_safe_relative(rel) {
            return Err(ContentError::NotFound {
                path: self.display_path(rel),
            });
        }
        match self {
            Self::Dir(dir) => {
                let path = dir.join(rel);
                std::fs::read(&path).map_err(|source| match source.kind() {
                    io::ErrorKind::NotFound => ContentError::NotFound {
                        path: path.display().to_string(),
                    },
                    _ => ContentError::Io {
                        path: path.display().to_string(),
                        source,
                    },
                })
            }
            Self::Bundled => Bundled::get(rel)
                .map(|file| file.data.into_owned())
                .ok_or_else(|| ContentError::NotFound {
                    path: self.display_path(rel),
                }),
        }
    }

    /// The names of the directories directly under `dir` (a `/`-separated
    /// path relative to the content root, e.g. `releases`), sorted. Empty
    /// when there is no such directory.
    pub fn subdirs(&self, dir: &str) -> Vec<String> {
        let mut names: Vec<String> = match self {
            Self::Dir(root) => std::fs::read_dir(root.join(dir))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .collect(),
            Self::Bundled => {
                let prefix = format!("{}/", dir.trim_end_matches('/'));
                Bundled::iter()
                    .filter_map(|f| {
                        let rest = f.strip_prefix(&prefix)?;
                        let (name, _) = rest.split_once('/')?;
                        Some(name.to_string())
                    })
                    .collect()
            }
        };
        names.sort();
        names.dedup();
        names
    }

    fn display_path(&self, rel: &str) -> String {
        match self {
            Self::Dir(dir) => dir.join(rel).display().to_string(),
            Self::Bundled => format!("content/{rel}"),
        }
    }
}

/// Rejects absolute paths and `..`, so a name can't reach outside the content
/// root.
fn is_safe_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !Path::new(rel).is_absolute()
        && rel
            .split(['/', '\\'])
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The content path of the skill called `name`, or `None` if `name` can't be a
/// skill name.
pub fn skill_path(name: &str) -> Option<String> {
    let valid = !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && !name.contains('\0');
    valid.then(|| format!("skills/{name}/SKILL.md"))
}

/// Why a content file couldn't be read.
#[derive(Debug)]
pub enum ContentError {
    /// No file at that path.
    NotFound { path: String },
    /// The file exists but couldn't be read.
    Io { path: String, source: io::Error },
}

impl fmt::Display for ContentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { path } => write!(f, "content file not found: {path}"),
            Self::Io { path, source } => write!(f, "could not read content file {path}: {source}"),
        }
    }
}

impl std::error::Error for ContentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotFound { .. } => None,
            Self::Io { source, .. } => Some(source),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_value_picks_the_source() {
        assert_eq!(Source::from_env_value(None), Source::Bundled);
        assert_eq!(
            Source::from_env_value(Some(PathBuf::new())),
            Source::Bundled
        );
        assert_eq!(
            Source::from_env_value(Some(PathBuf::from("/x"))),
            Source::Dir(PathBuf::from("/x"))
        );
    }

    #[test]
    fn bundled_has_the_hello_skill() {
        let got = Source::Bundled.read("skills/hello/SKILL.md").unwrap();
        let want = include_bytes!("../../../content/skills/hello/SKILL.md");
        assert_eq!(got, want);
    }

    #[test]
    fn bundled_missing_file_names_the_path() {
        let err = Source::Bundled.read("roles/nobody.md").unwrap_err();
        assert!(matches!(err, ContentError::NotFound { .. }));
        assert_eq!(
            err.to_string(),
            "content file not found: content/roles/nobody.md"
        );
    }

    #[test]
    fn dir_reads_verbatim_and_names_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("skills/a")).unwrap();
        std::fs::write(dir.path().join("skills/a/SKILL.md"), b"no newline").unwrap();
        let source = Source::Dir(dir.path().to_path_buf());

        assert_eq!(source.read("skills/a/SKILL.md").unwrap(), b"no newline");

        let err = source.read("skills/b/SKILL.md").unwrap_err();
        let want = dir.path().join("skills/b/SKILL.md");
        assert_eq!(
            err.to_string(),
            format!("content file not found: {}", want.display())
        );
    }

    #[test]
    fn paths_cannot_escape_the_root() {
        for rel in [
            "",
            "/etc/passwd",
            "../x",
            "skills/../../x",
            "skills//x",
            "./x",
        ] {
            assert!(!is_safe_relative(rel), "{rel:?} should be rejected");
            assert!(matches!(
                Source::Bundled.read(rel),
                Err(ContentError::NotFound { .. })
            ));
        }
        assert!(is_safe_relative("skills/hello/SKILL.md"));
    }

    #[test]
    fn skill_names_map_to_paths() {
        assert_eq!(
            skill_path("hello").as_deref(),
            Some("skills/hello/SKILL.md")
        );
        for bad in ["", ".", "..", "a/b", "a\\b"] {
            assert_eq!(skill_path(bad), None, "{bad:?}");
        }
    }
}
