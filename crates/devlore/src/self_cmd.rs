//! `devlore self update` (issue #15; distribution.md, "Updating"): replaces
//! this binary with the latest release that dist built.
//!
//! It reads the release's `dist-manifest.json` to learn the latest
//! version, and only goes on when that is newer than this binary (never an
//! older or equal one). It then downloads this target's archive
//! (`devlore-<target>.tar.xz`) and its checksum (`<archive>.sha256`, else
//! the release's `sha256.sum`), refuses unless the archive's SHA-256 is
//! exactly the published one, unpacks the `devlore` binary in memory, and
//! replaces the running binary atomically: a new file in the same
//! directory, with the old file's permissions, renamed over it.
//!
//! Nothing downloaded is ever run: no installer script, no updater
//! program, not the new binary itself. It never pushes a tag or makes a
//! release. The checksum guards against a corrupt or swapped download from
//! the release's storage; it comes from the same release, so it can't
//! vouch for a release made with stolen publishing rights.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use devlore_core::selfupdate::{self, Plan};
use sha2::{Digest, Sha256};

use crate::spec_cmd::fail;
use crate::{Failure, Output};

/// Where releases are when nothing says otherwise.
pub const DEFAULT_RELEASES: &str = "https://github.com/davidboothe/devlore/releases";

/// Overrides [`DEFAULT_RELEASES`] in test builds only (debug builds with
/// the `test-fake-forge` feature, as `DEVLORE_TEST_FAKE_FORGE`): a release
/// binary always updates from [`DEFAULT_RELEASES`], because whoever sets
/// the variable would control the archive and its checksum alike.
pub const RELEASES_ENV: &str = "DEVLORE_RELEASES_URL";

/// The releases root this binary updates from: [`DEFAULT_RELEASES`], or in
/// test builds `DEVLORE_RELEASES_URL` when it is set.
pub fn releases_from_env() -> Result<String, Failure> {
    #[cfg(all(feature = "test-fake-forge", debug_assertions))]
    let value = std::env::var(RELEASES_ENV).ok();
    #[cfg(not(all(feature = "test-fake-forge", debug_assertions)))]
    let value: Option<String> = None;
    releases_base(value)
}

/// The largest archive or binary devlore accepts.
const MAX_BYTES: u64 = 300 * 1024 * 1024;

/// Fetches a URL's body; `Ok(None)` for a 404.
pub type Fetch<'a> = &'a dyn Fn(&str) -> Result<Option<Vec<u8>>, String>;

/// What `self update` works with.
pub struct UpdateEnv<'a> {
    /// The releases root: `<base>/latest/download/<file>` and
    /// `<base>/download/v<version>/<file>`.
    pub base: String,
    /// This binary's version.
    pub current: String,
    /// This binary's target triple.
    pub target: String,
    /// The binary to replace.
    pub exe: PathBuf,
    pub fetch: Fetch<'a>,
}

/// The releases root from `DEVLORE_RELEASES_URL`, else the default.
/// Plain HTTP is only allowed to this machine (`localhost`, `127.0.0.1`,
/// `[::1]`).
pub fn releases_base(value: Option<String>) -> Result<String, Failure> {
    let base = value
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASES.to_string());
    let base = base.trim_end_matches('/').to_string();
    let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|p| {
            base.strip_prefix(p)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        });
    if !base.starts_with("https://") && !local {
        return Err(fail(format!(
            "{RELEASES_ENV} `{base}` must be an https:// URL"
        )));
    }
    Ok(base)
}

/// A blocking HTTPS getter (rustls), redirects followed, no credentials.
pub fn http_fetch(url: &str) -> Result<Option<Vec<u8>>, String> {
    // From an https:// release, every redirect must stay https too.
    let client = reqwest::blocking::Client::builder()
        .https_only(url.starts_with("https://"))
        .timeout(Duration::from_secs(300))
        .user_agent(concat!("devlore/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("could not set up HTTP: {e}"))?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| format!("could not fetch {url}: {e}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("{url}: HTTP {}", response.status()));
    }
    let mut body = Vec::new();
    response
        .take(MAX_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("could not read {url}: {e}"))?;
    if body.len() as u64 > MAX_BYTES {
        return Err(format!("{url} is larger than {MAX_BYTES} bytes"));
    }
    Ok(Some(body))
}

/// `devlore self update`.
pub fn update(env: &UpdateEnv<'_>) -> Result<Output, Failure> {
    if env.target.is_empty() {
        return Err(fail(
            "this binary doesn't know its target triple, so it can't pick a release archive",
        ));
    }
    let manifest_url = format!("{}/latest/download/dist-manifest.json", env.base);
    let manifest = (env.fetch)(&manifest_url)
        .map_err(fail)?
        .ok_or_else(|| fail(format!("no release manifest at {manifest_url}")))?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest)
        .map_err(|e| fail(format!("the release manifest doesn't parse: {e}")))?;
    let latest = selfupdate::manifest_version(&manifest)
        .ok_or_else(|| fail("the release manifest names no version"))?;
    let (latest, breaking) = match selfupdate::plan(&env.current, &latest)
        .map_err(|e| fail(format!("refused: {e}; nothing was installed")))?
    {
        Plan::UpToDate => {
            return Ok(Output::ok(format!(
                "devlore {} is up to date (the latest release is {latest}); nothing changed.\n",
                env.current
            )));
        }
        Plan::Update { latest, breaking } => (latest, breaking),
    };
    let dir = format!("{}/download/v{latest}", env.base);
    let archive_name = selfupdate::archive_name(&env.target);
    let archive = (env.fetch)(&format!("{dir}/{archive_name}"))
        .map_err(fail)?
        .ok_or_else(|| {
            fail(format!(
                "release {latest} has no {archive_name} for this platform"
            ))
        })?;
    // The archive's own `.sha256` may be a bare sum; `sha256.sum` lists
    // many files, so only a line naming the archive counts there.
    let (sums, allow_bare) = match (env.fetch)(&format!(
        "{dir}/{}",
        selfupdate::checksum_name(&archive_name)
    ))
    .map_err(fail)?
    {
        Some(text) => (text, true),
        None => (
            (env.fetch)(&format!("{dir}/sha256.sum"))
                .map_err(fail)?
                .ok_or_else(|| {
                    fail(format!(
                        "refused: release {latest} publishes no checksum for {archive_name}; \
                         nothing was installed"
                    ))
                })?,
            false,
        ),
    };
    let want = selfupdate::checksum_for(&String::from_utf8_lossy(&sums), &archive_name, allow_bare)
        .map_err(|e| fail(format!("refused: {e}; nothing was installed")))?;
    let got = hex(&Sha256::digest(&archive));
    if got != want {
        return Err(fail(format!(
            "refused: {archive_name}'s SHA-256 is {got}, but release {latest} publishes {want}; \
             nothing was installed"
        )));
    }
    let binary = unpack(&archive).map_err(|e| fail(format!("{archive_name}: {e}")))?;
    replace(&env.exe, &binary)
        .map_err(|e| fail(format!("could not replace {}: {e}", env.exe.display())))?;
    let mut text = format!(
        "Updated devlore {} → {latest} ({}, SHA-256 verified).\n",
        env.current,
        env.exe.display()
    );
    if breaking {
        text.push_str(
            "This is a 0.x minor release, which may change behaviour: read the changelog.\n",
        );
    }
    Ok(Output::ok(text))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A writer that refuses to grow past `cap` bytes (a decompression bomb).
struct Capped {
    bytes: Vec<u8>,
    cap: u64,
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len() as u64 + buf.len() as u64 > self.cap {
            return Err(std::io::Error::other("too large unpacked"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The `devlore` regular file in a `.tar.xz`, read in memory. Links and
/// anything named otherwise are skipped; none of it is written to disk.
pub fn unpack(archive: &[u8]) -> Result<Vec<u8>, String> {
    let mut tar = Capped {
        bytes: Vec::new(),
        cap: MAX_BYTES,
    };
    lzma_rs::xz_decompress(&mut std::io::BufReader::new(archive), &mut tar).map_err(|e| {
        format!("not an xz archive, or larger than {MAX_BYTES} bytes unpacked: {e}")
    })?;
    let tar = tar.bytes;
    let mut entries = tar::Archive::new(tar.as_slice());
    for entry in entries
        .entries()
        .map_err(|e| format!("not a tar archive: {e}"))?
    {
        let mut entry = entry.map_err(|e| format!("a bad tar entry: {e}"))?;
        let is_binary = entry
            .path()
            .ok()
            .and_then(|p| p.file_name().map(|n| n == selfupdate::APP))
            .unwrap_or(false);
        if !is_binary || !entry.header().entry_type().is_file() {
            continue;
        }
        if entry.size() > MAX_BYTES {
            return Err("the binary in it is too large".into());
        }
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|e| format!("could not read the binary: {e}"))?;
        if bytes.is_empty() {
            return Err("the binary in it is empty".into());
        }
        return Ok(bytes);
    }
    Err(format!("no `{}` binary in it", selfupdate::APP))
}

/// Replaces `exe` with `bytes`: written to a new file in the same
/// directory with `exe`'s permissions, synced, then renamed over it.
pub fn replace(exe: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let meta = fs::metadata(exe)?;
    let dir = exe.parent().unwrap_or(Path::new("."));
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "devlore".into());
    let tmp = dir.join(format!(".{name}.update-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let result = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        // The old file's permissions, without setuid, setgid or sticky.
        f.set_permissions(fs::Permissions::from_mode(
            meta.permissions().mode() & 0o777,
        ))?;
        f.sync_all()?;
        fs::rename(&tmp, exe)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
