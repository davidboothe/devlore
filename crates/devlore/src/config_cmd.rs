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

pub fn resolve(flags: Vec<String>) -> Result<Resolved, Failure> {
    let (inputs, presets) = gather(flags)?;
    Ok(config::resolve(&inputs, &presets)?)
}

/// The config with the shared file of target branch `branch` (`text`, its
/// `.devlore/config.yaml`, or `None` when it has none) as the project layer
/// in place of the worktree's (ADR 0020). The personal layers stay: they
/// can't set shared keys.
pub fn resolve_for_branch(branch: &str, text: Option<&str>) -> Result<Resolved, Failure> {
    let (mut inputs, presets) = gather(Vec::new())?;
    inputs.project = text.map(|text| FileInput {
        path: format!(".devlore/config.yaml on {branch}"),
        id: format!("branch:{branch}:.devlore/config.yaml"),
        text: text.to_string(),
    });
    Ok(config::resolve(&inputs, &presets)?)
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
