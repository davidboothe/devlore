//! The forge contract suite against `FakeForge`, in every `cargo test`
//! (issue #9, AC1–AC11). The Gitea and GitHub backends run the same
//! functions from `devlore_forge::contract` with their own fixtures, gated
//! on `DEVLORE_LIVE_GITEA=1` / `DEVLORE_LIVE_GITHUB=1`.
//!
//! AC10 runs twice: against a Gitea-like fake (native review states) and a
//! GitHub-like one (`COMMENT` reviews).

use devlore_forge::Capabilities;
use devlore_forge::contract::{self, FakeFixture};

fn fx() -> FakeFixture {
    FakeFixture::new()
}

// [#9-AC1]
#[test]
fn fake_ac1_issue_round_trip() {
    contract::ac1_issue_round_trip(&fx());
}

// [#9-AC2]
#[test]
fn fake_ac2_comments_with_authors_and_edits() {
    contract::ac2_comments_with_authors_and_edits(&fx());
}

// [#9-AC3]
#[test]
fn fake_ac3_comment_create_is_idempotent() {
    contract::ac3_comment_create_is_idempotent(&fx());
}

// [#9-AC4]
#[test]
fn fake_ac4_labels() {
    contract::ac4_labels(&fx());
}

// [#9-AC5]
#[test]
fn fake_ac5_comments_paginate() {
    contract::ac5_comments_paginate(&fx());
}

// [#9-AC6]
#[test]
fn fake_ac6_blockers() {
    contract::ac6_blockers(&fx());
}

// [#9-AC7]
#[test]
fn fake_ac7_children() {
    contract::ac7_children(&fx());
}

// [#9-AC8]
#[test]
fn fake_ac8_pr_create_and_get() {
    contract::ac8_pr_create_and_get(&fx());
}

// [#9-AC9]
#[test]
fn fake_ac9_merge_checks_the_head() {
    contract::ac9_merge_checks_the_head(&fx());
}

// [#9-AC10]
#[test]
fn fake_ac10_review_with_inline_comments() {
    contract::ac10_review_with_inline_comments(&fx());
}

// [#9-AC11]
#[test]
fn fake_ac11_statuses() {
    contract::ac11_statuses(&fx());
}

// [#9-AC10]
#[test]
fn fake_github_like_ac10_review_is_a_comment_review() {
    let fx = FakeFixture::with_capabilities(Capabilities {
        native_review_state: false,
        native_sub_issues: true,
    });
    contract::ac10_review_with_inline_comments(&fx);
}

#[test]
fn fake_file_get_reads_one_branch() {
    contract::file_get_reads_one_branch(&fx());
}

#[test]
fn fake_own_permission_allows_writes() {
    contract::own_permission_allows_writes(&fx());
}

#[test]
fn fake_ac3_hits_every_armed_fault() {
    let fx = fx();
    contract::ac3_comment_create_is_idempotent(&fx);
    assert_eq!(fx.hub.pending_faults(), 0, "every armed fault was hit");
}

// [#13-AC8]
#[test]
fn fake_orphan_branch_shares_no_history() {
    contract::orphan_branch_shares_no_history(&fx());
}

#[test]
fn fake_branch_create_from_base() {
    contract::branch_create_from_base(&fx());
}

#[test]
fn fake_file_put_creates_and_replaces() {
    contract::file_put_creates_and_replaces(&fx());
}

#[test]
fn fake_protection_round_trips() {
    contract::protection_round_trips(&fx());
}

#[test]
fn fake_labels_read_back() {
    contract::labels_read_back(&fx());
}

#[test]
fn fake_pr_list_files_and_milestones() {
    contract::pr_list_files_and_milestones(&fx());
}

#[test]
fn fake_branch_merge_keeps_a_branch_up_to_date() {
    contract::branch_merge_keeps_a_branch_up_to_date(&fx());
}

#[test]
fn fake_file_create_never_replaces() {
    contract::file_create_never_replaces(&fx());
}
