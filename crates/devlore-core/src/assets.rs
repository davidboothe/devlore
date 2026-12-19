//! `devlore asset put` and `asset get` (issue #15; ADR 0010, forge.md
//! "Assets"): the pure parts. Where an asset goes on the assets branch,
//! the name it gets when its name is taken, the link each forge serves it
//! at, the markdown to embed, which URLs `asset get` accepts, and which
//! branch names may never be the assets branch.
//!
//! Nothing here reads a file or the network.

use crate::build::merge::glob_match;
use crate::config::Config;
use crate::config::model::ForgeKind;

/// The assets branch when `assets.branch` is unset.
pub const DEFAULT_BRANCH: &str = "devlore-assets";

/// The largest file `asset put` writes through the contents API; larger
/// files go by `git push` (forge.md, "Large files").
pub const CONTENTS_LIMIT: u64 = 25 * 1024 * 1024;

/// How many numbered names `asset put` tries before giving up.
pub const MAX_SUFFIX: u32 = 1000;

/// `assets.branch`, or [`DEFAULT_BRANCH`].
pub fn branch(config: &Config) -> &str {
    config
        .assets
        .as_ref()
        .and_then(|a| a.branch.as_deref())
        .filter(|b| !b.is_empty())
        .unwrap_or(DEFAULT_BRANCH)
}

/// Checks `--role`: a slug of lowercase letters, digits and `-`, starting
/// with a letter or digit, at most 40 characters (`designer`, `qa`).
pub fn check_role(role: &str) -> Result<(), String> {
    let ok = !role.is_empty()
        && role.len() <= 40
        && role
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !role.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "--role `{}` must be lowercase letters, digits and `-` (e.g. designer, qa), \
             at most 40 characters, not starting with `-`",
            role.escape_debug()
        ))
    }
}

/// Checks an asset's file name: one path segment, no control characters,
/// not starting with `-` or `.`, at most 200 bytes, and not `..`.
pub fn check_name(name: &str) -> Result<(), String> {
    let why = if name.is_empty() {
        Some("is empty")
    } else if name.len() > 200 {
        Some("is longer than 200 bytes")
    } else if name.contains(['/', '\\']) {
        Some("has a `/` or `\\`")
    } else if name.contains("..") {
        Some("has `..`")
    } else if name.chars().any(char::is_control) {
        Some("has a control character")
    } else if name.starts_with(['-', '.']) {
        Some("starts with `-` or `.`")
    } else if name.trim() != name {
        Some("starts or ends with a space")
    } else {
        None
    };
    match why {
        Some(why) => Err(format!(
            "the file name `{}` {why}: rename the file first",
            name.escape_debug()
        )),
        None => Ok(()),
    }
}

/// `issues/<n>/<role>/<name>`.
pub fn path(issue: u64, role: &str, name: &str) -> String {
    format!("issues/{issue}/{role}/{name}")
}

/// `shot.png` split as (`shot`, `.png`); a name without a dot has no
/// extension.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// The `k`th name to try for `name`: `name` itself first, then
/// `shot-2.png`, `shot-3.png`, … so an upload never replaces an earlier
/// one (older spec versions keep their images).
pub fn candidate(name: &str, k: u32) -> String {
    if k <= 1 {
        return name.to_string();
    }
    let (stem, ext) = split_ext(name);
    format!("{stem}-{k}{ext}")
}

/// Percent-encodes everything but RFC 3986's unreserved characters.
pub fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A `/`-separated path with each segment percent-encoded.
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// Decodes `%XX` escapes; `None` for a bad escape or bytes that aren't
/// UTF-8.
pub fn decode_segment(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Where the forge is: what the asset links point at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub kind: ForgeKind,
    /// Gitea's web root (`http://fynix-dev:3000`); `https://github.com` on
    /// GitHub.
    pub web: String,
    pub owner: String,
    pub name: String,
}

/// The link forge.md gives for a file on the assets branch, every segment
/// percent-encoded:
///
/// - Gitea: `<url>/<o>/<r>/raw/branch/<branch>/<path>`
/// - GitHub: `https://github.com/<o>/<r>/blob/<branch>/<path>?raw=true`
pub fn link(repo: &Repo, branch: &str, path: &str) -> String {
    let web = repo.web.trim_end_matches('/');
    let (o, r) = (encode_segment(&repo.owner), encode_segment(&repo.name));
    let (b, p) = (encode_path(branch), encode_path(path));
    match repo.kind {
        ForgeKind::Gitea => format!("{web}/{o}/{r}/raw/branch/{b}/{p}"),
        ForgeKind::Github => format!("{web}/{o}/{r}/blob/{b}/{p}?raw=true"),
    }
}

/// The markdown that embeds `path`'s link: `![<stem>](<link>)`, the stem
/// with `[`, `]` and `\` left out.
pub fn markdown(path: &str, url: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let alt: String = split_ext(name)
        .0
        .chars()
        .filter(|c| !matches!(c, '[' | ']' | '\\') && !c.is_control())
        .collect();
    format!("![{alt}]({url})")
}

/// The path on the assets branch a link names, when it is one of this
/// repository's asset links (as [`link`] writes them, or with the path not
/// encoded). Anything else is refused before any token is sent: another
/// scheme, host, port, repository or branch, a query other than GitHub's
/// `raw=true`, a fragment, credentials in the URL, or a path that isn't
/// `issues/<n>/…` with plain segments.
pub fn path_from_link(repo: &Repo, branch: &str, url: &str) -> Result<String, String> {
    let refuse = |why: &str| {
        Err(format!(
            "refused `{url}`: {why}; asset get only fetches this repository's assets branch ({})",
            link(repo, branch, "issues/…")
        ))
    };
    if url.chars().any(|c| c.is_control() || c == ' ') {
        return refuse("it has spaces or control characters");
    }
    if url.contains('#') {
        return refuse("it has a fragment");
    }
    let (before_query, query) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    match (repo.kind, query) {
        (ForgeKind::Github, Some("raw=true")) | (ForgeKind::Github, None) => {}
        (ForgeKind::Gitea, None) => {}
        _ => return refuse("its query isn't one devlore writes"),
    }
    let web = repo.web.trim_end_matches('/');
    let o = encode_segment(&repo.owner);
    let r = encode_segment(&repo.name);
    let b = encode_path(branch);
    let prefix = match repo.kind {
        ForgeKind::Gitea => format!("{web}/{o}/{r}/raw/branch/{b}/"),
        ForgeKind::Github => format!("{web}/{o}/{r}/blob/{b}/"),
    };
    // The scheme and host compared case-insensitively, the rest exactly.
    let origin_len = web.len();
    if before_query.len() <= prefix.len()
        || !before_query.is_char_boundary(origin_len)
        || !before_query[..origin_len].eq_ignore_ascii_case(web)
        || before_query[origin_len..prefix.len()] != prefix[origin_len..]
    {
        return refuse("it isn't on this repository's assets branch");
    }
    let rest = &before_query[prefix.len()..];
    let mut segments = Vec::new();
    for seg in rest.split('/') {
        let Some(decoded) = decode_segment(seg) else {
            return refuse("its path has a bad escape");
        };
        if decoded.is_empty()
            || decoded == "."
            || decoded == ".."
            || decoded.contains(['/', '\\'])
            || decoded.chars().any(char::is_control)
        {
            return refuse("its path isn't a plain file path");
        }
        segments.push(decoded);
    }
    let path = segments.join("/");
    let issue_dir = segments.len() >= 3
        && segments[0] == "issues"
        && segments[1].chars().all(|c| c.is_ascii_digit());
    if !issue_dir {
        return refuse("it isn't under issues/<n>/");
    }
    Ok(path)
}

/// Branch names the assets branch may never be: `asset put` writes there
/// as the agent, so it must not be a branch work or policy lives on.
pub struct Reserved<'a> {
    /// The forge's default branch.
    pub default_branch: &'a str,
}

/// Refuses an assets branch (from `assets.branch`) that is the default
/// branch, a milestone, task or spec branch (by their prefixes), a branch a
/// merge rule protects (any rule whose pattern doesn't also match agents'
/// task branches, as `forge protect` decides), or not a plain branch name.
pub fn check_branch(config: &Config, branch: &str, reserved: &Reserved<'_>) -> Result<(), String> {
    let bad_name = branch.is_empty()
        || branch.starts_with(['-', '/', '.'])
        || branch.ends_with(['/', '.'])
        || branch.ends_with(".lock")
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch == "HEAD"
        || branch
            .chars()
            .any(|c| c.is_control() || " ~^:?*[\\".contains(c));
    if bad_name {
        return Err(format!(
            "assets.branch `{}` is not a plain branch name",
            branch.escape_debug()
        ));
    }
    let refuse = |what: &str| {
        Err(format!(
            "refused: assets.branch `{branch}` is {what}; asset put only writes to a branch of \
             its own (devlore-assets by default)"
        ))
    };
    if branch == reserved.default_branch || branch == "main" || branch == "master" {
        return refuse("a default branch");
    }
    let branches = config.branches.as_ref();
    let task = branches
        .and_then(|b| b.task_prefix.as_deref())
        .unwrap_or(crate::run::DEFAULT_TASK_PREFIX);
    let spec = branches
        .and_then(|b| b.spec_prefix.as_deref())
        .unwrap_or("spec/");
    let milestone = crate::milestone::prefix(config);
    for (prefix, what) in [
        (milestone, "a milestone branch"),
        (task, "a task branch"),
        (spec, "a spec branch"),
    ] {
        if !prefix.is_empty() && branch.starts_with(prefix) {
            return refuse(what);
        }
    }
    let sample_task = format!("{task}1-devlore");
    for rule in config
        .merge
        .as_ref()
        .and_then(|m| m.rules.as_ref())
        .into_iter()
        .flatten()
    {
        let Some(target) = rule.target.as_deref() else {
            continue;
        };
        // A catch-all (`*`) also matches agents' own branches: it protects
        // nothing in particular, as in `forge protect`.
        if glob_match(target, &sample_task) {
            continue;
        }
        if glob_match(target, branch) {
            return refuse(&format!("protected by the merge rule for `{target}`"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(kind: ForgeKind) -> Repo {
        Repo {
            kind,
            web: match kind {
                ForgeKind::Gitea => "http://fynix-dev:3000".into(),
                ForgeKind::Github => "https://github.com".into(),
            },
            owner: "acme".into(),
            name: "app".into(),
        }
    }

    #[test]
    fn candidates_number_before_the_extension() {
        assert_eq!(candidate("shot.png", 1), "shot.png");
        assert_eq!(candidate("shot.png", 2), "shot-2.png");
        assert_eq!(candidate("a.tar.gz", 3), "a.tar-3.gz");
        assert_eq!(candidate("README", 2), "README-2");
    }

    #[test]
    fn links_encode_each_segment() {
        let p = path(42, "designer", "empty state #1.png");
        assert_eq!(
            link(&repo(ForgeKind::Github), "devlore-assets", &p),
            "https://github.com/acme/app/blob/devlore-assets/issues/42/designer/empty%20state%20%231.png?raw=true"
        );
        assert_eq!(
            link(&repo(ForgeKind::Gitea), "devlore-assets", &p),
            "http://fynix-dev:3000/acme/app/raw/branch/devlore-assets/issues/42/designer/empty%20state%20%231.png"
        );
        assert_eq!(
            markdown(&p, "u"),
            "![empty state #1](u)",
            "the alt text is the stem"
        );
    }

    #[test]
    fn names_and_roles_are_checked() {
        for bad in [
            "", "a/b", "..", "a..b", "-x.png", ".hidden", "x\n.png", "a\\b", " x",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert!(check_name("shot.png").is_ok());
        for bad in ["", "Designer", "a/b", "-x", "a b", "a_b"] {
            assert!(check_role(bad).is_err(), "{bad:?}");
        }
        assert!(check_role("qa-2").is_ok());
    }

    #[test]
    fn only_this_repositorys_asset_links_are_fetched() {
        let gh = repo(ForgeKind::Github);
        let p = path(42, "designer", "a b.png");
        let url = link(&gh, "devlore-assets", &p);
        assert_eq!(path_from_link(&gh, "devlore-assets", &url).unwrap(), p);
        assert_eq!(
            path_from_link(
                &gh,
                "devlore-assets",
                "HTTPS://GitHub.com/acme/app/blob/devlore-assets/issues/1/qa/x.png"
            )
            .unwrap(),
            "issues/1/qa/x.png"
        );
        for bad in [
            "https://github.com.evil.test/acme/app/blob/devlore-assets/issues/1/qa/x.png",
            "https://evil.test/https://github.com/acme/app/blob/devlore-assets/issues/1/qa/x.png",
            "https://user:pw@github.com/acme/app/blob/devlore-assets/issues/1/qa/x.png",
            "https://github.com/acme/other/blob/devlore-assets/issues/1/qa/x.png",
            "https://github.com/acme/app/blob/main/issues/1/qa/x.png",
            "https://github.com/acme/app/blob/devlore-assets/README.md",
            "https://github.com/acme/app/blob/devlore-assets/issues/1/../../x.png",
            "https://github.com/acme/app/blob/devlore-assets/issues/1/qa/%2e%2e",
            "https://github.com/acme/app/blob/devlore-assets/issues/1/qa/x.png?raw=true&x=1",
            "https://github.com/acme/app/blob/devlore-assets/issues/1/qa/x.png#f",
            "http://github.com/acme/app/blob/devlore-assets/issues/1/qa/x.png",
            "https://github.com:444/acme/app/blob/devlore-assets/issues/1/qa/x.png",
        ] {
            assert!(path_from_link(&gh, "devlore-assets", bad).is_err(), "{bad}");
        }
        let gt = repo(ForgeKind::Gitea);
        let url = link(&gt, "devlore-assets", &p);
        assert_eq!(path_from_link(&gt, "devlore-assets", &url).unwrap(), p);
        assert!(
            path_from_link(&gt, "devlore-assets", &format!("{url}?raw=true")).is_err(),
            "Gitea links have no query"
        );
    }

    #[test]
    fn the_assets_branch_is_never_a_work_or_policy_branch() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "merge": { "rules": [
                { "target": "milestone/*", "merger": "agent" },
                { "target": "release/*", "merger": "human" },
                { "target": "*", "merger": "human" }
            ]}
        }))
        .unwrap();
        let r = Reserved {
            default_branch: "trunk",
        };
        assert!(check_branch(&config, "devlore-assets", &r).is_ok());
        for bad in [
            "trunk",
            "main",
            "milestone/v1",
            "task/1-x",
            "spec/2",
            "release/1",
            "-x",
            "a..b",
            "a b",
            "",
        ] {
            assert!(check_branch(&config, bad, &r).is_err(), "{bad}");
        }
    }
}
