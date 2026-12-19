//! `devlore asset put` and `asset get` (issue #15; ADR 0010, forge.md
//! "Assets"): screenshots and videos on the assets branch.
//!
//! - **put** writes, as the agent identity, to `issues/<n>/<role>/<name>`
//!   on the assets branch (`assets.branch`, `devlore-assets` by default)
//!   and nowhere else: the branch name is checked against the default
//!   branch, milestone, task and spec branches and protected merge-rule
//!   targets first. A taken name gets a numeric suffix (`shot-2.png`);
//!   nothing is ever replaced. Files up to 25 MB go through the contents
//!   API, create-only; larger files are pushed with git ([`git_push_large`]).
//! - **get** downloads an asset link through the forge's API, as the agent:
//!   the link must be this repository's assets branch on the configured
//!   forge, or no request is made at all, so a token never goes to another
//!   host.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use devlore_core::assets::{self, Repo};
use devlore_core::config::Config;
use devlore_forge::Forge;
use devlore_forge::connect::ForgeTarget;

use crate::spec_cmd::{fail, forge_err};
use crate::{Failure, Output};

/// How a file over the contents API's limit gets onto the assets branch:
/// `(branch, dir, name, file)`, with `dir` as `issues/<n>/<role>`; returns
/// the path it was written at (a free name, maybe suffixed).
pub type PushFn<'a> = &'a dyn Fn(&str, &str, &str, &Path) -> Result<String, String>;

/// Where the links point.
fn repo(config: &Config) -> Result<Repo, Failure> {
    let t = ForgeTarget::from_config(config).map_err(|e| fail(e.to_string()))?;
    Ok(Repo {
        kind: t.kind,
        // Links are printed and pasted into issues: no credentials.
        web: crate::build_cmd::without_userinfo(&t.url),
        owner: t.owner,
        name: t.repo,
    })
}

/// The assets branch, checked: never a branch work or policy lives on,
/// and it must exist (`devlore forge setup` makes it).
fn checked_branch(forge: &dyn Forge, config: &Config) -> Result<String, Failure> {
    let branch = assets::branch(config).to_string();
    let info = forge.repo_info().map_err(forge_err)?;
    assets::check_branch(
        config,
        &branch,
        &assets::Reserved {
            default_branch: &info.default_branch,
        },
    )
    .map_err(fail)?;
    if forge.branch_get(&branch).map_err(forge_err)?.is_none() {
        return Err(fail(format!(
            "the assets branch {branch} is not on the forge: run `devlore forge setup`"
        )));
    }
    Ok(branch)
}

/// `devlore asset put <n> <file> --role <role>`: `limit` is the largest
/// file sent through the contents API ([`assets::CONTENTS_LIMIT`]), `push`
/// what sends a larger one.
pub fn put(
    forge: &dyn Forge,
    config: &Config,
    issue: u64,
    file: &Path,
    role: &str,
    limit: u64,
    push: PushFn<'_>,
) -> Result<Output, Failure> {
    assets::check_role(role).map_err(fail)?;
    let name = file.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        fail(format!(
            "{} has no file name devlore can use",
            file.display()
        ))
    })?;
    assets::check_name(name).map_err(fail)?;
    // The file itself, never what a link points at, and only a regular
    // file (not a device, a FIFO or a directory).
    let meta = fs::symlink_metadata(file).map_err(|e| fail(format!("{}: {e}", file.display())))?;
    if meta.file_type().is_symlink() {
        return Err(fail(format!(
            "{} is a symbolic link: give the file itself",
            file.display()
        )));
    }
    if !meta.is_file() {
        return Err(fail(format!("{} is not a regular file", file.display())));
    }
    let repo = repo(config)?;
    let branch = checked_branch(forge, config)?;
    let dir = format!("issues/{issue}/{role}");
    let (path, how) = if meta.len() > limit {
        let path = push(&branch, &dir, name, file)
            .map_err(|e| fail(format!("could not push {name} to {branch}: {e}")))?;
        (path, " (git push)")
    } else {
        let bytes = fs::read(file).map_err(|e| fail(format!("{}: {e}", file.display())))?;
        let mut written = None;
        for k in 1..=assets::MAX_SUFFIX {
            let path = assets::path(issue, role, &assets::candidate(name, k));
            let message = format!("Add {path} (devlore asset put)");
            if forge
                .file_create(&branch, &path, &bytes, &message)
                .map_err(forge_err)?
                .is_some()
            {
                written = Some(path);
                break;
            }
        }
        let path = written.ok_or_else(|| {
            fail(format!(
                "{dir}/ already has {} files named like {name}: rename the file",
                assets::MAX_SUFFIX
            ))
        })?;
        (path, "")
    };
    let link = assets::link(&repo, &branch, &path);
    Ok(Output::ok(format!(
        "Uploaded {path} to {branch}{how}\n{}\n",
        assets::markdown(&path, &link)
    )))
}

/// `devlore asset get <url> [--out <file>]`: refuses any link that isn't
/// this repository's assets branch before a request is made; writes the
/// file at `out` (default: its name in `cwd`), never over an existing one.
pub fn get(
    forge: &dyn Forge,
    config: &Config,
    url: &str,
    out: Option<&Path>,
    cwd: &Path,
) -> Result<Output, Failure> {
    let repo = repo(config)?;
    let branch = assets::branch(config).to_string();
    let path = assets::path_from_link(&repo, &branch, url).map_err(fail)?;
    let target = match out {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => cwd.join(p),
        None => cwd.join(path.rsplit('/').next().unwrap_or("asset")),
    };
    let bytes = forge
        .file_bytes(&branch, &path)
        .map_err(forge_err)?
        .ok_or_else(|| fail(format!("{path} is not on {branch}")))?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| fail(format!("could not write {}: {e}", target.display())))?;
    f.write_all(&bytes)
        .map_err(|e| fail(format!("could not write {}: {e}", target.display())))?;
    Ok(Output::ok(format!(
        "Downloaded {path} from {branch} to {} ({} bytes)\n",
        target.display(),
        bytes.len()
    )))
}

// ---------------------------------------------------------------------------
// Large files: git push to the assets branch

/// Where a large asset is pushed, and how to authenticate.
#[derive(Clone)]
pub struct PushTarget {
    /// The repository's git URL (`https://github.com/acme/app.git`), with
    /// no credentials in it.
    pub url: String,
    /// The `Authorization` header git sends to `url` only, through
    /// `http.<url>.extraHeader` set in its environment (never on its
    /// command line). `None` for a local repository (tests).
    pub auth: Option<String>,
}

impl std::fmt::Debug for PushTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PushTarget")
            .field("url", &self.url)
            .field("auth", &self.auth.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// The configured repository's HTTPS git URL, checked with the same rule
/// `forge setup` uses for `origin` (ADR 0029): host, port and sub-path of
/// `forge.url`, and `forge.repo`.
pub fn push_target(config: &Config, user: &str, token: &str) -> Result<PushTarget, Failure> {
    use base64::Engine;
    let t = ForgeTarget::from_config(config).map_err(|e| fail(e.to_string()))?;
    let url = format!("{}/{}/{}.git", t.url.trim_end_matches('/'), t.owner, t.repo);
    let repo = format!("{}/{}", t.owner, t.repo);
    if !crate::forge_cmd::remote_is_forge_repo(&url, &t.url, &repo) {
        return Err(fail(format!(
            "refused: {url} is not {repo} on {}; nothing was pushed",
            t.url
        )));
    }
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(fail(format!(
            "refused: forge.url {} isn't HTTP(S); nothing was pushed",
            t.url
        )));
    }
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{token}"));
    Ok(PushTarget {
        url,
        auth: Some(format!("Authorization: Basic {basic}")),
    })
}

/// A scratch directory, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs git in the scratch repository with a clean environment: no
/// `GIT_*` from the caller, no system or global config (so no credential
/// helper, URL rewrite or hook of the user's applies), no prompt, and the
/// auth header (if any) only for `target.url`.
fn scratch_git(
    dir: &Path,
    target: &PushTarget,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(&k);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "");
    let mut config: Vec<(String, String)> = vec![
        ("credential.helper".into(), String::new()),
        ("commit.gpgsign".into(), "false".into()),
        ("core.hooksPath".into(), "/dev/null".into()),
        ("protocol.file.allow".into(), "always".into()),
        // The auth header goes to the configured URL only: never follow a
        // redirect elsewhere.
        ("http.followRedirects".into(), "false".into()),
    ];
    if let Some(auth) = &target.auth {
        config.push((format!("http.{}.extraHeader", target.url), auth.clone()));
    }
    cmd.env("GIT_CONFIG_COUNT", config.len().to_string());
    for (i, (k, v)) in config.iter().enumerate() {
        cmd.env(format!("GIT_CONFIG_KEY_{i}"), k);
        cmd.env(format!("GIT_CONFIG_VALUE_{i}"), v);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let mut why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if let Some(auth) = &target.auth {
            why = why.replace(auth.as_str(), "<redacted>");
        }
        Err(format!("git {} failed: {why}", args.first().unwrap_or(&"")))
    }
}

/// Pushes `file` to `branch` of `target` as `<dir>/<name>` (or the first
/// free suffixed name), in a scratch bare repository: the user's checkout
/// is never touched. The new commit's parent is the branch's current tip
/// (fetched first), it only adds that one file, and it is pushed as
/// `<commit>:refs/heads/<branch>`, never forced: a branch that moved meanwhile
/// rejects it, and devlore tries once more from the new tip. Returns the
/// path written.
pub fn git_push_large(
    target: &PushTarget,
    branch: &str,
    dir: &str,
    name: &str,
    file: &Path,
) -> Result<String, String> {
    assets::check_name(name)?;
    if branch.is_empty() || branch.starts_with('-') || branch.contains("..") {
        return Err(format!("`{branch}` is not a branch devlore pushes to"));
    }
    let scratch = Scratch(std::env::temp_dir().join(format!(
            "devlore-asset-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )));
    fs::create_dir(&scratch.0)
        .map_err(|e| format!("could not create a scratch repository: {e}"))?;
    let repo = scratch.0.join("repo.git");
    let repo_s = repo.to_string_lossy().into_owned();
    scratch_git(
        &scratch.0,
        target,
        &["init", "--quiet", "--bare", &repo_s],
        &[],
    )?;
    let index = scratch.0.join("index");
    let index_s = index.to_string_lossy().into_owned();
    // git runs in the scratch repository: a relative path must be made
    // absolute against devlore's own working directory first.
    let file =
        std::path::absolute(file).map_err(|e| format!("can't resolve {}: {e}", file.display()))?;
    let file_s = file.to_string_lossy().into_owned();
    let blob = scratch_git(
        &repo,
        target,
        &["hash-object", "-w", "--no-filters", "--", &file_s],
        &[],
    )?;
    let full_ref = format!("refs/heads/{branch}");
    let mut last_err = String::new();
    for _attempt in 0..2 {
        let _ = fs::remove_file(&index);
        scratch_git(
            &repo,
            target,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--depth=1",
                &target.url,
                &full_ref,
            ],
            &[],
        )?;
        let tip = scratch_git(
            &repo,
            target,
            &["rev-parse", "--verify", "FETCH_HEAD^{commit}"],
            &[],
        )?;
        let mut path = None;
        for k in 1..=assets::MAX_SUFFIX {
            let p = format!("{dir}/{}", assets::candidate(name, k));
            let spec = format!("{tip}:{p}");
            if scratch_git(&repo, target, &["cat-file", "-e", &spec], &[]).is_err() {
                path = Some(p);
                break;
            }
        }
        let path = path.ok_or_else(|| format!("{dir}/ has no free name like {name}"))?;
        let env = [("GIT_INDEX_FILE", index_s.as_str())];
        scratch_git(&repo, target, &["read-tree", &tip], &env)?;
        let cacheinfo = format!("100644,{blob},{path}");
        scratch_git(
            &repo,
            target,
            &["update-index", "--add", "--cacheinfo", &cacheinfo],
            &env,
        )?;
        let tree = scratch_git(&repo, target, &["write-tree"], &env)?;
        let message = format!("Add {path} (devlore asset put)");
        let ident = [
            ("GIT_AUTHOR_NAME", "devlore"),
            ("GIT_AUTHOR_EMAIL", "devlore@localhost"),
            ("GIT_COMMITTER_NAME", "devlore"),
            ("GIT_COMMITTER_EMAIL", "devlore@localhost"),
        ];
        let commit = scratch_git(
            &repo,
            target,
            &["commit-tree", &tree, "-p", &tip, "-m", &message],
            &ident,
        )?;
        // Exactly one ref, never forced: no `+`, no `--force`.
        let refspec = format!("{commit}:{full_ref}");
        match scratch_git(
            &repo,
            target,
            &["push", "--quiet", "--no-verify", &target.url, &refspec],
            &[],
        ) {
            Ok(_) => return Ok(path),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}
