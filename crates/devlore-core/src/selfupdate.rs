//! `devlore self update` (issue #15; distribution.md): the pure parts. Which
//! release to take, which archive fits this binary, and reading the
//! checksums dist publishes next to it.
//!
//! dist publishes each release with, per target, an archive
//! `devlore-<target>.tar.xz`, its checksum `devlore-<target>.tar.xz.sha256`
//! (`<hex> *<file>` or `<hex>  <file>`), and `sha256.sum` holding every
//! archive's line, plus `dist-manifest.json`, whose `announcement_tag`
//! names the release (`v0.3.0`).

use crate::install::parse_version;

/// The app's name in dist's archive names.
pub const APP: &str = "devlore";

/// The archive for `target`: `devlore-<target>.tar.xz`.
pub fn archive_name(target: &str) -> String {
    format!("{APP}-{target}.tar.xz")
}

/// The per-archive checksum file's name.
pub fn checksum_name(archive: &str) -> String {
    format!("{archive}.sha256")
}

/// The release a `dist-manifest.json` describes: its tag (`v0.3.0`), or
/// else the app's `app_version`.
pub fn manifest_version(manifest: &serde_json::Value) -> Option<String> {
    if let Some(tag) = manifest.get("announcement_tag").and_then(|t| t.as_str()) {
        return Some(tag.trim_start_matches('v').to_string());
    }
    manifest
        .get("releases")?
        .as_array()?
        .iter()
        .find(|r| r.get("app_name").and_then(|n| n.as_str()) == Some(APP))?
        .get("app_version")?
        .as_str()
        .map(str::to_string)
}

/// What `self update` should do, going from `current` to `latest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Install `latest`.
    Update {
        latest: String,
        /// A 0.x minor bump (or a major one): may break things, so the
        /// command says to read the changelog.
        breaking: bool,
    },
    /// `current` is already `latest` (or newer): nothing to do.
    UpToDate,
}

/// Decides between `current` and `latest`: only a strictly newer version
/// is installed, never an older or equal one. In 0.x every minor release
/// may break (semver), so `0.3 → 0.4` is marked breaking, as is any major
/// bump. A pre-release (`0.4.0-rc.1`) is refused: `self update` only
/// installs releases.
pub fn plan(current: &str, latest: &str) -> Result<Plan, String> {
    let latest = latest.trim().trim_start_matches('v');
    if latest.contains(['-', '+']) {
        return Err(format!(
            "the latest release `{latest}` is a pre-release or carries build metadata; \
             self update only installs releases"
        ));
    }
    let have = parse_version(current).ok_or_else(|| format!("bad version `{current}`"))?;
    let want = parse_version(latest)
        .ok_or_else(|| format!("the latest release has a bad version `{latest}`"))?;
    if want <= have {
        return Ok(Plan::UpToDate);
    }
    let breaking = want[0] != have[0] || (have[0] == 0 && want[1] != have[1]);
    Ok(Plan::Update {
        latest: format!("{}.{}.{}", want[0], want[1], want[2]),
        breaking,
    })
}

/// The SHA-256 (lowercase hex) that a checksum file gives for `file`.
/// Lines are `<hex>  <name>` or `<hex> *<name>`. A bare `<hex>` line (no
/// name) counts only when `allow_bare` (the archive's own `.sha256`, which
/// names one file), never in a list such as `sha256.sum`. A file listed
/// twice with different sums is an error, so is a sum that isn't 64 hex
/// digits.
pub fn checksum_for(text: &str, file: &str, allow_bare: bool) -> Result<String, String> {
    let mut found: Option<String> = None;
    let mut bare: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (hex, name) = match line.split_once(char::is_whitespace) {
            Some((hex, rest)) => (hex, Some(rest.trim().trim_start_matches('*'))),
            None => (line, None),
        };
        if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("`{line}` is not a SHA-256 checksum line"));
        }
        let hex = hex.to_ascii_lowercase();
        match name {
            Some(n) if n == file => {
                if found.as_ref().is_some_and(|f| *f != hex) {
                    return Err(format!("{file} is listed twice with different checksums"));
                }
                found = Some(hex);
            }
            Some(_) => {}
            None => bare.push(hex),
        }
    }
    match (found, bare.as_slice()) {
        (Some(hex), _) => Ok(hex),
        (None, [one]) if allow_bare => Ok(one.clone()),
        _ => Err(format!("no checksum for {file}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUM: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn only_newer_versions_update_and_0x_minors_break() {
        assert_eq!(plan("0.3.1", "0.3.1").unwrap(), Plan::UpToDate);
        assert_eq!(plan("0.4.0", "0.3.9").unwrap(), Plan::UpToDate);
        assert_eq!(
            plan("0.3.1", "0.3.2").unwrap(),
            Plan::Update {
                latest: "0.3.2".into(),
                breaking: false
            }
        );
        assert_eq!(
            plan("0.9.0", "0.10.0").unwrap(),
            Plan::Update {
                latest: "0.10.0".into(),
                breaking: true
            }
        );
        assert!(plan("0.1.0", "garbage").is_err());
        assert!(plan("0.1.0", "0.2.0-rc.1").is_err());
        assert!(plan("0.1.0", "v0.2.0+build").is_err());
    }

    #[test]
    fn checksums_are_read_per_file() {
        let a = archive_name("x86_64-unknown-linux-gnu");
        assert_eq!(a, "devlore-x86_64-unknown-linux-gnu.tar.xz");
        let other = SUM.replace('0', "f");
        let text = format!("{other}  devlore-other.tar.xz\n{SUM} *{a}\n");
        assert_eq!(checksum_for(&text, &a, false).unwrap(), SUM);
        assert_eq!(checksum_for(SUM, &a, true).unwrap(), SUM);
        // A bare sum in a list names no file: never taken for this one.
        assert!(checksum_for(SUM, &a, false).is_err());
        assert!(checksum_for(&format!("{other}  devlore-other.tar.xz\n"), &a, true).is_err());
        assert!(checksum_for("abc  x\n", "x", true).is_err());
        assert!(checksum_for(&format!("{SUM}  x\n{other}  x\n"), "x", true).is_err());
        assert!(checksum_for("", "x", true).is_err());
    }

    #[test]
    fn the_manifest_names_the_release() {
        let m = serde_json::json!({ "announcement_tag": "v0.4.0" });
        assert_eq!(manifest_version(&m).as_deref(), Some("0.4.0"));
        let m =
            serde_json::json!({ "releases": [{ "app_name": "devlore", "app_version": "0.5.1" }] });
        assert_eq!(manifest_version(&m).as_deref(), Some("0.5.1"));
        assert_eq!(manifest_version(&serde_json::json!({})), None);
    }
}
