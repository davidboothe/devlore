//! Finding an identity's token (forge.md, "Backends and auth"; issue #9
//! AC12).
//!
//! The first source that has a token wins:
//!
//! 1. the environment: `DEVLORE_TOKEN_<IDENTITY>`, then the variable named
//!    by `auth.<id>.env` if set;
//! 2. the OS keychain: the entry named by `auth.<id>.keychain`, or by
//!    default `devlore-<owner>-<identity>` (the repo owner lowercased, so
//!    `Fynix/content-planner`'s reviewer is `devlore-fynix-reviewer`);
//! 3. the token file named by `auth.<id>.file`; a file that can't be read
//!    doesn't stop the lookup, it is noted and the next source is tried;
//! 4. on GitHub, for the human identity only: `gh auth token`.
//!
//! `<id>` is looked up in `auth` as `<forge kind>/<identity>` first
//! (`gitea/reviewer`, as in config.md's example), then as `<identity>`.
//!
//! [`lookup`] is pure: every source is read through [`TokenSources`], which
//! tests fake and [`SystemTokenSources`] implements for real.

use std::fmt;

use devlore_core::config::Config;
use devlore_core::config::model::{AuthSource, ForgeKind};

use crate::http::Token;

/// The identity `gh auth token` may stand in for on GitHub. Agents never
/// use the human's token (ADR 0006).
pub const HUMAN_IDENTITY: &str = "human";

/// Where a token was found: the `SOURCE` column of `devlore auth check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// An environment variable.
    Env { var: String },
    /// The OS keychain.
    Keychain { entry: String },
    /// A token file.
    File { path: String },
    /// `gh auth token`.
    GhCli,
}

impl fmt::Display for TokenSource {
    /// `env DEVLORE_TOKEN_REVIEWER`, `keychain`, `token file <path>`,
    /// `gh auth token`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenSource::Env { var } => write!(f, "env {var}"),
            TokenSource::Keychain { .. } => f.write_str("keychain"),
            TokenSource::File { path } => write!(f, "token file {path}"),
            TokenSource::GhCli => f.write_str("gh auth token"),
        }
    }
}

/// A token and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundToken {
    pub token: Token,
    pub source: TokenSource,
}

/// Why no token was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    /// No source had a token.
    NotFound {
        identity: String,
        /// The sources looked at, as `auth check` would name them; a token
        /// file that couldn't be read carries the reason
        /// (`token file <path> (unreadable: <why>)`).
        tried: Vec<String>,
    },
}

impl TokenError {
    /// The command that fixes it: `devlore auth set <identity>`.
    pub fn hint(identity: &str) -> String {
        format!("devlore auth set {identity}")
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenError::NotFound { identity, tried } => write!(
                f,
                "no token for identity `{identity}` (looked in {}); run `{}`",
                tried.join(", "),
                TokenError::hint(identity)
            ),
        }
    }
}

impl std::error::Error for TokenError {}

/// What to look up: an identity on a forge, with its `auth` config.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenRequest {
    pub identity: String,
    pub forge: ForgeKind,
    /// `owner/name`, for the default keychain entry.
    pub repo: String,
    /// `auth.<forge kind>/<identity>` or `auth.<identity>`, or empty.
    pub auth: AuthSource,
}

impl TokenRequest {
    /// The request for `identity` under `config`'s forge and `auth` keys.
    /// Fails when `forge.kind` is not set.
    pub fn from_config(config: &Config, identity: &str) -> Result<Self, String> {
        let forge = config.forge.as_ref();
        let kind = forge
            .and_then(|f| f.kind)
            .ok_or_else(|| "forge.kind is not set".to_string())?;
        let repo = forge.and_then(|f| f.repo.clone()).unwrap_or_default();
        let auth = config
            .auth
            .as_ref()
            .and_then(|a| {
                a.get(&format!("{}/{identity}", kind.as_str()))
                    .or_else(|| a.get(identity))
            })
            .cloned()
            .unwrap_or_default();
        Ok(TokenRequest {
            identity: identity.to_string(),
            forge: kind,
            repo,
            auth,
        })
    }

    /// `DEVLORE_TOKEN_<IDENTITY>`: uppercased, anything but letters and
    /// digits as `_` (`spec-reviewer` → `DEVLORE_TOKEN_SPEC_REVIEWER`).
    pub fn env_var(&self) -> String {
        env_var(&self.identity)
    }

    /// The keychain entry: `auth.<id>.keychain`, or
    /// `devlore-<owner>-<identity>`.
    pub fn keychain_entry(&self) -> String {
        if let Some(entry) = self.auth.keychain.as_ref().filter(|e| !e.is_empty()) {
            return entry.clone();
        }
        let owner = self.repo.split('/').next().unwrap_or_default();
        if owner.is_empty() {
            format!("devlore-{}", self.identity)
        } else {
            format!("devlore-{}-{}", owner.to_lowercase(), self.identity)
        }
    }

    /// Whether `gh auth token` is a source: GitHub and the human identity.
    pub fn may_use_gh(&self) -> bool {
        self.forge == ForgeKind::Github && self.identity == HUMAN_IDENTITY
    }
}

/// `DEVLORE_TOKEN_<IDENTITY>` for `identity`.
pub fn env_var(identity: &str) -> String {
    let name: String = identity
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("DEVLORE_TOKEN_{name}")
}

/// Reads token sources. Each returns `None` (or `Ok(None)`) when the source
/// has nothing; an empty or all-whitespace value counts as nothing.
pub trait TokenSources {
    fn env(&self, var: &str) -> Option<String>;
    /// The keychain entry's secret, or `None` when there is no entry or no
    /// usable keychain.
    fn keychain(&self, entry: &str, identity: &str) -> Option<String>;
    /// The file's contents. An error means the file can't be read.
    fn read_file(&self, path: &str) -> Result<String, String>;
    /// `gh auth token`'s output, or `None` when it fails or `gh` is missing.
    fn gh_auth_token(&self) -> Option<String>;
}

/// Finds `request`'s token. See the module docs for the order.
pub fn lookup(
    request: &TokenRequest,
    sources: &dyn TokenSources,
) -> Result<FoundToken, TokenError> {
    let mut tried = Vec::new();
    let found = |value: String, source: TokenSource| {
        let token = Token::new(value);
        (!token.is_empty()).then_some(FoundToken { token, source })
    };

    let mut vars = vec![request.env_var()];
    if let Some(var) = request.auth.env.as_ref().filter(|v| !v.is_empty())
        && !vars.contains(var)
    {
        vars.push(var.clone());
    }
    for var in vars {
        if let Some(hit) = sources.env(&var).and_then(|v| {
            found(
                v,
                TokenSource::Env {
                    var: var.to_string(),
                },
            )
        }) {
            return Ok(hit);
        }
        tried.push(format!("env {var}"));
    }

    let entry = request.keychain_entry();
    if let Some(hit) = sources.keychain(&entry, &request.identity).and_then(|v| {
        found(
            v,
            TokenSource::Keychain {
                entry: entry.clone(),
            },
        )
    }) {
        return Ok(hit);
    }
    tried.push(format!("keychain {entry}"));

    if let Some(path) = request.auth.file.as_ref().filter(|p| !p.is_empty()) {
        match sources.read_file(path) {
            Ok(text) => {
                if let Some(hit) = found(text, TokenSource::File { path: path.clone() }) {
                    return Ok(hit);
                }
                tried.push(format!("token file {path}"));
            }
            // An unreadable file is noted, not fatal: the next source may
            // still have a token (forge.md's lookup order).
            Err(message) => tried.push(format!("token file {path} (unreadable: {message})")),
        }
    }

    if request.may_use_gh() {
        if let Some(hit) = sources
            .gh_auth_token()
            .and_then(|v| found(v, TokenSource::GhCli))
        {
            return Ok(hit);
        }
        tried.push("gh auth token".to_string());
    }

    Err(TokenError::NotFound {
        identity: request.identity.clone(),
        tried,
    })
}

/// The real sources: the process environment, the OS keychain (macOS
/// Keychain, Secret Service on Linux), the filesystem and `gh`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemTokenSources;

impl TokenSources for SystemTokenSources {
    fn env(&self, var: &str) -> Option<String> {
        std::env::var(var).ok()
    }

    fn keychain(&self, entry: &str, identity: &str) -> Option<String> {
        OsKeychain.get(entry, identity).ok().flatten()
    }

    fn read_file(&self, path: &str) -> Result<String, String> {
        std::fs::read_to_string(expand_home(path)).map_err(|e| e.to_string())
    }

    fn gh_auth_token(&self) -> Option<String> {
        let output = std::process::Command::new("gh")
            .args(["auth", "token"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout).ok()
    }
}

/// `~/x` → `$HOME/x`; anything else unchanged.
pub fn expand_home(path: &str) -> std::path::PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => std::path::PathBuf::from(home).join(rest),
        _ => std::path::PathBuf::from(path),
    }
}

/// The OS keychain. An entry is the service name (`devlore-fynix-reviewer`)
/// with the identity as the account.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsKeychain;

impl OsKeychain {
    /// The secret stored under `entry` for `identity`; `Ok(None)` when there
    /// is none. Errors are the keychain's own messages and never hold the
    /// secret.
    pub fn get(&self, entry: &str, identity: &str) -> Result<Option<String>, String> {
        let item = keyring::Entry::new(entry, identity).map_err(|e| e.to_string())?;
        match item.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Stores `token` under `entry` for `identity` (`devlore auth set`).
    pub fn set(&self, entry: &str, identity: &str, token: &Token) -> Result<(), String> {
        let item = keyring::Entry::new(entry, identity).map_err(|e| e.to_string())?;
        item.set_password(token.expose()).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[derive(Default)]
    struct Fake {
        env: BTreeMap<String, String>,
        keychain: BTreeMap<String, String>,
        files: BTreeMap<String, Result<String, String>>,
        gh: Option<String>,
    }

    impl TokenSources for Fake {
        fn env(&self, var: &str) -> Option<String> {
            self.env.get(var).cloned()
        }
        fn keychain(&self, entry: &str, identity: &str) -> Option<String> {
            self.keychain.get(&format!("{entry}/{identity}")).cloned()
        }
        fn read_file(&self, path: &str) -> Result<String, String> {
            self.files
                .get(path)
                .cloned()
                .unwrap_or_else(|| Err("No such file or directory".into()))
        }
        fn gh_auth_token(&self) -> Option<String> {
            self.gh.clone()
        }
    }

    fn request(identity: &str, forge: ForgeKind, file: bool) -> TokenRequest {
        TokenRequest {
            identity: identity.into(),
            forge,
            repo: "Fynix/content-planner".into(),
            auth: AuthSource {
                env: None,
                keychain: None,
                file: file.then(|| "/home/u/.devlore/token".to_string()),
            },
        }
    }

    // [#9-AC12]
    #[test]
    fn every_combination_of_sources_picks_the_first_in_order() {
        for forge in [ForgeKind::Gitea, ForgeKind::Github] {
            for identity in ["agent", "human"] {
                for mask in 0u8..16 {
                    let (env, key, file, gh) =
                        (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
                    let mut fake = Fake::default();
                    let var = env_var(identity);
                    if env {
                        fake.env.insert(var.clone(), "t-env".into());
                    }
                    if key {
                        fake.keychain.insert(
                            format!("devlore-fynix-{identity}/{identity}"),
                            "t-key".into(),
                        );
                    }
                    if file {
                        fake.files
                            .insert("/home/u/.devlore/token".into(), Ok("t-file\n".into()));
                    }
                    if gh {
                        fake.gh = Some("t-gh\n".into());
                    }
                    let req = request(identity, forge, file);
                    let gh_allowed = forge == ForgeKind::Github && identity == "human";
                    let expected = if env {
                        Some(("t-env", format!("env {var}")))
                    } else if key {
                        Some(("t-key", "keychain".to_string()))
                    } else if file {
                        Some(("t-file", "token file /home/u/.devlore/token".to_string()))
                    } else if gh && gh_allowed {
                        Some(("t-gh", "gh auth token".to_string()))
                    } else {
                        None
                    };
                    let what = format!("{forge:?} {identity} mask {mask:04b}");
                    let got = lookup(&req, &fake);
                    match (expected, got) {
                        (Some((token, source)), Ok(found)) => {
                            assert_eq!(found.token.expose(), token, "{what}");
                            assert_eq!(found.source.to_string(), source, "{what}");
                        }
                        (
                            None,
                            Err(TokenError::NotFound {
                                identity: id,
                                tried,
                            }),
                        ) => {
                            assert_eq!(id, identity, "{what}");
                            assert_eq!(tried.contains(&"gh auth token".to_string()), gh_allowed);
                        }
                        (expected, got) => panic!("{what}: expected {expected:?}, got {got:?}"),
                    }
                }
            }
        }
    }

    // [#9-AC12]
    #[test]
    fn no_source_fails_with_the_auth_set_hint() {
        let err = lookup(
            &request("reviewer", ForgeKind::Gitea, false),
            &Fake::default(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no token for identity `reviewer` (looked in env DEVLORE_TOKEN_REVIEWER, \
             keychain devlore-fynix-reviewer); run `devlore auth set reviewer`"
        );
    }

    // [#9-AC12]
    #[test]
    fn gh_is_only_for_the_human_on_github() {
        let fake = Fake {
            gh: Some("t-gh".into()),
            ..Fake::default()
        };
        assert!(lookup(&request("agent", ForgeKind::Github, false), &fake).is_err());
        assert!(lookup(&request("human", ForgeKind::Gitea, false), &fake).is_err());
        let found = lookup(&request("human", ForgeKind::Github, false), &fake).unwrap();
        assert_eq!(found.source, TokenSource::GhCli);
    }

    // [#9-AC12]
    #[test]
    fn configured_names_override_the_defaults() {
        let mut fake = Fake::default();
        fake.env
            .insert("MY_REVIEWER_TOKEN".into(), "t-custom".into());
        fake.keychain
            .insert("custom-entry/reviewer".into(), "t-key".into());
        let mut req = request("reviewer", ForgeKind::Gitea, false);
        req.auth.env = Some("MY_REVIEWER_TOKEN".into());
        req.auth.keychain = Some("custom-entry".into());
        let found = lookup(&req, &fake).unwrap();
        assert_eq!(found.source.to_string(), "env MY_REVIEWER_TOKEN");
        // The standard variable still wins over the configured one.
        fake.env
            .insert("DEVLORE_TOKEN_REVIEWER".into(), "t-std".into());
        assert_eq!(lookup(&req, &fake).unwrap().token.expose(), "t-std");
        fake.env.clear();
        let found = lookup(&req, &fake).unwrap();
        assert_eq!(
            found.source,
            TokenSource::Keychain {
                entry: "custom-entry".into()
            }
        );
    }

    // [#9-AC12]
    #[test]
    fn empty_values_count_as_missing() {
        let mut fake = Fake::default();
        fake.env.insert("DEVLORE_TOKEN_AGENT".into(), "  \n".into());
        fake.keychain
            .insert("devlore-fynix-agent/agent".into(), "t-key".into());
        let found = lookup(&request("agent", ForgeKind::Gitea, false), &fake).unwrap();
        assert_eq!(found.token.expose(), "t-key");
    }

    // [#9-AC12]
    #[test]
    fn an_unreadable_configured_file_is_noted_and_the_lookup_goes_on() {
        // Nothing after the file: not found, naming the file and why.
        let err = lookup(&request("agent", ForgeKind::Gitea, true), &Fake::default()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "no token for identity `agent` (looked in env DEVLORE_TOKEN_AGENT, \
             keychain devlore-fynix-agent, token file /home/u/.devlore/token \
             (unreadable: No such file or directory)); run `devlore auth set agent`"
        );

        // The human on GitHub: `gh auth token` is still tried after it.
        let mut fake = Fake {
            gh: Some("t-gh".into()),
            ..Fake::default()
        };
        fake.files.insert(
            "/home/u/.devlore/token".into(),
            Err("Permission denied (os error 13)".into()),
        );
        let found = lookup(&request("human", ForgeKind::Github, true), &fake).unwrap();
        assert_eq!(found.source, TokenSource::GhCli);
        assert_eq!(found.token.expose(), "t-gh");
    }

    // [#9-AC12]
    #[test]
    fn found_tokens_never_print() {
        let mut fake = Fake::default();
        fake.env
            .insert("DEVLORE_TOKEN_AGENT".into(), "s3cr3t-value".into());
        let found = lookup(&request("agent", ForgeKind::Gitea, false), &fake).unwrap();
        assert!(!format!("{found:?}").contains("s3cr3t"));
    }

    #[test]
    fn request_from_config_reads_forge_and_auth() {
        let mut config = Config::default();
        config.forge = Some(devlore_core::config::model::Forge {
            kind: Some(ForgeKind::Gitea),
            url: Some("http://fynix-dev:3000".into()),
            repo: Some("Fynix/content-planner".into()),
            default_branch: None,
        });
        let mut auth = BTreeMap::new();
        auth.insert(
            "gitea/reviewer".to_string(),
            AuthSource {
                keychain: Some("devlore-fynix-reviewer".into()),
                ..AuthSource::default()
            },
        );
        auth.insert(
            "agent".to_string(),
            AuthSource {
                file: Some("~/agent.token".into()),
                ..AuthSource::default()
            },
        );
        config.auth = Some(auth);
        let reviewer = TokenRequest::from_config(&config, "reviewer").unwrap();
        assert_eq!(reviewer.keychain_entry(), "devlore-fynix-reviewer");
        let agent = TokenRequest::from_config(&config, "agent").unwrap();
        assert_eq!(agent.auth.file.as_deref(), Some("~/agent.token"));
        assert_eq!(agent.keychain_entry(), "devlore-fynix-agent");
        assert!(TokenRequest::from_config(&Config::default(), "agent").is_err());
    }

    #[test]
    fn env_var_names() {
        assert_eq!(env_var("reviewer"), "DEVLORE_TOKEN_REVIEWER");
        assert_eq!(env_var("spec-reviewer"), "DEVLORE_TOKEN_SPEC_REVIEWER");
    }
}
