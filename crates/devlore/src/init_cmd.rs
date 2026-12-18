//! `devlore init` (issue #13; distribution.md, "Installing into a
//! project"): config, skill stubs, agent wrappers, permissions and
//! `.gitignore`, in that order, then it offers `devlore forge setup`.
//!
//! - **Owned files.** A file `init` writes carries the `devlore:stub v<n>`
//!   marker ([`install::stub_marker`]); only those are ever rewritten, and
//!   an existing file without it is left alone and reported. The config is
//!   written once and never rewritten. `.claude/settings.json` and
//!   `.gitignore` are merged: one rule, one line, nothing else changes.
//! - **Idempotent.** Each file is compared with what `init` would write,
//!   and only a difference is written: a second run changes 0 files.
//! - **`--refresh`** rewrites only the stubs and the wrappers.
//! - **No secrets.** `init` never asks for or writes a token: tokens go in
//!   with `devlore auth set`, into the OS keychain.
//! - **Codex** has no permissions file devlore could confirm (#13
//!   Constraints), so `init` says what to allow by hand.
//!
//! [`stub_notice`] is the one-line notice every command prints (on
//! stderr) when the project's stubs are older than the binary's stub set.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use devlore_core::config::model::ForgeKind;
use devlore_core::config::{FileInput, Inputs};
use devlore_core::install::{self, StubSet};

use crate::content::{ContentError, Source};
use crate::{Failure, Output};

/// Where the stub set is described in `content/`.
pub const STUB_SET_PATH: &str = "stubs.txt";
/// Where stubs go, relative to the project root.
pub const STUBS_DIR: &str = ".agents/skills";
/// The Claude Code skills folder.
const CLAUDE_SKILLS: &str = ".claude/skills";
/// The Claude Code agents folder.
const CLAUDE_AGENTS: &str = ".claude/agents";
/// The Claude Code settings file.
const CLAUDE_SETTINGS: &str = ".claude/settings.json";
/// The project config.
const CONFIG: &str = ".devlore/config.yaml";

/// Every answer `init` can take as a flag.
#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    pub preset: Option<String>,
    pub forge_kind: Option<ForgeKind>,
    pub forge_url: Option<String>,
    pub repo: Option<String>,
    pub agent_user: Option<String>,
    pub reviewer_user: Option<String>,
    /// Take every default; a missing required answer is an error.
    pub yes: bool,
    /// Rewrite stubs and wrappers only.
    pub refresh: bool,
    /// Run `forge setup` when done, without asking.
    pub forge_setup: bool,
}

/// How `init` asks the human (interactive mode only).
pub trait Prompt {
    /// Prints `question` with `default` and reads one answer; an empty
    /// answer (or none) is the default.
    fn ask(&mut self, question: &str, default: &str) -> String;
    /// Asks a yes/no question, yes by default.
    fn confirm(&mut self, question: &str) -> bool;
}

/// A prompt that always takes the default (`--yes`).
pub struct Defaults;

impl Prompt for Defaults {
    fn ask(&mut self, _question: &str, default: &str) -> String {
        default.to_string()
    }
    fn confirm(&mut self, _question: &str) -> bool {
        false
    }
}

/// What `init` did.
#[derive(Debug)]
pub struct Initialized {
    pub output: Output,
    /// The human asked for `forge setup` to run now.
    pub run_forge_setup: bool,
}

/// The stub set the binary ships.
pub fn stub_set(source: &Source) -> Result<StubSet, Failure> {
    let bytes = source
        .read(STUB_SET_PATH)
        .map_err(|e| Failure::Message(e.to_string()))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Failure::Message(format!("content/{STUB_SET_PATH} is not UTF-8")))?;
    StubSet::parse(&text).map_err(Failure::Message)
}

/// The forge as a git remote names it: kind, web URL (when the remote is
/// HTTP(S)) and `owner/repo`. github.com is GitHub; any other host is
/// taken for a Gitea.
pub fn parse_remote(url: &str) -> Option<(ForgeKind, Option<String>, String)> {
    let url = url.trim();
    let (host, web, path) = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        let scheme = if url.starts_with("https://") {
            "https"
        } else {
            "http"
        };
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?;
        (
            host.to_string(),
            Some(format!("{scheme}://{host}")),
            path.to_string(),
        )
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit('@').next()?.split(':').next()?;
        (host.to_string(), None, path.to_string())
    } else {
        // scp-like: git@host:owner/repo.git
        let (authority, path) = url.split_once(':')?;
        let host = authority.rsplit('@').next()?;
        (host.to_string(), None, path.to_string())
    };
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let repo = format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    let bare = host.split(':').next().unwrap_or(&host);
    if bare.eq_ignore_ascii_case("github.com") {
        return Some((ForgeKind::Github, None, repo));
    }
    // A Gitea served under a sub-path keeps it in its URL.
    let web = web.map(|w| {
        let prefix = &parts[..parts.len() - 2];
        if prefix.is_empty() {
            w
        } else {
            format!("{w}/{}", prefix.join("/"))
        }
    });
    Some((ForgeKind::Gitea, web, repo))
}

/// Whether `url` has userinfo (`scheme://user[:secret]@host`).
fn has_userinfo(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/')
        .next()
        .is_some_and(|authority| authority.contains('@'))
}

/// `git remote get-url origin` in `root`.
fn origin_url(root: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The directory `init` installs into: the git checkout's top level, else
/// the working directory.
pub fn install_root(cwd: &Path) -> PathBuf {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output();
    match out {
        Ok(out) if out.status.success() => {
            let top = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if top.is_empty() {
                cwd.to_path_buf()
            } else {
                PathBuf::from(top)
            }
        }
        _ => cwd.to_path_buf(),
    }
}

/// The preset a project most likely wants: `webapp-nuxt` with Nuxt in
/// `package.json`, `webapp` with any `package.json`, else `base`.
fn detect_preset(root: &Path) -> &'static str {
    match fs::read_to_string(root.join("package.json")) {
        Ok(text) if text.contains("\"nuxt\"") => "webapp-nuxt",
        Ok(_) => "webapp",
        Err(_) => "base",
    }
}

/// A YAML scalar: plain when safe, double-quoted otherwise.
fn yaml_scalar(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:-@".contains(c))
        && !value.starts_with(['-', ':', '@'])
        && !matches!(
            value,
            "true" | "false" | "null" | "yes" | "no" | "on" | "off"
        );
    if plain {
        value.to_string()
    } else {
        serde_json::to_string(value).expect("a string serializes")
    }
}

fn read_opt(path: &Path) -> Result<Option<String>, Failure> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Failure::Message(format!(
            "could not read {}: {e}",
            path.display()
        ))),
    }
}

/// Why `init` won't write `rel` (relative to `root`): a link anywhere on
/// its path (a link could send the write outside the repository), or a
/// parent that resolves outside `root`. `None` when it's safe.
fn unsafe_path(root: &Path, rel: &str) -> Option<String> {
    let mut cur = root.to_path_buf();
    let mut shown = PathBuf::new();
    for part in Path::new(rel).components() {
        cur.push(part);
        shown.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Some(format!(
                    "{} is a link: devlore doesn't write through links",
                    shown.display()
                ));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    // The deepest existing ancestor must resolve inside the root.
    let base = match root.canonicalize() {
        Ok(b) => b,
        Err(e) => return Some(format!("{}: {e}", root.display())),
    };
    let mut probe = root.join(rel);
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    match probe.canonicalize() {
        Ok(real) if real.starts_with(&base) => None,
        Ok(real) => Some(format!(
            "{rel} resolves outside the repository ({})",
            real.display()
        )),
        Err(e) => Some(format!("{rel}: {e}")),
    }
}

/// Writes `text` to `rel` atomically: a temporary file in the same
/// directory, then a rename over the old one, so a crash never leaves it
/// half written. Callers check [`unsafe_path`] first.
fn write_file(root: &Path, rel: &str, text: &str) -> Result<(), Failure> {
    let path = root.join(rel);
    let dir = path.parent().unwrap_or(root);
    fs::create_dir_all(dir)
        .map_err(|e| Failure::Message(format!("could not create {}: {e}", dir.display())))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // A new file (never one planted at the name: `create_new` doesn't
    // follow links), with an unguessable suffix and the target's mode from
    // the start.
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    // An existing file's permissions, kept exactly (the open mode is
    // narrowed by the umask, so they're set again on the open file).
    let existing = fs::symlink_metadata(&path).ok().map(|m| m.permissions());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = existing
            .as_ref()
            .map(|p| p.mode() & 0o7777)
            .unwrap_or(0o644);
        options.mode(mode);
    }
    let (tmp, mut file) = loop {
        let tmp = dir.join(format!(".{name}.devlore-{}.tmp", random_suffix()));
        match options.open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(Failure::Message(format!("could not write {rel}: {e}")));
            }
        }
    };
    let result = match existing {
        Some(perms) => file.set_permissions(perms),
        None => Ok(()),
    }
    .and_then(|()| io::Write::write_all(&mut file, text.as_bytes()))
    .and_then(|()| file.sync_all())
    .and_then(|()| fs::rename(&tmp, &path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(|e| Failure::Message(format!("could not write {rel}: {e}")))
}

/// 16 hex digits no other run picks: the clock, the process and a
/// counter, hashed.
fn random_suffix() -> String {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    h.write_u32(std::process::id());
    h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", h.finish())
}

/// The file a temporary file of [`write_file`]'s is for, from its name
/// `.<file>.devlore-<16 hex>.tmp`, or `None` for any other name.
fn init_temp_target(name: &str) -> Option<&str> {
    let rest = name.strip_prefix('.')?.strip_suffix(".tmp")?;
    let (file, hex) = rest.rsplit_once(".devlore-")?;
    (!file.is_empty() && hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(file)
}

/// Removes temporary files an interrupted `init` left behind: only
/// regular files named as [`write_file`] names them, for a file `init`
/// writes in that very folder, in folders inside the repository.
fn remove_stale_temps(root: &Path, set: &StubSet) {
    let mut written: Vec<(String, Vec<String>)> = vec![
        (String::new(), vec![".gitignore".into()]),
        (".devlore".into(), vec!["config.yaml".into()]),
        (".claude".into(), vec!["settings.json".into()]),
        (
            CLAUDE_AGENTS.into(),
            set.agents
                .iter()
                .map(|r| format!("devlore-{r}.md"))
                .collect(),
        ),
    ];
    written.extend(set.skills.iter().map(|s| {
        (
            format!("{STUBS_DIR}/devlore-{s}"),
            vec!["SKILL.md".to_string()],
        )
    }));
    for (rel, files) in written {
        if !rel.is_empty() && unsafe_path(root, &rel).is_some() {
            continue;
        }
        let Ok(entries) = fs::read_dir(root.join(&rel)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let regular = entry.file_type().is_ok_and(|t| t.is_file());
            let ours = init_temp_target(&name).is_some_and(|f| files.iter().any(|w| w == f));
            if regular && ours {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(unix)]
fn symlink(target: &str, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &str, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "links need macOS or Linux",
    ))
}

/// One line of the `Writing` list.
struct Change {
    mark: char,
    path: String,
    note: String,
}

/// What `init` writes and says.
struct Plan<'a> {
    root: &'a Path,
    changes: Vec<Change>,
    warnings: Vec<String>,
    /// Writes refused (they would leave the repository): `init` exits 1.
    refused: Vec<String>,
    /// The binary's stub set version.
    version: u32,
}

impl Plan<'_> {
    fn changed(&mut self, mark: char, path: impl Into<String>, note: impl Into<String>) {
        self.changes.push(Change {
            mark,
            path: path.into(),
            note: note.into(),
        });
    }

    /// Writes `text` to the owned file `rel`: created when missing,
    /// rewritten when it carries the marker and differs, left alone (and
    /// reported) when it has no marker.
    /// Whether `rel` may be written; records a refusal when not.
    fn safe(&mut self, rel: &str) -> bool {
        match unsafe_path(self.root, rel) {
            None => true,
            Some(why) => {
                self.refused.push(why);
                false
            }
        }
    }

    fn owned(&mut self, rel: &str, text: &str) -> Result<(), Failure> {
        if !self.safe(rel) {
            return Ok(());
        }
        match read_opt(&self.root.join(rel))? {
            None => {
                write_file(self.root, rel, text)?;
                self.changed('+', rel, "");
            }
            Some(old) if old == text => {}
            Some(old) if install::stub_version(&old).is_some_and(|v| v > self.version) => {
                self.warnings.push(format!(
                    "{rel} is from stub set v{}, newer than this devlore's v{}: left as it is \
                     (update devlore)",
                    install::stub_version(&old).unwrap_or_default(),
                    self.version
                ))
            }
            Some(old) if install::stub_version(&old).is_some() => {
                write_file(self.root, rel, text)?;
                self.changed('~', rel, "");
            }
            Some(_) => self.warnings.push(format!(
                "{rel} exists without the devlore marker: left as it is"
            )),
        }
        Ok(())
    }

    /// Makes `rel` a link to `target`, unless something is there already.
    fn link(&mut self, rel: &str, target: &str) -> Result<(), Failure> {
        // The parent must be a real folder in the repository; `rel` itself
        // may be the link devlore manages.
        let parent = Path::new(rel)
            .parent()
            .map(|p| p.to_string_lossy().into_owned());
        if let Some(parent) = parent.filter(|p| !p.is_empty())
            && !self.safe(&parent)
        {
            return Ok(());
        }
        let path = self.root.join(rel);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let to = fs::read_link(&path).unwrap_or_default();
                if to != Path::new(target) {
                    self.warnings.push(format!(
                        "{rel} links to {} rather than {target}: left as it is",
                        to.display()
                    ));
                }
                Ok(())
            }
            Ok(_) => {
                self.warnings
                    .push(format!("{rel} exists and isn't a link: left as it is"));
                Ok(())
            }
            Err(_) => {
                if let Some(dir) = path.parent() {
                    fs::create_dir_all(dir).map_err(|e| {
                        Failure::Message(format!("could not create {}: {e}", dir.display()))
                    })?;
                }
                symlink(target, &path)
                    .map_err(|e| Failure::Message(format!("could not link {rel}: {e}")))?;
                self.changed('~', format!("{rel} -> {target}"), "");
                Ok(())
            }
        }
    }
}

/// The answers for a new config.
struct Answers {
    kind: ForgeKind,
    url: Option<String>,
    repo: String,
    from_remote: bool,
    preset: String,
    agent: String,
    reviewer: String,
}

fn missing(what: &str) -> Failure {
    Failure::Message(format!("missing required answer: {what}"))
}

fn kind_name(kind: ForgeKind) -> &'static str {
    match kind {
        ForgeKind::Github => "github",
        ForgeKind::Gitea => "gitea",
    }
}

/// Collects the forge, preset and identities from flags, the git remote,
/// and (interactive) the human. Prints the summary lines.
fn answers(
    root: &Path,
    opts: &InitOptions,
    prompt: &mut dyn Prompt,
    out: &mut String,
) -> Result<Answers, Failure> {
    let remote = origin_url(root).and_then(|u| parse_remote(&u));
    let interactive = !opts.yes;
    let from_remote = opts.forge_kind.is_none() && opts.repo.is_none() && remote.is_some();
    let kind = match (opts.forge_kind, &remote) {
        (Some(k), _) => k,
        (None, Some((k, _, _))) => *k,
        (None, None) if interactive => {
            match prompt.ask("Forge kind (github or gitea)", "gitea").as_str() {
                "github" => ForgeKind::Github,
                "gitea" => ForgeKind::Gitea,
                other => {
                    return Err(Failure::Message(format!(
                        "`{other}` is not github or gitea"
                    )));
                }
            }
        }
        (None, None) => {
            return Err(missing(
                "no git remote `origin` to detect the forge from: pass --forge-kind, \
                 --forge-url and --repo",
            ));
        }
    };
    let detected = remote.as_ref().filter(|(k, _, _)| *k == kind);
    let repo = match (&opts.repo, detected) {
        (Some(r), _) => r.clone(),
        (None, Some((_, _, r))) => r.clone(),
        (None, None) if interactive => prompt.ask("Repository (owner/name)", ""),
        (None, None) => return Err(missing("--repo (owner/name)")),
    };
    if repo.split('/').filter(|p| !p.is_empty()).count() != 2 {
        return Err(Failure::Message(format!(
            "repo `{repo}` is not `owner/name`"
        )));
    }
    let url = match kind {
        ForgeKind::Github => None,
        ForgeKind::Gitea => Some(
            match (&opts.forge_url, detected.and_then(|d| d.1.clone())) {
                (Some(u), _) => u.trim_end_matches('/').to_string(),
                (None, Some(u)) => u,
                (None, None) if interactive => prompt.ask("Gitea URL", ""),
                (None, None) => return Err(missing("--forge-url (the Gitea's web URL)")),
            },
        ),
    };
    if url.as_deref() == Some("") {
        return Err(missing("the Gitea's URL (--forge-url)"));
    }
    if let Some(u) = &url
        && has_userinfo(u)
    {
        return Err(Failure::Message(
            "the Gitea URL holds a user name or token (`user:token@host`); give it without \
             one: the config is committed, and tokens go in with `devlore auth set`"
                .into(),
        ));
    }
    out.push_str(&format!(
        "{:<14}{}  {}{}{}\n",
        "Forge",
        kind_name(kind),
        url.as_deref().map(|u| format!("{u}  ")).unwrap_or_default(),
        repo,
        if from_remote {
            "   (from git remote origin)"
        } else {
            ""
        }
    ));
    let preset = match &opts.preset {
        Some(p) => p.clone(),
        None if interactive => prompt.ask("Preset", detect_preset(root)),
        None => detect_preset(root).to_string(),
    };
    out.push_str(&format!("{:<14}{preset}\n", "Preset"));
    let default_agent = match kind {
        ForgeKind::Gitea => Some("agent".to_string()),
        ForgeKind::Github => None,
    };
    let agent = match (&opts.agent_user, default_agent) {
        (Some(a), _) => a.clone(),
        (None, Some(d)) if interactive => prompt.ask("Agent account", &d),
        (None, Some(d)) => d,
        (None, None) if interactive => prompt.ask("Machine account (GitHub)", ""),
        (None, None) => {
            return Err(missing(
                "--agent-user (GitHub's machine account; every identity acts as it)",
            ));
        }
    };
    if agent.is_empty() {
        return Err(missing("the agent account (--agent-user)"));
    }
    let default_reviewer = match kind {
        ForgeKind::Gitea => "reviewer".to_string(),
        ForgeKind::Github => agent.clone(),
    };
    let reviewer = match &opts.reviewer_user {
        Some(r) => r.clone(),
        None if interactive => prompt.ask("Reviewer account", &default_reviewer),
        None => default_reviewer,
    };
    out.push_str(&format!(
        "{:<14}agent: {agent}   reviewer: {reviewer}\n",
        "Identities"
    ));
    Ok(Answers {
        kind,
        url,
        repo,
        from_remote,
        preset,
        agent,
        reviewer,
    })
}

/// The project config `init` writes. No secrets: tokens never go here.
fn config_text(a: &Answers) -> String {
    let mut text = String::from(
        "# devlore project config: the team's shared policy, committed.\n\
         # Personal settings (which agent plays a role, token sources, your own\n\
         # `human` login) go in ~/.config/devlore/config.yaml or\n\
         # .devlore/config.local.yaml, never here. Tokens go in the OS keychain:\n\
         # `devlore auth set <identity>`.\n\
         version: 1\n",
    );
    text.push_str(&format!(
        "devlore: {}\n",
        yaml_scalar(&install::min_range(env!("CARGO_PKG_VERSION")))
    ));
    text.push_str(&format!("extends: {}\n", yaml_scalar(&a.preset)));
    text.push_str("forge:\n");
    text.push_str(&format!("  kind: {}\n", kind_name(a.kind)));
    if let Some(url) = &a.url {
        text.push_str(&format!("  url: {}\n", yaml_scalar(url)));
    }
    text.push_str(&format!("  repo: {}\n", yaml_scalar(&a.repo)));
    text.push_str("identities:\n");
    text.push_str(&format!("  agent: {{ user: {} }}\n", yaml_scalar(&a.agent)));
    text.push_str(&format!(
        "  reviewer: {{ user: {} }}\n",
        yaml_scalar(&a.reviewer)
    ));
    let _ = a.from_remote;
    text
}

/// Checks `text` resolves as a project config (the preset exists, every
/// key is known) before anything is written.
fn check_config(text: &str, root: &Path, source: &Source) -> Result<(), Failure> {
    let inputs = Inputs {
        project: Some(FileInput {
            path: CONFIG.into(),
            id: CONFIG.into(),
            text: text.to_string(),
        }),
        ..Inputs::default()
    };
    crate::config_cmd::resolve_inputs(&inputs, root, source.clone()).map(drop)
}

fn content_text(source: &Source, rel: &str) -> Result<String, Failure> {
    let bytes = source.read(rel).map_err(|e| match e {
        ContentError::NotFound { .. } => Failure::Message(format!(
            "the stub set names content/{rel}, which is missing"
        )),
        other => Failure::Message(other.to_string()),
    })?;
    String::from_utf8(bytes).map_err(|_| Failure::Message(format!("content/{rel} is not UTF-8")))
}

/// Writes the stubs and wrappers of `set` (both `init` and `--refresh`).
fn stubs(plan: &mut Plan<'_>, source: &Source, set: &StubSet) -> Result<(), Failure> {
    for skill in &set.skills {
        let text = content_text(source, &format!("skills/{skill}/SKILL.md"))?;
        let description = install::front_matter_field(&text, "description").unwrap_or_default();
        let stub = install::render_stub(skill, &description, set.version);
        plan.owned(&format!("{STUBS_DIR}/devlore-{skill}/SKILL.md"), &stub)?;
    }
    Ok(())
}

fn wrappers(plan: &mut Plan<'_>, source: &Source, set: &StubSet) -> Result<(), Failure> {
    for role in &set.agents {
        let text = content_text(source, &format!("roles/{role}.md"))?;
        let wrapper = install::render_wrapper(role, &install::role_summary(&text), set.version);
        plan.owned(&format!("{CLAUDE_AGENTS}/devlore-{role}.md"), &wrapper)?;
    }
    Ok(())
}

/// Links `.claude/skills` to the stubs, or each stub into a real folder
/// (ADR 0023).
fn claude_links(plan: &mut Plan<'_>, set: &StubSet) -> Result<(), Failure> {
    let path = plan.root.join(CLAUDE_SKILLS);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {
            for skill in &set.skills {
                plan.link(
                    &format!("{CLAUDE_SKILLS}/devlore-{skill}"),
                    &format!("../../{STUBS_DIR}/devlore-{skill}"),
                )?;
            }
            Ok(())
        }
        _ => plan.link(CLAUDE_SKILLS, &format!("../{STUBS_DIR}")),
    }
}

/// `devlore init [--refresh]` in `root`.
pub fn init(
    root: &Path,
    source: &Source,
    opts: &InitOptions,
    prompt: &mut dyn Prompt,
) -> Result<Initialized, Failure> {
    let set = stub_set(source)?;
    remove_stale_temps(root, &set);
    let mut head = String::new();
    let mut plan = Plan {
        root,
        changes: Vec::new(),
        warnings: Vec::new(),
        refused: Vec::new(),
        version: set.version,
    };
    let mut settings_changed = false;
    if opts.refresh {
        stubs(&mut plan, source, &set)?;
        wrappers(&mut plan, source, &set)?;
    } else {
        // 1. Config: written once, never rewritten.
        if let Some(why) = unsafe_path(root, CONFIG) {
            return Err(Failure::Message(format!("{why}; nothing was written")));
        }
        if read_opt(&root.join(CONFIG))?.is_none() {
            let a = answers(root, opts, prompt, &mut head)?;
            let text = config_text(&a);
            check_config(&text, root, source)?;
            write_file(root, CONFIG, &text)?;
            plan.changed('+', CONFIG, "");
        } else if opts.preset.is_some()
            || opts.forge_kind.is_some()
            || opts.forge_url.is_some()
            || opts.repo.is_some()
            || opts.agent_user.is_some()
            || opts.reviewer_user.is_some()
        {
            plan.warnings.push(format!(
                "{CONFIG} exists: --preset, --forge-*, --repo and the --*-user flags were \
                 ignored (init never rewrites the config; edit it by hand)"
            ));
        }
        // 2. Skill stubs, linked for Claude Code.
        stubs(&mut plan, source, &set)?;
        claude_links(&mut plan, &set)?;
        // 3. Agent wrappers.
        wrappers(&mut plan, source, &set)?;
        // 4. Permissions.
        let settings = if plan.safe(CLAUDE_SETTINGS) {
            Some(read_opt(&root.join(CLAUDE_SETTINGS))?)
        } else {
            None
        };
        match settings
            .as_ref()
            .map(|s| install::allow_devlore(s.as_deref()))
            .unwrap_or(Ok(None))
        {
            Ok(Some(text)) => {
                write_file(root, CLAUDE_SETTINGS, &text)?;
                plan.changed(
                    '~',
                    CLAUDE_SETTINGS,
                    format!("(added {})", install::CLAUDE_RULE),
                );
                settings_changed = true;
            }
            Ok(None) => {}
            Err(e) => plan.warnings.push(format!(
                "{CLAUDE_SETTINGS}: {e}; left as it is. Add \"{}\" to permissions.allow by hand",
                install::CLAUDE_RULE
            )),
        }
        // 5. .gitignore.
        let ignore = if plan.safe(".gitignore") {
            Some(read_opt(&root.join(".gitignore"))?)
        } else {
            None
        };
        if let Some(text) =
            ignore.and_then(|i| install::gitignore_add(i.as_deref(), install::LOCAL_CONFIG_IGNORE))
        {
            write_file(root, ".gitignore", &text)?;
            plan.changed(
                '~',
                ".gitignore",
                format!("(added {})", install::LOCAL_CONFIG_IGNORE),
            );
        }
    }

    let mut stdout = String::new();
    if !head.is_empty() {
        stdout.push_str(&head);
        stdout.push('\n');
    }
    if plan.changes.is_empty() {
        stdout.push_str("Everything is up to date. 0 files changed.\n");
    } else {
        stdout.push_str("Writing\n");
        let width = plan
            .changes
            .iter()
            .filter(|c| !c.note.is_empty())
            .map(|c| c.path.chars().count())
            .max()
            .unwrap_or(0)
            .max(32);
        for c in &plan.changes {
            if c.note.is_empty() {
                stdout.push_str(&format!("  {} {}\n", c.mark, c.path));
            } else {
                stdout.push_str(&format!("  {} {:<width$} {}\n", c.mark, c.path, c.note));
            }
        }
    }
    for w in &plan.warnings {
        stdout.push_str(&format!("  ! {w}\n"));
    }
    let mut said = std::collections::BTreeSet::new();
    for r in &plan.refused {
        if said.insert(r) {
            stdout.push_str(&format!("  ✗ {r}: not written\n"));
        }
    }
    if settings_changed {
        stdout.push_str(
            "\nCodex has no project permissions file devlore can write: allow `devlore` \
             commands in Codex's own approval settings by hand.\n",
        );
    }
    let mut run_forge_setup = false;
    if !opts.refresh && !plan.changes.is_empty() && plan.refused.is_empty() {
        stdout.push('\n');
        if opts.forge_setup {
            run_forge_setup = true;
        } else if opts.yes {
            stdout.push_str("Forge setup was not run. Run it next:\n  devlore forge setup\n");
        } else {
            run_forge_setup = prompt.confirm("Run `devlore forge setup` now? [Y/n]");
            if !run_forge_setup {
                stdout.push_str("Run it when ready:\n  devlore forge setup\n");
            }
        }
    }
    let success = plan.refused.is_empty();
    Ok(Initialized {
        output: Output {
            stdout,
            stderr: String::new(),
            success,
        },
        run_forge_setup: run_forge_setup && success,
    })
}

/// The stub set version of the project's oldest stub, or `None` when it
/// has no devlore stubs.
pub fn project_stub_version(root: &Path) -> Option<u32> {
    let dir = fs::read_dir(root.join(STUBS_DIR)).ok()?;
    dir.filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("devlore-"))
        .filter_map(|e| fs::read_to_string(e.path().join("SKILL.md")).ok())
        .filter_map(|text| install::stub_version(&text))
        .min()
}

/// The one-line notice every command prints when the project's stubs are
/// older than the binary's stub set, or `None`. Cheap: it reads the stub
/// set and a few small files, and says nothing when anything is missing.
pub fn stub_notice(root: &Path, source: &Source) -> Option<String> {
    let project = project_stub_version(root)?;
    let binary = stub_set(source).ok()?.version;
    (project < binary).then(|| {
        format!(
            "notice: devlore has skill stub set v{binary}, this project has v{project}: \
             run `devlore init --refresh`\n"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_name_the_forge_and_repo() {
        assert_eq!(
            parse_remote("http://fynix-dev:3000/Fynix/example.git"),
            Some((
                ForgeKind::Gitea,
                Some("http://fynix-dev:3000".into()),
                "Fynix/example".into()
            ))
        );
        assert_eq!(
            parse_remote("git@github.com:acme/app.git"),
            Some((ForgeKind::Github, None, "acme/app".into()))
        );
        assert_eq!(
            parse_remote("https://token@github.com/acme/app"),
            Some((ForgeKind::Github, None, "acme/app".into()))
        );
        assert_eq!(
            parse_remote("https://git.example.com/sub/o/r.git"),
            Some((
                ForgeKind::Gitea,
                Some("https://git.example.com/sub".into()),
                "o/r".into()
            ))
        );
        assert_eq!(
            parse_remote("ssh://git@gitea.lan:2222/o/r.git"),
            Some((ForgeKind::Gitea, None, "o/r".into()))
        );
        assert_eq!(parse_remote("nonsense"), None);
    }

    #[test]
    fn only_inits_own_temp_names_are_stale_temps() {
        assert_eq!(
            init_temp_target(".settings.json.devlore-0123456789abcdef.tmp"),
            Some("settings.json")
        );
        assert_eq!(
            init_temp_target("settings.json.devlore-0123456789abcdef.tmp"),
            None
        );
        assert_eq!(init_temp_target(".settings.json.devlore-123.tmp"), None);
        assert_eq!(init_temp_target(".x.devlore-0123456789abcdeg.tmp"), None);
        assert_eq!(init_temp_target(".devlore-0123456789abcdef.tmp"), None);
        assert_ne!(random_suffix(), random_suffix());
    }

    #[test]
    fn yaml_scalars_quote_only_when_needed() {
        assert_eq!(yaml_scalar("http://h:3000"), "http://h:3000");
        assert_eq!(yaml_scalar(">=0.0"), "\">=0.0\"");
        assert_eq!(yaml_scalar("yes"), "\"yes\"");
    }
}
