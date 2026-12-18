//! Reading one file from a branch: the request path both forges' contents
//! APIs take, and decoding their answer ([`Forge::file_get`](crate::Forge::file_get)).
//!
//! GitHub and Gitea answer `GET /repos/{o}/{r}/contents/{path}?ref={branch}`
//! the same way for a file: `{"type": "file", "encoding": "base64",
//! "content": "…"}`, the base64 wrapped at 60 or 76 columns. A directory is
//! a JSON array; a symlink or submodule has another `type`.

use base64::Engine;
use serde::Deserialize;
use serde_json::Value;

use crate::error::{ForgeError, Result};

/// `/contents/{path}?ref={branch}`, each path segment and the branch
/// percent-encoded with `enc`. A path that is empty, absolute, or has an
/// empty, `.` or `..` segment is [`ForgeError::Invalid`]: devlore reads
/// files it names itself, never one a caller could aim outside the repo.
pub(crate) fn request_path(branch: &str, path: &str, enc: fn(&str) -> String) -> Result<String> {
    if branch.is_empty() {
        return Err(ForgeError::invalid("file_get needs a branch"));
    }
    let segments: Vec<&str> = path.split('/').collect();
    if path.is_empty()
        || segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
    {
        return Err(ForgeError::invalid(format!(
            "`{path}` is not a relative file path in the repository"
        )));
    }
    let encoded: Vec<String> = segments.into_iter().map(enc).collect();
    Ok(format!(
        "/contents/{}?ref={}",
        encoded.join("/"),
        enc(branch)
    ))
}

#[derive(Debug, Deserialize)]
struct RawContents {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    encoding: Option<String>,
    #[serde(default)]
    content: Option<String>,
}

/// The text of a contents API answer for `path`. Not a file (a directory,
/// a symlink, a submodule) is [`ForgeError::Invalid`]; content the forge
/// leaves out (GitHub, over 1 MB) is [`ForgeError::Unsupported`]; bytes
/// that aren't UTF-8 are [`ForgeError::Decode`].
pub(crate) fn decode(path: &str, value: Value) -> Result<String> {
    if value.is_array() {
        return Err(ForgeError::invalid(format!(
            "`{path}` is a directory, not a file"
        )));
    }
    let raw: RawContents = serde_json::from_value(value)
        .map_err(|e| ForgeError::decode(format!("contents of `{path}`: {e}")))?;
    if raw.kind != "file" {
        return Err(ForgeError::invalid(format!(
            "`{path}` is a {}, not a file",
            raw.kind
        )));
    }
    let content = match (raw.encoding.as_deref(), raw.content) {
        (Some("base64"), Some(content)) => content,
        (encoding, _) => {
            return Err(ForgeError::Unsupported {
                what: format!(
                    "reading `{path}`: the forge sent no inline content (encoding {}); \
                     the file is probably too large",
                    encoding.unwrap_or("missing")
                ),
            });
        }
    };
    let compact: String = content.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact.as_bytes())
        .map_err(|e| ForgeError::decode(format!("contents of `{path}`: bad base64: {e}")))?;
    String::from_utf8(bytes).map_err(|_| ForgeError::decode(format!("`{path}` is not UTF-8 text")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn enc(s: &str) -> String {
        s.replace(':', "%3A")
    }

    #[test]
    fn request_path_encodes_each_segment_and_the_branch() {
        assert_eq!(
            request_path("milestone/v1", ".devlore/config.yaml", |s| s
                .replace('/', "%2F"))
            .unwrap(),
            "/contents/.devlore/config.yaml?ref=milestone%2Fv1"
        );
        assert_eq!(
            request_path("main", "a:b/c", enc).unwrap(),
            "/contents/a%3Ab/c?ref=main"
        );
    }

    #[test]
    fn request_path_refuses_paths_outside_the_repo() {
        for bad in ["", "/etc/passwd", "a//b", "../x", "a/./b", "a/"] {
            assert!(
                matches!(
                    request_path("main", bad, enc),
                    Err(ForgeError::Invalid { .. })
                ),
                "{bad:?}"
            );
        }
        assert!(request_path("", "a", enc).is_err());
    }

    #[test]
    fn decode_reads_wrapped_base64() {
        let value = json!({ "type": "file", "encoding": "base64",
            "content": "bWVyZ2U6\nCiAgcnVsZXM6IFtdCg==\n" });
        assert_eq!(decode("c.yaml", value).unwrap(), "merge:\n  rules: []\n");
    }

    #[test]
    fn decode_refuses_directories_other_types_and_missing_content() {
        assert!(matches!(
            decode("d", json!([])),
            Err(ForgeError::Invalid { .. })
        ));
        assert!(matches!(
            decode("l", json!({ "type": "symlink", "target": "x" })),
            Err(ForgeError::Invalid { .. })
        ));
        assert!(matches!(
            decode(
                "big",
                json!({ "type": "file", "encoding": "none", "content": "" })
            ),
            Err(ForgeError::Unsupported { .. })
        ));
        assert!(matches!(
            decode(
                "bin",
                json!({ "type": "file", "encoding": "base64", "content": "/w==" })
            ),
            Err(ForgeError::Decode { .. })
        ));
    }
}
