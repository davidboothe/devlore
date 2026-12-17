//! The spec body hash (spec.md, "The hash"): sha256 of the body with line
//! endings normalized to LF, trailing whitespace stripped from each line and
//! trailing blank lines dropped, printed as lowercase hex.

use sha2::{Digest, Sha256};

/// Whether normalized, non-empty text ends with one `\n`.
///
/// **Pending a decision (issue #8, "Needs decision: the final newline").**
/// spec.md doesn't say. The recommendation is to match `dl-spec`'s bash
/// implementation byte for byte, so specs migrated from content-planner hash
/// the same, and to pin that with a fixture produced by the script. Until the
/// fixture exists this defaults to `true`. Flipping it is a one-line change:
/// the normalizer reads only this constant, and the normalizer's tests derive
/// their expected values from it.
pub const FINAL_NEWLINE: bool = true;

/// Characters stripped from the end of each line: POSIX `[[:space:]]` in the
/// C locale, less the line endings already normalized away. Unicode spaces
/// such as U+00A0 are kept.
const TRAILING_WHITESPACE: &[char] = &[' ', '\t', '\x0B', '\x0C'];

/// Normalizes a body for hashing.
///
/// 1. CRLF and lone CR become LF.
/// 2. Trailing whitespace is stripped from every line.
/// 3. Trailing blank lines are dropped (leading blank lines are kept).
/// 4. The lines are joined with `\n`, followed by one final `\n` if
///    [`FINAL_NEWLINE`] is set.
///
/// A body that is empty or only whitespace normalizes to the empty string
/// whatever [`FINAL_NEWLINE`] says: there is no last line to end.
pub fn normalize(body: &str) -> String {
    let unified = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = unified
        .split('\n')
        .map(|line| line.trim_end_matches(TRAILING_WHITESPACE))
        .collect();
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return String::new();
    }
    let mut text = lines.join("\n");
    if FINAL_NEWLINE {
        text.push('\n');
    }
    text
}

/// The body hash: sha256 of [`normalize`]d text, as 64 lowercase hex digits.
pub fn body_hash(body: &str) -> String {
    let digest = Sha256::digest(normalize(body).as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expected normalized text for `lines` (already joined with `\n`),
    /// following [`FINAL_NEWLINE`].
    fn expected(lines: &str) -> String {
        if FINAL_NEWLINE {
            format!("{lines}\n")
        } else {
            lines.to_string()
        }
    }

    // [#8-AC6]
    #[test]
    fn line_endings_become_lf() {
        assert_eq!(normalize("a\r\nb\rc\nd"), expected("a\nb\nc\nd"));
        assert_eq!(normalize("a\r\r\nb"), expected("a\n\nb"));
    }

    // [#8-AC6]
    #[test]
    fn trailing_whitespace_is_stripped_per_line() {
        assert_eq!(normalize("a  \nb\t\n c \x0B\x0C"), expected("a\nb\n c"));
        assert_eq!(normalize("a\u{a0}"), expected("a\u{a0}"));
    }

    // [#8-AC6]
    #[test]
    fn trailing_blank_lines_are_dropped_and_leading_kept() {
        assert_eq!(normalize("\n\na\n\n \n\t\r\n"), expected("\n\na"));
        assert_eq!(normalize("a\n\n\nb\n\n"), expected("a\n\n\nb"));
    }

    // [#8-AC6]
    #[test]
    fn final_newline_follows_the_switch() {
        assert_eq!(normalize("a"), expected("a"));
        assert_eq!(normalize("a\n"), expected("a"));
        assert_eq!(normalize("a").ends_with('\n'), FINAL_NEWLINE);
    }

    // [#8-AC6]
    #[test]
    fn empty_and_blank_bodies_normalize_to_nothing() {
        for body in ["", "\n", "  \r\n\t\n", "\r"] {
            assert_eq!(normalize(body), "", "{body:?}");
        }
    }

    // [#8-AC6]
    #[test]
    fn hash_is_sha256_of_the_normalized_text_in_lowercase_hex() {
        // sha256("") and sha256("a\n") / sha256("a"), whichever the switch picks.
        assert_eq!(
            body_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let a = if FINAL_NEWLINE {
            "87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7"
        } else {
            "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb"
        };
        assert_eq!(body_hash("a  \r\n\n"), a);
    }
}
