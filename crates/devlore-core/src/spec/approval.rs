//! The approval line: how a human approves a spec by posting a comment on
//! the forge from their own account (spec.md, "Spec lifecycle"; issue #10,
//! AC16).
//!
//! This module is the only place the line's text lives. The hand-off
//! comment renders it with [`approval_line`], and the reducer reads it with
//! [`parse_approval_line`]. Who may post it is the reducer's trust rule
//! ([`human_trust`](super::reduce::human_trust)).

/// The approval line. `<hash>` stands for the first [`APPROVAL_HASH_LEN`]
/// lowercase hex digits of the body hash (decided by the owner in #10).
pub const APPROVAL_LINE: &str = "devlore: approved at <hash>";

/// How many hex digits of the body hash the approval line carries.
pub const APPROVAL_HASH_LEN: usize = 12;

/// The approval line for a body hash, exactly as the hand-off comment shows
/// it: the hash's first [`APPROVAL_HASH_LEN`] digits, lowercased.
pub fn approval_line(hash: &str) -> String {
    let prefix: String = hash
        .chars()
        .take(APPROVAL_HASH_LEN)
        .collect::<String>()
        .to_ascii_lowercase();
    APPROVAL_LINE.replace("<hash>", &prefix)
}

/// Finds the approval line in a comment and returns the hash prefix it
/// gives. The line must stand on its own line (surrounding whitespace is
/// trimmed), start with the case-sensitive text before `<hash>`, and carry
/// exactly [`APPROVAL_HASH_LEN`] lowercase hex digits. The first match wins.
pub fn parse_approval_line(comment_body: &str) -> Option<String> {
    let (before, after) = APPROVAL_LINE
        .split_once("<hash>")
        .expect("APPROVAL_LINE has a <hash> placeholder");
    comment_body.lines().find_map(|line| {
        let hex = line.trim().strip_prefix(before)?.strip_suffix(after)?;
        let valid = hex.len() == APPROVAL_HASH_LEN
            && hex
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
        valid.then(|| hex.to_string())
    })
}

/// Whether an approval pinned to `pinned` (a full body hash, or the
/// approval line's prefix) holds for the current body hash.
pub fn pins(pinned: &str, current: &str) -> bool {
    pinned.len() >= APPROVAL_HASH_LEN && current.starts_with(pinned)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "9c41e07b2f6d0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293";

    #[test]
    fn rendered_line_is_the_owners_text() {
        assert_eq!(approval_line(HASH), "devlore: approved at 9c41e07b2f6d");
        assert_eq!(
            approval_line(&HASH.to_ascii_uppercase()),
            "devlore: approved at 9c41e07b2f6d"
        );
    }

    #[test]
    fn rendered_line_parses_back_to_its_prefix() {
        let prefix = parse_approval_line(&approval_line(HASH)).unwrap();
        assert_eq!(prefix, &HASH[..12]);
        assert!(pins(&prefix, HASH));
    }

    #[test]
    fn line_is_found_on_its_own_line_among_other_text() {
        let comment = format!("Looks good to me.\n\n   {}  \nThanks!", approval_line(HASH));
        assert_eq!(parse_approval_line(&comment).as_deref(), Some(&HASH[..12]));
    }

    #[test]
    fn exactly_twelve_lowercase_hex_digits() {
        for hex in [
            "9c41e07b2f6",
            "9c41e07b2f6d0",
            "9C41E07B2F6D",
            "9c41e07b2f6g",
            "",
            HASH,
        ] {
            let line = format!("devlore: approved at {hex}");
            assert_eq!(parse_approval_line(&line), None, "{line:?}");
        }
    }

    #[test]
    fn prefix_text_is_case_sensitive_and_must_stand_alone() {
        let line = approval_line(HASH);
        for comment in [
            line.replace("devlore", "Devlore"),
            line.replace("approved", "Approved"),
            format!("I'd say {line}"),
            format!("{line}, mostly"),
            "approved".to_string(),
        ] {
            assert_eq!(parse_approval_line(&comment), None, "{comment:?}");
        }
    }

    #[test]
    fn prefix_pins_only_the_hash_it_starts() {
        assert!(pins(HASH, HASH));
        assert!(pins(&HASH[..12], HASH));
        assert!(!pins(&HASH[..11], HASH));
        assert!(!pins("000000000000", HASH));
    }
}
