//! `devlore auth set <identity>|human` and `devlore auth check` (issue #9).
//!
//! - `auth set` reads a token (hidden on a terminal, a line of stdin
//!   otherwise), checks it with `whoami`, and only then stores it in the OS
//!   keychain under the identity's entry (`auth.<id>.keychain`, or
//!   `devlore-<owner>-<identity>`). `auth set human` does the same for the
//!   human (the personal `human` key: `human.keychain`, or
//!   `devlore-<owner>-human`).
//! - `auth check` looks up every configured identity's token
//!   ([`devlore_forge::auth::lookup`]), calls `whoami` with it and prints one
//!   row per identity, then a `human` row when the `human` key is set. It
//!   exits 1 when any row fails, and fails when there is neither.
//! - An identity's token signed in as the human's account (`human.user`)
//!   is refused by both: identities never use the human's account.
//!
//! `--verbose` logs each request to stderr through the HTTP client's logger,
//! which shows `Authorization` as `***` and scrubs the token from anything
//! it prints. No code here prints a token.
//!
//! Tests point [`TEST_KEYCHAIN_ENV`] at a directory so they never touch the
//! real keychain: entries are then files in that directory. It exists for
//! tests only; the command says so whenever it uses one.

use std::fmt;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use devlore_core::config::Config;
use devlore_forge::auth::{
    self, HUMAN, Principal, SystemTokenSources, TokenError, TokenRequest, TokenSources,
};
use devlore_forge::connect::{self, ForgeTarget};
use devlore_forge::http::{Logger, Token};
use devlore_forge::{Forge, ForgeError};

use devlore::config_cmd::{self, Failure};

/// Names a directory to use as the keychain instead of the OS keychain.
/// For tests only: honoured in debug builds (which the CLI tests run) and
/// ignored in release builds, so a stray variable can never redirect a
/// user's tokens to plain files.
pub const TEST_KEYCHAIN_ENV: &str = "DEVLORE_TEST_KEYCHAIN_DIR";

/// Where tokens are stored: the OS keychain, or a test directory.
#[derive(Debug, Clone)]
enum Keychain {
    Os,
    Dir(PathBuf),
}

impl Keychain {
    fn from_env() -> Self {
        if !cfg!(debug_assertions) {
            return Keychain::Os;
        }
        match std::env::var_os(TEST_KEYCHAIN_ENV).filter(|v| !v.is_empty()) {
            Some(dir) => Keychain::Dir(PathBuf::from(dir)),
            None => Keychain::Os,
        }
    }

    /// The file a test keychain keeps `entry` for `identity` in.
    fn file(dir: &Path, entry: &str, identity: &str) -> PathBuf {
        let safe = |s: &str| -> String {
            s.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect()
        };
        dir.join(format!("{}@{}", safe(entry), safe(identity)))
    }

    fn get(&self, entry: &str, identity: &str) -> Option<String> {
        match self {
            Keychain::Os => auth::OsKeychain.get(entry, identity).ok().flatten(),
            Keychain::Dir(dir) => std::fs::read_to_string(Self::file(dir, entry, identity)).ok(),
        }
    }

    fn set(&self, entry: &str, identity: &str, token: &Token) -> Result<(), String> {
        match self {
            Keychain::Os => auth::OsKeychain.set(entry, identity, token),
            Keychain::Dir(dir) => {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                write_private(&Self::file(dir, entry, identity), token.expose())
                    .map_err(|e| e.to_string())
            }
        }
    }
}

impl fmt::Display for Keychain {
    /// `macOS keychain`, `system keychain`, or the test directory.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Keychain::Os if cfg!(target_os = "macos") => f.write_str("macOS keychain"),
            Keychain::Os => f.write_str("system keychain"),
            Keychain::Dir(dir) => write!(f, "test keychain {}", dir.display()),
        }
    }
}

/// Writes `text` to `path`, readable by the owner only where that applies.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(text.as_bytes())
}

/// The real token sources, with the keychain from [`Keychain::from_env`].
struct Sources {
    keychain: Keychain,
}

impl TokenSources for Sources {
    fn env(&self, var: &str) -> Option<String> {
        SystemTokenSources.env(var)
    }
    fn keychain(&self, entry: &str, identity: &str) -> Option<String> {
        self.keychain.get(entry, identity)
    }
    fn read_file(&self, path: &str) -> Result<String, String> {
        SystemTokenSources.read_file(path)
    }
    fn gh_auth_token(&self) -> Option<String> {
        SystemTokenSources.gh_auth_token()
    }
}

/// The request logger for `--verbose`: each line to stderr.
fn logger(verbose: bool) -> Option<Logger> {
    verbose.then(|| -> Logger { Arc::new(|line: &str| eprintln!("{line}")) })
}

fn forge_error(err: ForgeError) -> Failure {
    Failure::Message(err.to_string())
}

/// The resolved config, with a forge to talk to.
fn load(flags: Vec<String>) -> Result<(Config, ForgeTarget), Failure> {
    let config = config_cmd::resolve(flags)?.config;
    let target = ForgeTarget::from_config(&config).map_err(forge_error)?;
    Ok((config, target))
}

/// The configured login for `who` (`identities.<identity>.user` or
/// `human.user`), with the key it's set under.
fn configured_user<'a>(config: &'a Config, who: &Principal) -> Option<(&'a str, String)> {
    let (user, key) = match who {
        Principal::Identity(identity) => (
            config.identities.as_ref()?.get(identity)?.user.as_deref(),
            format!("identities.{identity}.user"),
        ),
        Principal::Human => (
            config.human.as_ref()?.user.as_deref(),
            format!("{HUMAN}.user"),
        ),
    };
    Some((user.filter(|u| !u.is_empty())?, key))
}

/// `None` when `login` is the account `who` should be, else why not. An
/// identity must never be the human's account (`human.user`), whether or
/// not its own user is configured (ADR 0006). Forge logins (GitHub's and
/// Gitea's) are case-insensitive, so `David` and `david` are the same
/// account.
fn wrong_account(config: &Config, who: &Principal, login: &str) -> Option<String> {
    if let Principal::Identity(identity) = who
        && let Some((human, key)) = configured_user(config, &Principal::Human)
        && human.eq_ignore_ascii_case(login)
    {
        return Some(format!(
            "signed in as `{login}`, the human's account ({key}); identity `{identity}` \
             must have an account of its own"
        ));
    }
    let (want, key) = configured_user(config, who)?;
    (!want.eq_ignore_ascii_case(login))
        .then(|| format!("signed in as `{login}`, but {key} is `{want}`"))
}

/// The token request for `name`: `human` is the human (the `human` key),
/// anything else an identity under `identities.*`.
fn request_for(config: &Config, name: &str) -> Result<TokenRequest, Failure> {
    if name == HUMAN {
        return TokenRequest::human_from_config(config)
            .map_err(Failure::Message)?
            .ok_or_else(|| {
                Failure::Message(format!(
                    "no `{HUMAN}` in the config: set `{HUMAN}.user` to your forge login \
                     in your user config (~/.config/devlore/config.yaml)"
                ))
            });
    }
    let known = config
        .identities
        .as_ref()
        .is_some_and(|ids| ids.contains_key(name));
    if !known {
        return Err(Failure::Message(format!(
            "no identity `{name}` in the config (identities.{name})"
        )));
    }
    TokenRequest::from_config(config, name).map_err(Failure::Message)
}

/// How a failed `whoami` reads in the STATUS column. A rejected token is
/// always `401 Unauthorized: token rejected`, whatever the forge said.
fn status_of(err: &ForgeError) -> String {
    match err {
        ForgeError::Unauthorized { .. } => ForgeError::Unauthorized {
            message: String::new(),
        }
        .to_string(),
        other => other.to_string(),
    }
}

/// Reads the token: hidden from a terminal, else the first line of stdin.
fn read_token(prompt: &str) -> Result<Token, Failure> {
    let stdin = io::stdin();
    let text = if stdin.is_terminal() {
        rpassword::prompt_password(prompt)
            .map_err(|e| Failure::Message(format!("could not read the token: {e}")))?
    } else {
        eprintln!("{prompt}");
        let mut line = String::new();
        stdin
            .lock()
            .read_line(&mut line)
            .map_err(|e| Failure::Message(format!("could not read the token: {e}")))?;
        line
    };
    let token = Token::new(text);
    if token.is_empty() {
        return Err(Failure::Message(
            "no token entered; nothing was stored".into(),
        ));
    }
    Ok(token)
}

/// Prints and flushes `text` without a newline.
fn print_partial(text: &str) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// `devlore auth set <identity>`, or `devlore auth set human`.
pub fn set(flags: Vec<String>, name: &str, verbose: bool) -> Result<(), Failure> {
    let (config, target) = load(flags)?;
    let request = request_for(&config, name)?;
    let entry = request.keychain_entry();
    let account = request.keychain_account();
    let keychain = Keychain::from_env();

    let token = read_token(&format!(
        "Token for {} on {} {} (input hidden):",
        request.who,
        target.kind.as_str(),
        target.url
    ))?;

    print_partial("Checking… ");
    let forge = connect::connect(&config, token.clone(), logger(verbose)).map_err(forge_error)?;
    let user = match forge.whoami() {
        Ok(user) => user,
        Err(err) => {
            println!("failed.");
            return Err(Failure::Message(format!(
                "{}; nothing was stored",
                status_of(&err)
            )));
        }
    };
    println!("authenticated as `{}`.", user.login);
    if let Some(problem) = wrong_account(&config, &request.who, &user.login) {
        return Err(Failure::Message(format!("{problem}; nothing was stored")));
    }

    keychain.set(&entry, account, &token).map_err(|e| {
        Failure::Message(format!("could not store the token in the {keychain}: {e}"))
    })?;
    println!("Stored in the {keychain} as `{entry}`.");
    Ok(())
}

/// A handle on the configured forge acting as `identity`, with its token
/// found as `auth check` finds it.
pub fn identity_forge(config: &Config, identity: &str) -> Result<Box<dyn Forge>, Failure> {
    let request = request_for(config, identity)?;
    let forge = match test_fake_forge(config, &request)? {
        Some(fake) => fake,
        None => {
            let sources = Sources {
                keychain: Keychain::from_env(),
            };
            let found = auth::lookup(&request, &sources).map_err(|_| {
                Failure::Message(format!(
                    "no token for identity `{identity}`: run {}",
                    TokenError::hint(identity)
                ))
            })?;
            connect::connect(config, found.token, None).map_err(forge_error)?
        }
    };
    // The token must sign in as the identity's own account, as `auth set`
    // and `auth check` require: never the human's, never another one.
    let user = forge.whoami().map_err(|err| {
        Failure::Message(format!(
            "identity `{identity}`'s token: {}",
            status_of(&err)
        ))
    })?;
    if let Some(problem) = wrong_account(config, &request.who, &user.login) {
        return Err(Failure::Message(format!(
            "identity `{identity}`'s token: {problem}"
        )));
    }
    Ok(forge)
}

/// `identity`'s token, found as [`identity_forge`] finds it, for the one
/// place devlore hands a token to git (`asset put`'s large-file push). The
/// caller checks the account with the forge first.
pub fn identity_token(
    config: &Config,
    identity: &str,
) -> Result<devlore_forge::http::Token, Failure> {
    let request = request_for(config, identity)?;
    let sources = Sources {
        keychain: Keychain::from_env(),
    };
    auth::lookup(&request, &sources)
        .map(|found| found.token)
        .map_err(|_| {
            Failure::Message(format!(
                "no token for identity `{identity}`: run {}",
                TokenError::hint(identity)
            ))
        })
}

/// Where `name`'s token comes from (`keychain`, `env ...`), never the
/// token itself; or why there is none.
pub fn token_source(config: &Config, name: &str) -> Result<String, String> {
    let request = request_for(config, name).map_err(|f| match f {
        Failure::Message(m) | Failure::Rendered(m) => m,
        Failure::Silent => "failed".into(),
    })?;
    let sources = Sources {
        keychain: Keychain::from_env(),
    };
    auth::lookup(&request, &sources)
        .map(|found| found.source.to_string())
        .map_err(|_| format!("no token: run {}", TokenError::hint(name)))
}

/// Names the state file of a fake forge (`FakeHub::open`) every command
/// acts on instead of the configured backend. Test-only: read only in
/// debug builds with the `test-fake-forge` feature. A build with dev
/// dependencies (`cargo test`, `cargo build --all-targets`) turns the
/// feature on, release profile included, so `debug_assertions` keeps the
/// hook out of every release binary.
#[cfg(all(feature = "test-fake-forge", debug_assertions))]
pub const TEST_FAKE_FORGE_ENV: &str = "DEVLORE_TEST_FAKE_FORGE";

/// With `DEVLORE_TEST_FAKE_FORGE` set (debug builds with feature
/// `test-fake-forge` only): a
/// handle on that file-backed fake forge, logged in as the account
/// `request`'s identity is configured to use (`identities.<id>.user` or
/// `human.user`, else the identity's name). No token is looked up; the
/// caller's account checks run as for a real forge.
#[cfg(all(feature = "test-fake-forge", debug_assertions))]
fn test_fake_forge(
    config: &Config,
    request: &TokenRequest,
) -> Result<Option<Box<dyn Forge>>, Failure> {
    let Some(path) = std::env::var_os(TEST_FAKE_FORGE_ENV).filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let hub = devlore_forge::fake::FakeHub::open(PathBuf::from(&path)).map_err(|e| {
        Failure::Message(format!(
            "{TEST_FAKE_FORGE_ENV}: could not open the fake forge: {e}"
        ))
    })?;
    let login = configured_user(config, &request.who)
        .map(|(user, _)| user.to_string())
        .unwrap_or_else(|| request.who.name().to_string());
    Ok(Some(Box::new(hub.login(&login))))
}

/// Without the `test-fake-forge` feature, and in every release build,
/// there is no fake forge.
#[cfg(not(all(feature = "test-fake-forge", debug_assertions)))]
fn test_fake_forge(
    _config: &Config,
    _request: &TokenRequest,
) -> Result<Option<Box<dyn Forge>>, Failure> {
    Ok(None)
}

/// One `auth check` row.
struct Row {
    identity: String,
    account: String,
    source: String,
    status: String,
    ok: bool,
}

/// `devlore auth check`. The table goes to stdout; `Ok(false)` when any
/// row failed.
pub fn check(flags: Vec<String>, verbose: bool) -> Result<bool, Failure> {
    let (config, _target) = load(flags)?;
    let mut requests: Vec<TokenRequest> = config
        .identities
        .as_ref()
        .map(|ids| {
            ids.keys()
                .map(|identity| TokenRequest::from_config(&config, identity))
                .collect::<Result<_, _>>()
        })
        .transpose()
        .map_err(Failure::Message)?
        .unwrap_or_default();
    // The human, after the identities.
    if let Some(human) = TokenRequest::human_from_config(&config).map_err(Failure::Message)? {
        requests.push(human);
    }
    if requests.is_empty() {
        return Err(Failure::Message(format!(
            "no identities (identities.*) and no `{HUMAN}` in the config: nothing to check"
        )));
    }
    let sources = Sources {
        keychain: Keychain::from_env(),
    };
    let rows: Vec<Row> = requests
        .iter()
        .map(|request| check_one(&config, request, &sources, verbose))
        .collect::<Result<_, _>>()?;
    let ok = rows.iter().all(|r| r.ok);
    crate::write_stdout(table(&rows).as_bytes()).map_err(Failure::Message)?;
    Ok(ok)
}

fn check_one(
    config: &Config,
    request: &TokenRequest,
    sources: &Sources,
    verbose: bool,
) -> Result<Row, Failure> {
    let identity = request.who.name();
    let failed = |source: String, status: String| Row {
        identity: identity.to_string(),
        account: "-".into(),
        source,
        status,
        ok: false,
    };
    let found = match auth::lookup(request, sources) {
        Ok(found) => found,
        Err(TokenError::NotFound { .. }) => {
            return Ok(failed(
                "-".into(),
                format!("no token: run {}", TokenError::hint(identity)),
            ));
        }
    };
    let source = found.source.to_string();
    let forge = connect::connect(config, found.token, logger(verbose)).map_err(forge_error)?;
    Ok(match forge.whoami() {
        Err(err) => failed(source, status_of(&err)),
        Ok(user) => {
            let problem = wrong_account(config, &request.who, &user.login);
            Row {
                identity: identity.to_string(),
                account: user.login,
                source,
                ok: problem.is_none(),
                status: problem.unwrap_or_else(|| "ok".into()),
            }
        }
    })
}

/// The `auth check` table: columns as wide as their widest cell, two
/// spaces apart, the last unpadded.
fn table(rows: &[Row]) -> String {
    let header = ["IDENTITY", "ACCOUNT", "SOURCE", "STATUS"];
    let cells: Vec<[&str; 4]> = std::iter::once(header)
        .chain(rows.iter().map(|r| {
            [
                r.identity.as_str(),
                r.account.as_str(),
                r.source.as_str(),
                r.status.as_str(),
            ]
        }))
        .collect();
    let mut widths = [0usize; 3];
    for line in &cells {
        for (w, cell) in widths.iter_mut().zip(line) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for line in &cells {
        for (w, cell) in widths.iter().zip(line) {
            out.push_str(cell);
            out.push_str(&" ".repeat(w - cell.chars().count() + 2));
        }
        out.push_str(line[3]);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(identity: &str, account: &str, source: &str, status: &str) -> Row {
        Row {
            identity: identity.into(),
            account: account.into(),
            source: source.into(),
            status: status.into(),
            ok: status == "ok",
        }
    }

    #[test]
    fn table_columns_fit_the_widest_cell() {
        let text = table(&[
            row("agent", "agent", "keychain", "ok"),
            row(
                "reviewer",
                "-",
                "env DEVLORE_TOKEN_REVIEWER",
                "401 Unauthorized: token rejected",
            ),
            row("human", "david", "gh auth token", "ok"),
        ]);
        assert_eq!(
            text,
            "IDENTITY  ACCOUNT  SOURCE                      STATUS\n\
             agent     agent    keychain                    ok\n\
             reviewer  -        env DEVLORE_TOKEN_REVIEWER  401 Unauthorized: token rejected\n\
             human     david    gh auth token               ok\n"
        );
    }

    #[test]
    fn wrong_account_ignores_login_case() {
        use devlore_core::config::model::{Human, Identity};
        let config = Config {
            identities: Some(
                [(
                    "agent".to_string(),
                    Identity {
                        user: Some("Devlore-Bot".into()),
                    },
                )]
                .into(),
            ),
            human: Some(Human {
                user: Some("David".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let agent = Principal::Identity("agent".into());
        assert_eq!(wrong_account(&config, &agent, "devlore-bot"), None);
        assert_eq!(wrong_account(&config, &Principal::Human, "DAVID"), None);
        assert!(wrong_account(&config, &agent, "someone-else").is_some());
        assert!(wrong_account(&config, &Principal::Human, "davidx").is_some());
    }

    #[test]
    fn an_identity_signed_in_as_the_human_is_the_wrong_account() {
        use devlore_core::config::model::{Human, Identity};
        let config = Config {
            identities: Some(
                [
                    ("agent".to_string(), Identity { user: None }),
                    (
                        "reviewer".to_string(),
                        Identity {
                            user: Some("David".into()),
                        },
                    ),
                ]
                .into(),
            ),
            human: Some(Human {
                user: Some("david".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        for identity in ["agent", "reviewer"] {
            let who = Principal::Identity(identity.into());
            let problem = wrong_account(&config, &who, "DAVID").expect(identity);
            assert!(
                problem.contains("the human's account (human.user)"),
                "{problem}"
            );
        }
        assert_eq!(wrong_account(&config, &Principal::Human, "David"), None);
        assert_eq!(
            wrong_account(&config, &Principal::Identity("agent".into()), "bot"),
            None
        );
    }

    #[test]
    fn unauthorized_always_reads_token_rejected() {
        let err = ForgeError::Unauthorized {
            message: "invalid username, password or token".into(),
        };
        assert_eq!(status_of(&err), "401 Unauthorized: token rejected");
    }

    #[test]
    fn test_keychain_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let keychain = Keychain::Dir(dir.path().join("kc"));
        assert_eq!(keychain.get("devlore-x-agent", "agent"), None);
        keychain
            .set("devlore-x-agent", "agent", &Token::new("t0k"))
            .unwrap();
        assert_eq!(
            keychain.get("devlore-x-agent", "agent").as_deref(),
            Some("t0k")
        );
    }
}
