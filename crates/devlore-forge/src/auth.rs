//! Finding a token (forge.md, "Backends and auth"; issue #9 AC12).
//!
//! Tokens belong either to an **identity** (an agent handle under
//! `identities.*`) or to **the human** (the personal `human` key, which is
//! not an identity: ADR 0006, and #10's "human account, not an identity").
//!
//! The first source that has a token wins:
//!
//! 1. the environment: `DEVLORE_TOKEN_<IDENTITY>` (`DEVLORE_TOKEN_HUMAN` for
//!    the human), then the variable named by `auth.<id>.env` (`human.env`)
//!    if set;
//! 2. the OS keychain: the entry named by `auth.<id>.keychain`
//!    (`human.keychain`), or by default `devlore-<owner>-<identity>` (the
//!    repo owner lowercased, so `Fynix/content-planner`'s reviewer is
//!    `devlore-fynix-reviewer`, and the human is `devlore-fynix-human`);
//! 3. the token file named by `auth.<id>.file` (`human.file`); a file that
//!    can't be read doesn't stop the lookup, it is noted and the next
//!    source is tried;
//! 4. on GitHub, for the human only: `gh auth token --hostname github.com`.
//!    Identities never get it, whatever they are called: agents never use
//!    the human's token (ADR 0006).
//!
//! For an identity, `<id>` is looked up in `auth` as
//! `<forge kind>/<identity>` first (`gitea/reviewer`, as in config.md's
//! example), then as `<identity>`.
//!
//! [`lookup`] is pure: every source is read through [`TokenSources`], which
//! tests fake and [`SystemTokenSources`] implements for real.

use std::fmt;

use devlore_core::config::Config;
use devlore_core::config::model::{AuthSource, ForgeKind};

use crate::http::Token;

/// The name the human goes by in `DEVLORE_TOKEN_HUMAN`, the default
/// keychain entry, `devlore auth set human` and `auth check`'s IDENTITY
/// column. No identity may use it, or any name with the same token variable
/// (`Human`, `HUMAN`), so an agent handle can never share the human's token
/// sources.
pub const HUMAN: &str = "human";

/// Whose token is looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// An identity under `identities.*`: an agent handle.
    Identity(String),
    /// The human, configured under the personal `human` key.
    Human,
}

impl Principal {
    /// The identity's name, or `human`.
    pub fn name(&self) -> &str {
        match self {
            Principal::Identity(name) => name,
            Principal::Human => HUMAN,
        }
    }

    pub fn is_human(&self) -> bool {
        matches!(self, Principal::Human)
    }
}

impl fmt::Display for Principal {
    /// `identity `reviewer`` or `the human`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Identity(name) => write!(f, "identity `{name}`"),
            Principal::Human => f.write_str("the human"),
        }
    }
}

/// Where a token was found: the `SOURCE` column of `devlore auth check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenSource {
    /// An environment variable.
    Env { var: String },
    /// The OS keychain.
    Keychain { entry: String },
    /// A token file.
    File { path: String },
    /// `gh auth token --hostname github.com`.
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
        who: Principal,
        /// The sources looked at, as `auth check` would name them; a token
        /// file that couldn't be read carries the reason
        /// (`token file <path> (unreadable: <why>)`).
        tried: Vec<String>,
    },
}

impl TokenError {
    /// The command that fixes it: `devlore auth set <identity>`, or
    /// `devlore auth set human`.
    pub fn hint(name: &str) -> String {
        format!("devlore auth set {name}")
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenError::NotFound { who, tried } => write!(
                f,
                "no token for {who} (looked in {}); run `{}`",
                tried.join(", "),
                TokenError::hint(who.name())
            ),
        }
    }
}

impl std::error::Error for TokenError {}

/// What to look up: an identity's or the human's token on a forge, with
/// its token-source config.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenRequest {
    pub who: Principal,
    pub forge: ForgeKind,
    /// `owner/name`, for the default keychain entry.
    pub repo: String,
    /// For an identity, `auth.<forge kind>/<identity>` or `auth.<identity>`;
    /// for the human, `human.env`, `human.keychain` and `human.file`. Empty
    /// when not configured.
    pub auth: AuthSource,
}

impl TokenRequest {
    /// The request for identity `identity` under `config`'s forge and
    /// `auth` keys. Fails when `forge.kind` is not set, or when the identity
    /// would share any of the human's token sources (ADR 0006: agents never
    /// use the human's token): a name whose token variable is
    /// `DEVLORE_TOKEN_HUMAN` (`human`, `Human`, `HUMAN`), or a configured
    /// variable, keychain entry or token file that is the human's.
    pub fn from_config(config: &Config, identity: &str) -> Result<Self, String> {
        if env_var(identity) == env_var(HUMAN) {
            return Err(format!(
                "`identities.{identity}`: the name is reserved for the human \
                 (the personal `{HUMAN}` key): its token variable would be {}; \
                 rename the identity",
                env_var(HUMAN)
            ));
        }
        let (forge, repo) = forge_of(config)?;
        let auth = config
            .auth
            .as_ref()
            .and_then(|a| {
                a.get(&format!("{}/{identity}", forge.as_str()))
                    .or_else(|| a.get(identity))
            })
            .cloned()
            .unwrap_or_default();
        let request = TokenRequest {
            who: Principal::Identity(identity.to_string()),
            forge,
            repo: repo.clone(),
            auth,
        };
        // The human's sources, configured or not: an unconfigured human
        // still has DEVLORE_TOKEN_HUMAN and the default keychain entry.
        let human = TokenRequest::human_from_config(config)?.unwrap_or(TokenRequest {
            who: Principal::Human,
            forge,
            repo,
            auth: AuthSource::default(),
        });
        if let Some(shared) = request.shared_source_with(&human) {
            return Err(format!(
                "{} would read the human's token from {shared}; agents never use \
                 the human's token (ADR 0006): give the identity its own source",
                request.who
            ));
        }
        Ok(request)
    }

    /// The environment variables looked at, in order.
    fn env_vars(&self) -> Vec<String> {
        let mut vars = vec![self.env_var()];
        if let Some(var) = self.auth.env.as_ref().filter(|v| !v.is_empty())
            && !vars.contains(var)
        {
            vars.push(var.clone());
        }
        vars
    }

    /// A token source this request and `other` would both read, named as
    /// `auth check` names it; `None` when they share none. Keychain entries
    /// are compared ignoring ASCII case, and token files as [`same_file`]
    /// compares them.
    fn shared_source_with(&self, other: &TokenRequest) -> Option<String> {
        let theirs = other.env_vars();
        if let Some(var) = self.env_vars().into_iter().find(|v| theirs.contains(v)) {
            return Some(format!("env {var}"));
        }
        let entry = self.keychain_entry();
        if entry.eq_ignore_ascii_case(&other.keychain_entry()) {
            return Some(format!("keychain {entry}"));
        }
        let file = |r: &TokenRequest| r.auth.file.clone().filter(|p| !p.is_empty());
        if let (Some(mine), Some(theirs)) = (file(self), file(other))
            && same_file(&mine, &theirs)
        {
            return Some(format!("token file {mine}"));
        }
        None
    }

    /// The request for the human, from the personal `human` key. `Ok(None)`
    /// when `human` is not configured; fails when `forge.kind` is not set.
    pub fn human_from_config(config: &Config) -> Result<Option<Self>, String> {
        let Some(human) = config.human.as_ref() else {
            return Ok(None);
        };
        let (forge, repo) = forge_of(config)?;
        Ok(Some(TokenRequest {
            who: Principal::Human,
            forge,
            repo,
            auth: AuthSource {
                env: human.env.clone(),
                keychain: human.keychain.clone(),
                file: human.file.clone(),
            },
        }))
    }

    /// `DEVLORE_TOKEN_<IDENTITY>`: uppercased, anything but letters and
    /// digits as `_` (`spec-reviewer` → `DEVLORE_TOKEN_SPEC_REVIEWER`);
    /// `DEVLORE_TOKEN_HUMAN` for the human.
    pub fn env_var(&self) -> String {
        env_var(self.who.name())
    }

    /// The keychain account: the identity's name, or `human`.
    pub fn keychain_account(&self) -> &str {
        self.who.name()
    }

    /// The keychain entry: the configured one, or
    /// `devlore-<owner>-<identity>` (`devlore-<owner>-human`).
    pub fn keychain_entry(&self) -> String {
        if let Some(entry) = self.auth.keychain.as_ref().filter(|e| !e.is_empty()) {
            return entry.clone();
        }
        let name = self.who.name();
        let owner = self.repo.split('/').next().unwrap_or_default();
        if owner.is_empty() {
            format!("devlore-{name}")
        } else {
            format!("devlore-{}-{name}", owner.to_lowercase())
        }
    }

    /// Whether `gh auth token` is a source: the human on GitHub, never an
    /// identity.
    pub fn may_use_gh(&self) -> bool {
        self.forge == ForgeKind::Github && self.who.is_human()
    }
}

/// `forge.kind` and `forge.repo` (empty when unset).
fn forge_of(config: &Config) -> Result<(ForgeKind, String), String> {
    let forge = config.forge.as_ref();
    let kind = forge
        .and_then(|f| f.kind)
        .ok_or_else(|| "forge.kind is not set".to_string())?;
    let repo = forge.and_then(|f| f.repo.clone()).unwrap_or_default();
    Ok((kind, repo))
}

/// `DEVLORE_TOKEN_<NAME>` for `name`: uppercased, anything but ASCII
/// letters and digits as `_`.
pub fn env_var(name: &str) -> String {
    let suffix: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("DEVLORE_TOKEN_{suffix}")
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
    /// `gh auth token --hostname github.com`'s output, or `None` when it
    /// fails or `gh` is missing.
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

    for var in request.env_vars() {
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
    if let Some(hit) = sources
        .keychain(&entry, request.keychain_account())
        .and_then(|v| {
            found(
                v,
                TokenSource::Keychain {
                    entry: entry.clone(),
                },
            )
        })
    {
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
        who: request.who.clone(),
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
            .args(GH_AUTH_TOKEN_ARGS)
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

/// `gh`'s arguments for the human's GitHub token. The host is pinned to
/// github.com: `gh auth token` alone answers for `gh`'s default host, which
/// may be a GitHub Enterprise Server whose token must never be sent to
/// api.github.com.
pub const GH_AUTH_TOKEN_ARGS: [&str; 4] = ["auth", "token", "--hostname", "github.com"];

/// Whether the token-file paths `a` and `b` name the same file: after
/// `~/` expansion, both resolved (`..`, symlinks) when they exist, else
/// compared as written. So an alias of the human's file is caught.
fn same_file(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a, b) = (expand_home(a), expand_home(b));
    match (std::fs::canonicalize(&a), std::fs::canonicalize(&b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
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

    fn identity(name: &str) -> Principal {
        Principal::Identity(name.into())
    }

    fn request(who: Principal, forge: ForgeKind, file: bool) -> TokenRequest {
        TokenRequest {
            who,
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
        // The human and identities, including an identity that happens to be
        // called `human` (only the human key gets `gh auth token`), on both
        // forges, with every subset of the four sources.
        let whos = [identity("agent"), identity("human"), Principal::Human];
        for forge in [ForgeKind::Gitea, ForgeKind::Github] {
            for who in &whos {
                let name = who.name();
                for mask in 0u8..16 {
                    let (env, key, file, gh) =
                        (mask & 1 != 0, mask & 2 != 0, mask & 4 != 0, mask & 8 != 0);
                    let mut fake = Fake::default();
                    let var = env_var(name);
                    if env {
                        fake.env.insert(var.clone(), "t-env".into());
                    }
                    if key {
                        fake.keychain
                            .insert(format!("devlore-fynix-{name}/{name}"), "t-key".into());
                    }
                    if file {
                        fake.files
                            .insert("/home/u/.devlore/token".into(), Ok("t-file\n".into()));
                    }
                    if gh {
                        fake.gh = Some("t-gh\n".into());
                    }
                    let req = request(who.clone(), forge, file);
                    let gh_allowed = forge == ForgeKind::Github && *who == Principal::Human;
                    assert_eq!(req.may_use_gh(), gh_allowed);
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
                    let what = format!("{forge:?} {who:?} mask {mask:04b}");
                    let got = lookup(&req, &fake);
                    match (expected, got) {
                        (Some((token, source)), Ok(found)) => {
                            assert_eq!(found.token.expose(), token, "{what}");
                            assert_eq!(found.source.to_string(), source, "{what}");
                        }
                        (
                            None,
                            Err(TokenError::NotFound {
                                who: got_who,
                                tried,
                            }),
                        ) => {
                            assert_eq!(&got_who, who, "{what}");
                            assert_eq!(
                                tried.contains(&"gh auth token".to_string()),
                                gh_allowed,
                                "{what}"
                            );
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
            &request(identity("reviewer"), ForgeKind::Gitea, false),
            &Fake::default(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no token for identity `reviewer` (looked in env DEVLORE_TOKEN_REVIEWER, \
             keychain devlore-fynix-reviewer); run `devlore auth set reviewer`"
        );
        let err = lookup(
            &request(Principal::Human, ForgeKind::Github, false),
            &Fake::default(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "no token for the human (looked in env DEVLORE_TOKEN_HUMAN, \
             keychain devlore-fynix-human, gh auth token); run `devlore auth set human`"
        );
    }

    // [#9-AC12]
    #[test]
    fn gh_is_only_for_the_human_on_github() {
        let fake = Fake {
            gh: Some("t-gh".into()),
            ..Fake::default()
        };
        // Identities never get it, on either forge, whatever their name.
        for name in ["agent", "reviewer", "human"] {
            for forge in [ForgeKind::Gitea, ForgeKind::Github] {
                assert!(
                    lookup(&request(identity(name), forge, false), &fake).is_err(),
                    "{name} on {forge:?}"
                );
            }
        }
        // The human only on GitHub.
        assert!(lookup(&request(Principal::Human, ForgeKind::Gitea, false), &fake).is_err());
        let found = lookup(&request(Principal::Human, ForgeKind::Github, false), &fake).unwrap();
        assert_eq!(found.source, TokenSource::GhCli);
    }

    // [#9-AC12]
    #[test]
    fn gh_is_asked_for_github_com_only() {
        assert_eq!(
            GH_AUTH_TOKEN_ARGS,
            ["auth", "token", "--hostname", "github.com"]
        );
    }

    // [#9-AC12]
    #[test]
    fn configured_names_override_the_defaults() {
        let mut fake = Fake::default();
        fake.env
            .insert("MY_REVIEWER_TOKEN".into(), "t-custom".into());
        fake.keychain
            .insert("custom-entry/reviewer".into(), "t-key".into());
        let mut req = request(identity("reviewer"), ForgeKind::Gitea, false);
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
        let found = lookup(&request(identity("agent"), ForgeKind::Gitea, false), &fake).unwrap();
        assert_eq!(found.token.expose(), "t-key");
    }

    // [#9-AC12]
    #[test]
    fn an_unreadable_configured_file_is_noted_and_the_lookup_goes_on() {
        // Nothing after the file: not found, naming the file and why.
        let err = lookup(
            &request(identity("agent"), ForgeKind::Gitea, true),
            &Fake::default(),
        )
        .unwrap_err();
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
        let found = lookup(&request(Principal::Human, ForgeKind::Github, true), &fake).unwrap();
        assert_eq!(found.source, TokenSource::GhCli);
        assert_eq!(found.token.expose(), "t-gh");
    }

    // [#9-AC12]
    #[test]
    fn found_tokens_never_print() {
        let mut fake = Fake::default();
        fake.env
            .insert("DEVLORE_TOKEN_AGENT".into(), "s3cr3t-value".into());
        let found = lookup(&request(identity("agent"), ForgeKind::Gitea, false), &fake).unwrap();
        assert!(!format!("{found:?}").contains("s3cr3t"));
    }

    fn config(kind: ForgeKind) -> Config {
        let mut config = Config::default();
        config.forge = Some(devlore_core::config::model::Forge {
            kind: Some(kind),
            url: Some("http://fynix-dev:3000".into()),
            repo: Some("Fynix/content-planner".into()),
            default_branch: None,
        });
        config
    }

    #[test]
    fn request_from_config_reads_forge_and_auth() {
        let mut config = config(ForgeKind::Gitea);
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
        assert_eq!(reviewer.who, identity("reviewer"));
        let agent = TokenRequest::from_config(&config, "agent").unwrap();
        assert_eq!(agent.auth.file.as_deref(), Some("~/agent.token"));
        assert_eq!(agent.keychain_entry(), "devlore-fynix-agent");
        assert!(TokenRequest::from_config(&Config::default(), "agent").is_err());
    }

    #[test]
    fn the_human_request_comes_from_the_human_key_not_from_identities() {
        // No `human` key: no request, even with an `auth.human` entry.
        let mut config = config(ForgeKind::Github);
        let mut auth = BTreeMap::new();
        auth.insert(
            "human".to_string(),
            AuthSource {
                keychain: Some("not-the-human".into()),
                ..AuthSource::default()
            },
        );
        config.auth = Some(auth);
        assert_eq!(TokenRequest::human_from_config(&config).unwrap(), None);

        config.human = Some(devlore_core::config::model::Human {
            user: Some("david".into()),
            env: Some("MY_GH_TOKEN".into()),
            keychain: None,
            file: Some("~/.david.token".into()),
        });
        let human = TokenRequest::human_from_config(&config).unwrap().unwrap();
        assert_eq!(human.who, Principal::Human);
        assert_eq!(human.env_var(), "DEVLORE_TOKEN_HUMAN");
        assert_eq!(human.auth.env.as_deref(), Some("MY_GH_TOKEN"));
        assert_eq!(human.auth.file.as_deref(), Some("~/.david.token"));
        assert_eq!(human.keychain_entry(), "devlore-fynix-human");
        assert_eq!(human.keychain_account(), "human");
        assert!(human.may_use_gh());

        // An identity can't take the human's name (and so its sources).
        let err = TokenRequest::from_config(&config, "human").unwrap_err();
        assert!(err.contains("reserved for the human"), "{err}");
    }

    // [#9-AC12]
    #[test]
    fn identities_named_like_the_human_are_refused() {
        let config = config(ForgeKind::Github);
        // Every name whose token variable is DEVLORE_TOKEN_HUMAN.
        for name in ["human", "Human", "HUMAN", "hUMAN"] {
            assert_eq!(env_var(name), env_var(HUMAN), "{name}");
            let err = TokenRequest::from_config(&config, name).unwrap_err();
            assert!(err.contains("reserved for the human"), "{name}: {err}");
            assert!(err.contains("DEVLORE_TOKEN_HUMAN"), "{name}: {err}");
        }
        // Lookalikes with their own variable and keychain entry are fine.
        for (name, var) in [
            ("hu-man", "DEVLORE_TOKEN_HU_MAN"),
            ("hu_man", "DEVLORE_TOKEN_HU_MAN"),
            ("humans", "DEVLORE_TOKEN_HUMANS"),
        ] {
            let req = TokenRequest::from_config(&config, name).unwrap();
            assert_eq!(req.env_var(), var);
            assert_ne!(req.keychain_entry(), "devlore-fynix-human");
        }
    }

    // [#9-AC12]
    #[test]
    fn identities_configured_with_the_humans_sources_are_refused() {
        let with_auth = |config: &Config, source: AuthSource| {
            let mut config = config.clone();
            let mut auth = BTreeMap::new();
            auth.insert("github/reviewer".to_string(), source);
            config.auth = Some(auth);
            TokenRequest::from_config(&config, "reviewer")
        };
        let unconfigured = config(ForgeKind::Github);
        let refused = |result: Result<TokenRequest, String>, source: &str| {
            let err = result.unwrap_err();
            assert!(
                err.contains(&format!("would read the human's token from {source}")),
                "{source}: {err}"
            );
        };

        // The human's defaults, even with no `human` key.
        refused(
            with_auth(
                &unconfigured,
                AuthSource {
                    env: Some("DEVLORE_TOKEN_HUMAN".into()),
                    ..AuthSource::default()
                },
            ),
            "env DEVLORE_TOKEN_HUMAN",
        );
        for entry in ["devlore-fynix-human", "devlore-Fynix-Human"] {
            refused(
                with_auth(
                    &unconfigured,
                    AuthSource {
                        keychain: Some(entry.into()),
                        ..AuthSource::default()
                    },
                ),
                &format!("keychain {entry}"),
            );
        }

        // The human's configured sources.
        let mut configured = config(ForgeKind::Github);
        configured.human = Some(devlore_core::config::model::Human {
            user: Some("david".into()),
            env: Some("MY_GH_TOKEN".into()),
            keychain: Some("david-gh".into()),
            file: Some("~/.david.token".into()),
        });
        refused(
            with_auth(
                &configured,
                AuthSource {
                    env: Some("MY_GH_TOKEN".into()),
                    ..AuthSource::default()
                },
            ),
            "env MY_GH_TOKEN",
        );
        refused(
            with_auth(
                &configured,
                AuthSource {
                    keychain: Some("david-gh".into()),
                    ..AuthSource::default()
                },
            ),
            "keychain david-gh",
        );
        refused(
            with_auth(
                &configured,
                AuthSource {
                    file: Some("~/.david.token".into()),
                    ..AuthSource::default()
                },
            ),
            "token file ~/.david.token",
        );
        // The human pointing `human.env` at an identity's own variable would
        // hand that identity the human's token too.
        let mut taken = configured.clone();
        taken.human.as_mut().unwrap().env = Some("DEVLORE_TOKEN_REVIEWER".into());
        refused(
            with_auth(&taken, AuthSource::default()),
            "env DEVLORE_TOKEN_REVIEWER",
        );

        // Sources of its own are fine.
        let own = with_auth(
            &configured,
            AuthSource {
                env: Some("REVIEWER_TOKEN".into()),
                keychain: Some("devlore-fynix-reviewer".into()),
                file: Some("~/.reviewer.token".into()),
            },
        )
        .unwrap();
        assert_eq!(own.who, identity("reviewer"));
    }

    // [#9-AC12]
    #[test]
    fn identities_reading_an_alias_of_the_humans_token_file_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let human_file = dir.path().join("human.token");
        std::fs::write(&human_file, "t-human").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let mut config = config(ForgeKind::Github);
        config.human = Some(devlore_core::config::model::Human {
            user: Some("david".into()),
            env: None,
            keychain: None,
            file: Some(human_file.to_string_lossy().into_owned()),
        });
        let with_file = |path: &std::path::Path| {
            let mut config = config.clone();
            let mut auth = BTreeMap::new();
            auth.insert(
                "github/reviewer".to_string(),
                AuthSource {
                    file: Some(path.to_string_lossy().into_owned()),
                    ..AuthSource::default()
                },
            );
            config.auth = Some(auth);
            TokenRequest::from_config(&config, "reviewer")
        };
        // A `..` path to it.
        let dotted = dir.path().join("sub").join("..").join("human.token");
        let err = with_file(&dotted).unwrap_err();
        assert!(
            err.contains("would read the human's token from token file"),
            "{err}"
        );
        // A symlink to it.
        #[cfg(unix)]
        {
            let link = dir.path().join("link.token");
            std::os::unix::fs::symlink(&human_file, &link).unwrap();
            let err = with_file(&link).unwrap_err();
            assert!(
                err.contains("would read the human's token from token file"),
                "{err}"
            );
        }
        // A file of its own is fine.
        let own = dir.path().join("reviewer.token");
        std::fs::write(&own, "t-reviewer").unwrap();
        assert!(with_file(&own).is_ok());
    }

    #[test]
    fn env_var_names() {
        assert_eq!(env_var("reviewer"), "DEVLORE_TOKEN_REVIEWER");
        assert_eq!(env_var("spec-reviewer"), "DEVLORE_TOKEN_SPEC_REVIEWER");
        assert_eq!(env_var(HUMAN), "DEVLORE_TOKEN_HUMAN");
        assert_eq!(env_var("Human"), "DEVLORE_TOKEN_HUMAN");
        assert_eq!(env_var("hu-man"), "DEVLORE_TOKEN_HU_MAN");
    }
}
