//! The spec body hash (issue #8, AC6).

use devlore_core::hash::body_hash;

// [#8-AC6]
#[test]
fn bodies_in_the_same_group_hash_the_same_and_groups_differ() {
    let groups: [(&str, &[&str]); 3] = [
        ("A", &["a\nb", "a\r\nb\r\n", "a  \nb\t\n\n\n"]),
        ("B", &["a\n\nb"]),
        ("C", &["b\na"]),
    ];

    let mut seen: Vec<(&str, String)> = Vec::new();
    for (group, bodies) in groups {
        let hash = body_hash(bodies[0]);
        assert_eq!(hash.len(), 64);
        assert!(
            hash.chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "{hash} is not lowercase hex"
        );
        for body in bodies {
            assert_eq!(body_hash(body), hash, "group {group}, body {body:?}");
        }
        for (other, other_hash) in &seen {
            assert_ne!(&hash, other_hash, "groups {other} and {group} collide");
        }
        seen.push((group, hash));
    }
}

// [#8-AC6]
#[test]
#[ignore = "no dl-spec output available to pin a fixture"]
fn dl_spec_fixture_hashes_to_the_scripts_value() {
    // TODO(#8): when `dl-spec`'s bash hash script can be run, hash a real spec
    // body with it, commit that body as `tests/fixtures/hash/dl-spec-body.md`
    // and the printed hash below, then remove the `#[ignore]`. If they differ,
    // revisit `hash::FINAL_NEWLINE`.
    const FIXTURE_BODY: &str = "";
    const DL_SPEC_HASH: &str = "";
    assert!(
        !DL_SPEC_HASH.is_empty(),
        "no dl-spec fixture yet: see the TODO above"
    );
    assert_eq!(body_hash(FIXTURE_BODY), DL_SPEC_HASH);
}
