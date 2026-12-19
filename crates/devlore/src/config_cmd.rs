//! `devlore config ...`: reads the config layers from disk and the
//! environment, and hands them to `devlore_core::config` to resolve.
//!
//! Where each layer comes from (ADR 0018):
//!
//! - project: `.devlore/config.yaml` in the project root, the nearest
//!   directory at or above the working directory that holds `.devlore/`
//!   (the working directory itself when none does);
//! - user: `$XDG_CONFIG_HOME/devlore/config.yaml`, or
//!   `$HOME/.config/devlore/config.yaml` when `XDG_CONFIG_HOME` is unset or
//!   not absolute;
//! - local: `.devlore/config.local.yaml` in the project root;
//! - environment: every `DEVLORE_CONFIG__*` variable, in name order;
//! - flags: every `--set key=value`, in order.
//!
//! A missing file is a layer that sets nothing.

use std::io;
use std::path::{Component, Path, PathBuf};

use devlore_core::config::{
    self, ENV_PREFIX, FileInput, Inputs, PresetFile, PresetLoader, PresetOrigin, PresetRef,
    Resolved, render,
};

use devlore_forge::Forge;

use crate::content::{ContentError, Source};

/// A failed config command.
#[derive(Debug)]
pub enum Failure {
    /// A one-line message, printed after `error: `.
    Message(String),
    /// Already rendered, `error: ` included.
    Rendered(String),
    /// Already reported on stdout; exit 1 and print nothing more.
    Silent,
}

impl From<config::ConfigError> for Failure {
    fn from(err: config::ConfigError) -> Self {
        Self::Rendered(err.to_string())
    }
}

/// The directory the project's `.devlore/` lives in.
pub fn project_root(cwd: &Path) -> PathBuf {
    cwd.ancestors()
        .find(|dir| dir.join(".devlore").is_dir())
        .unwrap_or(cwd)
        .to_path_buf()
}

/// Where the user config file is.
fn user_config_path() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let base = match xdg {
        Some(dir) => dir,
        None => PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?).join(".config"),
    };
    Some(base.join("devlore").join("config.yaml"))
}

/// `path` with the home directory shown as `~`.
fn tilde(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty())
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", slashed(rest));
    }
    path.display().to_string()
}

fn slashed(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Reads `path`, or `None` when it doesn't exist.
fn read_optional(path: &Path, shown: &str) -> Result<Option<String>, Failure> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Failure::Message(format!("could not read {shown}: {err}"))),
    }
}

/// A file's id: its canonical path, so the same file reached two ways is
/// recognised in `extends` cycles.
fn file_id(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn file_input(path: &Path, shown: String) -> Result<Option<FileInput>, Failure> {
    Ok(read_optional(path, &shown)?.map(|text| FileInput {
        path: shown,
        id: file_id(path),
        text,
    }))
}

/// Everything `config` commands resolve from.
pub fn gather(flags: Vec<String>) -> Result<(Inputs, FsPresets), Failure> {
    let cwd = std::env::current_dir()
        .map_err(|e| Failure::Message(format!("could not read the working directory: {e}")))?;
    let root = project_root(&cwd);
    let dot = root.join(".devlore");
    let project = file_input(&dot.join("config.yaml"), ".devlore/config.yaml".into())?;
    let local = file_input(
        &dot.join("config.local.yaml"),
        ".devlore/config.local.yaml".into(),
    )?;
    let user = match user_config_path() {
        Some(path) => {
            let shown = tilde(&path);
            file_input(&path, shown)?
        }
        None => None,
    };
    let mut env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| k.starts_with(ENV_PREFIX))
        .collect();
    env.sort();
    let inputs = Inputs {
        project,
        user,
        local,
        env,
        flags,
    };
    let presets = FsPresets {
        root: root.canonicalize().unwrap_or(root),
        content: Source::from_env(),
    };
    Ok((inputs, presets))
}

/// Loads presets: bundled ones from `content/presets/`, local ones from disk
/// relative to the file that extends them.
pub struct FsPresets {
    root: PathBuf,
    content: Source,
}

/// Joins `rel` onto `dir` and folds `.` and `..` without touching the disk.
fn join_clean(dir: &Path, rel: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in dir.join(rel).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

impl PresetLoader for FsPresets {
    fn load(&self, from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let name = match reference {
            PresetRef::Path(rel) => return self.load_file(from, rel),
            PresetRef::Bundled(name) => name,
        };
        let rel = format!("presets/{name}.yaml");
        let bytes = self.content.read(&rel).map_err(|err| match err {
            ContentError::NotFound { .. } => "no bundled preset with that name".to_string(),
            other => other.to_string(),
        })?;
        let text = String::from_utf8(bytes).map_err(|_| format!("{rel} is not UTF-8"))?;
        Ok(PresetFile {
            id: format!("bundled:{name}"),
            origin: PresetOrigin::Bundled {
                name: name.clone(),
                path: format!("content/{rel}"),
            },
            text,
        })
    }
}

impl FsPresets {
    /// Reads the preset file at `rel`, relative to the file `from`.
    fn load_file(&self, from: &str, rel: &str) -> Result<PresetFile, String> {
        let dir = Path::new(from).parent().unwrap_or(Path::new(""));
        let path = join_clean(dir, rel);
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let id = file_id(&path);
        let shown = Path::new(&id)
            .strip_prefix(&self.root)
            .map_or_else(|_| id.clone(), slashed);
        Ok(PresetFile {
            id,
            origin: PresetOrigin::File { path: shown },
            text,
        })
    }
}

/// The config from the user file alone (no project, local, environment or
/// flags), for when the whole config doesn't resolve but personal
/// settings such as `paths.worktrees` are still needed.
pub fn resolve_user_only() -> Result<Resolved, Failure> {
    let (inputs, presets) = gather(Vec::new())?;
    let user = Inputs {
        user: inputs.user,
        ..Inputs::default()
    };
    Ok(config::resolve(&user, &presets)?)
}

pub fn resolve(flags: Vec<String>) -> Result<Resolved, Failure> {
    let (inputs, presets) = gather(flags)?;
    Ok(config::resolve(&inputs, &presets)?)
}

/// The config with the shared file of target branch `branch` (`text`, its
/// `.devlore/config.yaml`, or `None` when it has none) as the project layer
/// in place of the worktree's (ADR 0020). The personal layers stay: they
/// can't set shared keys. Local presets the branch's file extends are read
/// from that branch on the forge ([`BranchPresets`]), never from disk.
pub fn resolve_for_branch(
    forge: &dyn Forge,
    branch: &str,
    text: Option<&str>,
) -> Result<Resolved, Failure> {
    let (inputs, presets) = gather(Vec::new())?;
    resolve_branch(inputs, presets, forge, branch, text)
}

/// [`resolve_for_branch`] with the personal layers given (tests pass
/// none), bundled presets from `content` and personal local presets
/// relative to `root`.
pub fn resolve_for_branch_with(
    inputs: Inputs,
    root: &Path,
    content: Source,
    forge: &dyn Forge,
    branch: &str,
    text: Option<&str>,
) -> Result<Resolved, Failure> {
    let presets = FsPresets {
        root: root.to_path_buf(),
        content,
    };
    resolve_branch(inputs, presets, forge, branch, text)
}

fn resolve_branch(
    mut inputs: Inputs,
    disk: FsPresets,
    forge: &dyn Forge,
    branch: &str,
    text: Option<&str>,
) -> Result<Resolved, Failure> {
    inputs.project = text.map(|text| FileInput {
        path: format!("{PROJECT_CONFIG} on {branch}"),
        id: branch_id(branch, PROJECT_CONFIG),
        text: text.to_string(),
    });
    let presets = BranchPresets {
        forge,
        branch: branch.to_string(),
        disk,
    };
    Ok(config::resolve(&inputs, &presets)?)
}

/// The shared config file, relative to the repository root.
const PROJECT_CONFIG: &str = ".devlore/config.yaml";

/// The loader handle of `path` (relative to the repository root) on
/// `branch`. Git refuses `:` in branch names, so the prefix is unambiguous.
fn branch_id(branch: &str, path: &str) -> String {
    format!("branch:{branch}:{path}")
}

/// Joins `rel` onto the directory of `from` (both relative to the
/// repository root), folding `.` and `..`; `None` when the result would
/// leave the repository or `rel` is absolute.
pub fn repo_join(from: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') || rel.contains('\\') {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').filter(|p| !p.is_empty()).collect();
    parts.pop();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            seg => parts.push(seg),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Loads presets for a target branch's config: a local preset named by a
/// file on the branch is fetched from that branch with
/// [`Forge::file_get`]; a preset missing there, or a path leaving the
/// repository, is an error (fail closed). Bundled presets, and presets
/// named by the personal layers, load as [`FsPresets`] does.
struct BranchPresets<'a> {
    forge: &'a dyn Forge,
    branch: String,
    disk: FsPresets,
}

impl PresetLoader for BranchPresets<'_> {
    fn load(&self, from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let PresetRef::Path(rel) = reference else {
            return self.disk.load(from, reference);
        };
        let prefix = branch_id(&self.branch, "");
        let Some(from_path) = from.strip_prefix(&prefix) else {
            return self.disk.load(from, reference);
        };
        let path = repo_join(from_path, rel).ok_or_else(|| {
            format!(
                "`{rel}` (from {from_path} on {}) leaves the repository",
                self.branch
            )
        })?;
        let text = self
            .forge
            .file_get(&self.branch, &path)
            .map_err(|e| format!("could not read {path} on {}: {e}", self.branch))?
            .ok_or_else(|| format!("{path} is not on {}", self.branch))?;
        Ok(PresetFile {
            id: branch_id(&self.branch, &path),
            origin: PresetOrigin::File {
                path: format!("{path} on {}", self.branch),
            },
            text,
        })
    }
}

/// Resolves `inputs`, loading bundled presets from `content` and local ones
/// relative to `root`. For callers (and tests) that gather inputs
/// themselves.
pub fn resolve_inputs(inputs: &Inputs, root: &Path, content: Source) -> Result<Resolved, Failure> {
    let presets = FsPresets {
        root: root.to_path_buf(),
        content,
    };
    Ok(config::resolve(inputs, &presets)?)
}

/// `devlore config show [--resolved] [--origin]`.
pub fn show(flags: Vec<String>, resolved: bool, origin: bool) -> Result<String, Failure> {
    let r = resolve(flags)?;
    Ok(if resolved {
        render::flat(&r.tree, origin)
    } else {
        render::yaml(&r.tree, origin)
    })
}

/// `devlore config get <key>`.
pub fn get(flags: Vec<String>, key: &str) -> Result<String, Failure> {
    let r = resolve(flags)?;
    let node = render::lookup(&r.tree, key)
        .ok_or_else(|| Failure::Message(format!("no key `{key}` in the resolved config")))?;
    Ok(format!("{}\n", render::get_output(node)))
}

/// `devlore config validate`.
pub fn validate(flags: Vec<String>) -> Result<String, Failure> {
    resolve(flags)?;
    Ok("config is valid\n".into())
}

/// `devlore config schema`.
pub fn schema() -> String {
    let schema = config::json_schema::json_schema();
    format!(
        "{}\n",
        serde_json::to_string_pretty(&schema).expect("a JSON value serializes")
    )
}

// ---------------------------------------------------------------------------
// config diff and config migrate (issue #15)

/// Loads an earlier release's bundled presets from its snapshot
/// (`content/releases/<version>/presets/`); local preset files from disk,
/// as today.
struct SnapshotPresets {
    version: String,
    disk: FsPresets,
}

impl PresetLoader for SnapshotPresets {
    fn load(&self, from: &str, reference: &PresetRef) -> Result<PresetFile, String> {
        let PresetRef::Bundled(name) = reference else {
            return self.disk.load(from, reference);
        };
        let rel = format!("releases/{}/presets/{name}.yaml", self.version);
        let bytes = self.disk.content.read(&rel).map_err(|err| match err {
            ContentError::NotFound { .. } => {
                format!("devlore {} had no preset `{name}`", self.version)
            }
            other => other.to_string(),
        })?;
        let text = String::from_utf8(bytes).map_err(|_| format!("{rel} is not UTF-8"))?;
        Ok(PresetFile {
            id: format!("bundled:{}:{name}", self.version),
            origin: PresetOrigin::Bundled {
                name: name.clone(),
                path: format!("content/{rel}"),
            },
            text,
        })
    }
}

/// `devlore config diff --since <version>`, with the layers and content
/// given (`gather` reads them for the binary).
pub fn diff_with(
    inputs: &Inputs,
    root: &Path,
    content: Source,
    since: &str,
) -> Result<String, Failure> {
    use devlore_core::config::diff;
    let version = since.trim().trim_start_matches('v').to_string();
    let known = content.subdirs("releases");
    if !known.contains(&version) {
        return Err(Failure::Message(format!(
            "this devlore has no snapshot of release {version}'s defaults and presets ({}): \
             `config diff` can only compare with a release it knows",
            if known.is_empty() {
                "it knows none yet".to_string()
            } else {
                format!("it knows {}", known.join(", "))
            }
        )));
    }
    let defaults = content
        .read(&format!("releases/{version}/defaults.yaml"))
        .map_err(|e| Failure::Message(e.to_string()))?;
    let defaults = String::from_utf8(defaults)
        .map_err(|_| Failure::Message(format!("release {version}'s defaults.yaml is not UTF-8")))?;
    let disk = FsPresets {
        root: root.to_path_buf(),
        content: content.clone(),
    };
    let baseline = diff::baseline_inputs(inputs.project.as_ref());
    let old = config::resolve_with_defaults(
        &baseline,
        &SnapshotPresets {
            version: version.clone(),
            disk: FsPresets {
                root: root.to_path_buf(),
                content,
            },
        },
        &defaults,
    )
    .map_err(|e| {
        Failure::Rendered(format!(
            "error: release {version}'s defaults and presets don't resolve with this devlore:\n{e}"
        ))
    })?;
    let new = config::resolve(&baseline, &disk)?;
    let changes = diff::diff(&old.tree, &new.tree);
    let mut overridden = Vec::new();
    for (layer, file) in [
        (config::Layer::Project, &inputs.project),
        (config::Layer::User, &inputs.user),
        (config::Layer::Local, &inputs.local),
    ] {
        let Some(file) = file else { continue };
        let source = std::sync::Arc::new(config::Source {
            layer,
            kind: config::SourceKind::File {
                path: file.path.clone(),
            },
            text: file.text.clone(),
        });
        if let Ok(node) = config::tree::parse(&source) {
            for o in diff::overridden(&changes, &node) {
                if !overridden.iter().any(|x: &diff::Overridden| x.key == o.key) {
                    overridden.push(o);
                }
            }
        }
    }
    Ok(diff::render(&version, &changes, &overridden))
}

/// `devlore config diff --since <version>`.
pub fn diff(flags: Vec<String>, since: &str) -> Result<String, Failure> {
    let (inputs, presets) = gather(flags)?;
    diff_with(&inputs, &presets.root, presets.content, since)
}

/// Writes every `(path, text)` or none: each text goes to a new file next
/// to its path first (with the path's permissions, synced); only when all
/// are written are they renamed into place. A failure before the renames
/// removes the new files and leaves every path as it was.
fn write_all_in_place(writes: &[(PathBuf, String)]) -> Result<(), String> {
    use std::io::Write;
    let mut temps: Vec<(PathBuf, &Path)> = Vec::new();
    let cleanup = |temps: &[(PathBuf, &Path)]| {
        for (tmp, _) in temps {
            let _ = std::fs::remove_file(tmp);
        }
    };
    for (path, text) in writes {
        let made = (|| -> io::Result<PathBuf> {
            let perms = std::fs::metadata(path)?.permissions();
            let dir = path.parent().unwrap_or(Path::new("."));
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let tmp = dir.join(format!(".{name}.migrate-{}", std::process::id()));
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)?;
            let written = f
                .write_all(text.as_bytes())
                .and_then(|()| f.set_permissions(perms))
                .and_then(|()| f.sync_all());
            if let Err(e) = written {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            Ok(tmp)
        })();
        match made {
            Ok(tmp) => temps.push((tmp, path)),
            Err(e) => {
                cleanup(&temps);
                return Err(format!(
                    "could not write {}: {e}; nothing was changed",
                    path.display()
                ));
            }
        }
    }
    for (i, (tmp, path)) in temps.iter().enumerate() {
        if let Err(e) = std::fs::rename(tmp, path) {
            cleanup(&temps[i..]);
            return Err(format!(
                "could not replace {}: {e} (files before it were migrated)",
                path.display()
            ));
        }
    }
    Ok(())
}

/// `devlore config migrate` with the migrations given (the binary passes
/// `devlore_core::config::migrate::MIGRATIONS`): every layer file with an
/// older `version:` is rewritten in place, after the whole result resolves
/// (`config validate`), or nothing is written.
pub fn migrate_with(
    migrations: &[devlore_core::config::migrate::Migration],
    current: i64,
    root: &Path,
    content: Source,
    mut inputs: Inputs,
    paths: &[(String, PathBuf)],
) -> Result<String, Failure> {
    use devlore_core::config::migrate::{Migrated, migrate};
    let mut out = String::new();
    let mut writes: Vec<(PathBuf, String)> = Vec::new();
    for file in [&mut inputs.project, &mut inputs.user, &mut inputs.local]
        .into_iter()
        .flatten()
    {
        match migrate(&file.text, &file.path, migrations, current).map_err(Failure::Message)? {
            Migrated::Current => {}
            Migrated::Rewritten {
                from,
                to,
                text,
                notes,
            } => {
                out.push_str(&format!("{}: version {from} → {to}\n", file.path));
                for n in notes {
                    out.push_str(&format!("  {n}\n"));
                }
                let on_disk = paths
                    .iter()
                    .find(|(shown, _)| *shown == file.path)
                    .map(|(_, p)| p.clone())
                    .ok_or_else(|| Failure::Message(format!("can't find {} on disk", file.path)))?;
                writes.push((on_disk, text.clone()));
                file.text = text;
            }
        }
    }
    if writes.is_empty() {
        return Ok(format!(
            "Nothing to migrate: every config file is at schema version {current} (or names none).\n"
        ));
    }
    // `config validate` on the result before anything is written.
    resolve_inputs(&inputs, root, content).map_err(|f| match f {
        Failure::Rendered(t) => Failure::Rendered(format!(
            "{t}\nthe migrated config doesn't validate, so nothing was written"
        )),
        other => other,
    })?;
    write_all_in_place(&writes).map_err(Failure::Message)?;
    out.push_str("config is valid\n");
    Ok(out)
}

/// `devlore config migrate`.
pub fn migrate(flags: Vec<String>) -> Result<String, Failure> {
    let (inputs, presets) = gather(flags)?;
    let cwd = std::env::current_dir()
        .map_err(|e| Failure::Message(format!("could not read the working directory: {e}")))?;
    let dot = project_root(&cwd).join(".devlore");
    let mut paths = vec![
        (".devlore/config.yaml".to_string(), dot.join("config.yaml")),
        (
            ".devlore/config.local.yaml".to_string(),
            dot.join("config.local.yaml"),
        ),
    ];
    if let Some(user) = user_config_path() {
        paths.push((tilde(&user), user));
    }
    migrate_with(
        devlore_core::config::migrate::MIGRATIONS,
        devlore_core::config::model::CONFIG_VERSION,
        &presets.root,
        presets.content,
        inputs,
        &paths,
    )
}

#[cfg(test)]
mod tests {
    use super::{repo_join, write_all_in_place};

    #[test]
    fn preset_paths_stay_inside_the_repository() {
        let from = ".devlore/config.yaml";
        assert_eq!(
            repo_join(from, "./presets/x.yaml").as_deref(),
            Some(".devlore/presets/x.yaml")
        );
        assert_eq!(
            repo_join(from, "../presets/house.yaml").as_deref(),
            Some("presets/house.yaml")
        );
        assert_eq!(repo_join(from, "../../up.yaml"), None);
        assert_eq!(repo_join(from, "/etc/x.yaml"), None);
        assert_eq!(repo_join(from, ".."), None);
        assert_eq!(
            repo_join(".devlore/presets/x.yaml", "y.yaml").as_deref(),
            Some(".devlore/presets/y.yaml")
        );
    }

    #[test]
    fn migrated_files_are_written_all_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.yaml");
        std::fs::write(&first, "old\n").unwrap();
        // The second can't be written (its directory is missing).
        let second = dir.path().join("missing/b.yaml");
        let err = write_all_in_place(&[(first.clone(), "new\n".into()), (second, "new\n".into())])
            .unwrap_err();
        assert!(err.contains("nothing was changed"), "{err}");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "old\n");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temporary left"
        );
        write_all_in_place(&[(first.clone(), "new\n".into())]).unwrap();
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "new\n");
    }
}
