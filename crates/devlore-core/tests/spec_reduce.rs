//! `unit` tests for issue #10's spec reducer (AC15, AC16, and the Two
//! review rounds scenario), over `fixtures/spec/two-review-rounds.json`.

use std::collections::BTreeMap;

use devlore_core::event::{Event, EventKind};
use devlore_core::spec::approval::approval_line;
use devlore_core::spec::events::{
    Outcome, Payload, SpecApproval, SpecStart, SpecSubmit, request_hash,
};
use devlore_core::spec::reduce::{
    Comment, Permission, State, Trust, human_trust, permission_lookups, reduce,
};
use serde::Deserialize;

const TWO_REVIEW_ROUNDS: &str = include_str!("fixtures/spec/two-review-rounds.json");
const EXPORT_CAMPAIGN_REQUEST: &str = include_str!("fixtures/spec/export-campaign.request.md");

#[derive(Deserialize)]
struct Scenario {
    identities: BTreeMap<String, String>,
    hashes: BTreeMap<String, String>,
    comments: Vec<Comment>,
}

fn scenario() -> Scenario {
    serde_json::from_str(TWO_REVIEW_ROUNDS).unwrap()
}

/// The scenario's identities, with `david` holding write access.
fn trust(s: &Scenario) -> Trust {
    Trust::new(s.identities.values(), Some(&s.identities["agent"]))
        .with_permission("david", Permission::Write)
}

fn comment(id: u64, author: &str, body: String) -> Comment {
    Comment {
        id,
        author: author.into(),
        body,
        edited: false,
    }
}

fn event_comment(id: u64, author: &str, event: Event) -> Comment {
    comment(id, author, event.to_comment())
}

/// The scenario up to and including its second hand-off: awaiting approval
/// at H3.
fn awaiting_approval(s: &Scenario) -> Vec<Comment> {
    s.comments[..10].to_vec()
}

#[test]
fn two_review_rounds_step_by_step() {
    let s = scenario();
    let t = trust(&s);
    let (h1, h2, h3) = (&s.hashes["H1"], &s.hashes["H2"], &s.hashes["H3"]);
    let at = |n: usize, hash: &str| reduce(&s.comments[..n], &t, hash);

    let started = at(1, h1);
    assert_eq!(started.state, State::Draft);
    assert!(started.started);
    assert_eq!(
        started.request_hash.as_deref(),
        Some(request_hash(EXPORT_CAMPAIGN_REQUEST).as_str())
    );
    assert_eq!(
        started.request_text.as_deref(),
        Some(EXPORT_CAMPAIGN_REQUEST)
    );

    assert_eq!(at(2, h1).state, State::AiReview);
    assert!(!at(2, h1).ai_passed);

    let gaps = at(3, h1);
    assert_eq!(gaps.state, State::Draft);
    assert_eq!(gaps.last_review.as_ref().unwrap().gaps.len(), 3);
    assert_eq!(gaps.next_review_round, 2);

    let passed = at(5, h2);
    assert_eq!(passed.state, State::AiReview);
    assert!(passed.ai_passed);
    assert_eq!(passed.ai_pass.as_ref().unwrap().hash, *h2);
    // Edited after the pass: back to draft, the pass still on record.
    let edited = at(5, h3);
    assert_eq!(edited.state, State::Draft);
    assert!(!edited.ai_passed);
    assert_eq!(edited.ai_pass.as_ref().unwrap().hash, *h2);

    let handed_off = at(6, h2);
    assert_eq!(handed_off.state, State::AwaitingApproval);
    assert_eq!(handed_off.handoffs.len(), 1);
    assert_eq!(handed_off.next_handoff_round, 2);
    assert_eq!(handed_off.history().handoffs[0].acs.len(), 5);

    let changes = at(7, h2);
    assert_eq!(changes.state, State::Draft);
    let open: Vec<&str> = changes
        .open_change_requests()
        .iter()
        .map(|cr| cr.id.as_str())
        .collect();
    assert_eq!(open, ["C1", "C2"]);
    assert_eq!(changes.next_change_request, 3);

    let resubmitted = at(8, h3);
    assert_eq!(resubmitted.state, State::AiReview);
    assert!(resubmitted.open_change_requests().is_empty());
    let outcomes: Vec<Outcome> = resubmitted
        .change_requests
        .iter()
        .map(|cr| cr.outcome.as_ref().unwrap().0)
        .collect();
    assert_eq!(outcomes, [Outcome::Done, Outcome::Declined]);

    assert!(at(9, h3).ai_passed);
    assert_eq!(at(10, h3).state, State::AwaitingApproval);
    assert_eq!(at(10, h3).history().handoffs.len(), 2);

    let approved = at(11, h3);
    assert_eq!(approved.state, State::Approved);
    let approval = approved.approval.unwrap();
    assert_eq!(
        (
            approval.hash.as_str(),
            approval.by.as_str(),
            approval.via.as_deref()
        ),
        (h3.as_str(), "david", Some("chat"))
    );
    assert!(approved.ignored.is_empty());
    assert_eq!(State::Approved.label(), "devlore/spec:approved");
}

// [#10-AC15]
#[test]
fn editing_an_approved_body_makes_the_approval_stale() {
    let s = scenario();
    let t = trust(&s);
    let approved = reduce(&s.comments, &t, &s.hashes["H3"]);
    assert_eq!(approved.state, State::Approved);
    assert!(!approved.stale_approval);

    let edited = reduce(&s.comments, &t, &s.hashes["H1"]);
    assert_eq!(edited.state, State::Draft);
    assert!(edited.stale_approval);
    assert_eq!(edited.approval.unwrap().hash, s.hashes["H3"]);
}

// [#10-AC16]
#[test]
fn approval_line_counts_from_a_human_and_is_ignored_from_an_identity() {
    let s = scenario();
    let t = trust(&s);
    let h3 = &s.hashes["H3"];
    let line = approval_line(h3);

    let mut by_human = awaiting_approval(&s);
    by_human.push(comment(900, "david", format!("Looks right.\n\n{line}\n")));
    let state = reduce(&by_human, &t, h3);
    assert_eq!(state.state, State::Approved);
    let approval = state.approval.unwrap();
    assert_eq!(approval.by, "david");
    assert_eq!(approval.via.as_deref(), Some("forge"));
    assert!(state.ignored.is_empty());

    let mut by_reviewer = awaiting_approval(&s);
    by_reviewer.push(comment(901, "reviewer", format!("{line}\n")));
    let state = reduce(&by_reviewer, &t, h3);
    assert_eq!(state.state, State::AwaitingApproval);
    assert_eq!(state.approval, None);
    assert_eq!(state.ignored.len(), 1);
    let ignored = &state.ignored[0];
    assert_eq!(ignored.comment_id, 901);
    assert_eq!(ignored.author, "reviewer");
    assert_eq!(ignored.kind.as_deref(), Some("approval_line"));
    assert_eq!(
        ignored.reason,
        "approval line from identity account `reviewer`"
    );
}

/// Hand-off at H3, then a line for H2 (an older body): ignored as stale,
/// and the spec is still awaiting approval.
#[test]
fn approval_line_at_an_old_hash_is_ignored_as_stale() {
    let s = scenario();
    let t = trust(&s);
    let mut comments = awaiting_approval(&s);
    comments.push(comment(900, "david", approval_line(&s.hashes["H2"])));
    let state = reduce(&comments, &t, &s.hashes["H3"]);
    assert_eq!(state.state, State::AwaitingApproval);
    assert_eq!(state.approval, None);
    assert!(!state.stale_approval);
    assert_eq!(state.ignored[0].reason, "stale: not the handed-off hash");
}

/// (a) Handed off at H3, the body edited to X, then the line for X: not
/// approved, since nobody handed X off. The same for a chat approval.
#[test]
fn an_approval_of_a_body_that_was_not_handed_off_is_ignored() {
    let s = scenario();
    let t = trust(&s);
    let x = "ab".repeat(32);
    let mut by_line = awaiting_approval(&s);
    by_line.push(comment(901, "david", approval_line(&x)));
    let mut by_chat = awaiting_approval(&s);
    let event = SpecApproval {
        hash: x.clone(),
        by: "david".into(),
        via: Some("chat".into()),
    }
    .to_event("ev_x", "");
    by_chat.push(event_comment(902, "agent", event));
    for comments in [by_line, by_chat] {
        let state = reduce(&comments, &t, &x);
        assert_eq!(state.approval, None);
        assert_ne!(state.state, State::Approved);
        assert_eq!(state.ignored[0].reason, "stale: not the handed-off hash");
    }
}

/// (b) A stale H2 line, then the right H3 line: the H3 line approves.
#[test]
fn a_stale_line_does_not_shadow_the_right_one() {
    let s = scenario();
    let t = trust(&s);
    let h3 = &s.hashes["H3"];
    let mut comments = awaiting_approval(&s);
    comments.push(comment(903, "david", approval_line(&s.hashes["H2"])));
    comments.push(comment(904, "david", approval_line(h3)));
    let state = reduce(&comments, &t, h3);
    assert_eq!(state.state, State::Approved);
    assert!(!state.stale_approval);
    assert_eq!(state.approval.unwrap().hash, h3[..12]);
    assert_eq!(state.ignored.len(), 1);
    assert_eq!(state.ignored[0].comment_id, 903);
}

#[test]
fn approval_events_follow_the_trust_rules() {
    let s = scenario();
    let t = trust(&s);
    let h3 = &s.hashes["H3"];
    let approval = |via: Option<&str>| SpecApproval {
        hash: h3.clone(),
        by: "david".into(),
        via: via.map(str::to_string),
    };
    let run = |author: &str, via: Option<&str>| {
        let mut comments = awaiting_approval(&s);
        comments.push(event_comment(
            900,
            author,
            approval(via).to_event("ev_x", "approved\n"),
        ));
        reduce(&comments, &t, h3)
    };

    assert_eq!(run("agent", Some("chat")).state, State::Approved);
    assert_eq!(run("david", None).state, State::Approved);
    for (author, via, reason) in [
        (
            "agent",
            None,
            "approval from agent identity `agent` without \"via\":\"chat\"",
        ),
        (
            "reviewer",
            Some("chat"),
            "human event from identity account `reviewer`",
        ),
    ] {
        let state = run(author, via);
        assert_eq!(state.state, State::AwaitingApproval, "{author}");
        assert_eq!(state.ignored.len(), 1);
        assert_eq!(state.ignored[0].reason, reason);
    }
}

#[test]
fn human_trust_needs_a_non_identity_account_with_write_access() {
    let t = Trust::new(["Agent", "reviewer"], Some("agent"))
        .with_permission("David", Permission::Write)
        .with_permission("boss", Permission::Admin)
        .with_permission("reader", Permission::Read)
        .with_permission("stranger", Permission::None)
        .with_permission("reviewer", Permission::Admin);
    assert_eq!(human_trust("david", &t), Ok(()));
    assert_eq!(human_trust("boss", &t), Ok(()));
    for (login, why) in [
        ("agent", "identity account `agent`"),
        ("AGENT", "identity account `AGENT`"),
        ("reviewer", "identity account `reviewer`"),
        ("reader", "`reader`: no write access"),
        ("stranger", "`stranger`: no write access"),
        ("nobody", "`nobody`: permission lookup failed"),
    ] {
        assert_eq!(human_trust(login, &t), Err(why.to_string()), "{login}");
    }
    let t = t.with_permission("flaky", Permission::Unknown);
    assert_eq!(
        human_trust("flaky", &t),
        Err("`flaky`: permission lookup failed".to_string())
    );
}

#[test]
fn outsider_without_write_access_cannot_approve_with_the_line() {
    let s = scenario();
    let h3 = &s.hashes["H3"];
    let mut comments = awaiting_approval(&s);
    comments.push(comment(902, "outsider", approval_line(h3)));
    let t = trust(&s).with_permission("outsider", Permission::Read);
    assert_eq!(
        permission_lookups(&comments, &t)
            .into_iter()
            .collect::<Vec<_>>(),
        ["outsider"]
    );
    let state = reduce(&comments, &t, h3);
    assert_eq!(state.state, State::AwaitingApproval);
    assert_eq!(state.approval, None);
    assert_eq!(state.ignored.len(), 1);
    assert_eq!(state.ignored[0].comment_id, 902);
    assert_eq!(
        state.ignored[0].reason,
        "approval line from `outsider`: no write access"
    );

    // Without a permission fact at all, the lookup counts as failed.
    let state = reduce(&comments, &trust(&s), h3);
    assert_eq!(
        state.ignored[0].reason,
        "approval line from `outsider`: permission lookup failed"
    );
}

#[test]
fn permission_lookups_list_only_non_identity_approvers() {
    let s = scenario();
    let t = trust(&s);
    let mut comments = s.comments.clone();
    comments.push(comment(903, "reviewer", approval_line(&s.hashes["H3"])));
    comments.push(comment(904, "Carol", approval_line(&s.hashes["H3"])));
    comments.push(comment(905, "dave", "just a comment".into()));
    assert_eq!(
        permission_lookups(&comments, &t)
            .into_iter()
            .collect::<Vec<_>>(),
        ["carol"]
    );
}

#[test]
fn agent_events_from_humans_and_edited_events_are_ignored() {
    let s = scenario();
    let t = trust(&s);
    let start = SpecStart {
        request_hash: "abc".into(),
    };
    let mut forged = s.comments[..1].to_vec();
    forged.push(event_comment(
        900,
        "mallory",
        Event {
            kind: EventKind::SpecSubmit,
            ..start.to_event("ev_y", "")
        },
    ));
    let mut edited = s.comments[1].clone();
    edited.edited = true;
    forged.push(edited);
    let state = reduce(&forged, &t, &s.hashes["H1"]);
    assert_eq!(state.state, State::Draft);
    let reasons: Vec<&str> = state.ignored.iter().map(|i| i.reason.as_str()).collect();
    assert_eq!(
        reasons,
        [
            "agent event from `mallory`, which is not a devlore identity",
            "edited after posting",
        ]
    );
}

#[test]
fn malformed_spec_events_are_reported() {
    let s = scenario();
    let t = trust(&s);
    let mut comments = s.comments[..1].to_vec();
    comments.push(comment(
        900,
        "agent",
        "<!-- devlore:v1 {\"id\":\"ev_z\",\"kind\":\"spec_submit\"} -->\n".into(),
    ));
    comments.push(comment(901, "agent", "<!-- devlore:v1 {oops} -->\n".into()));
    let state = reduce(&comments, &t, &s.hashes["H1"]);
    assert_eq!(state.state, State::Draft);
    assert_eq!(state.ignored.len(), 2);
    assert!(
        state.ignored[0]
            .reason
            .starts_with("malformed: missing field `hash`")
    );
    assert_eq!(state.ignored[1].reason, "malformed");
}

#[test]
fn change_request_numbers_continue_across_rounds() {
    let s = scenario();
    let t = trust(&s);
    let mut comments = s.comments.clone();
    let event = devlore_core::spec::events::ChangeRequests {
        requests: vec![devlore_core::spec::events::ChangeRequest {
            id: "C3".into(),
            text: "Name the zip after the campaign".into(),
        }],
    }
    .to_event("ev_c3", "");
    comments.push(event_comment(950, "agent", event));
    let state = reduce(&comments, &t, &s.hashes["H3"]);
    assert_eq!(state.state, State::Draft);
    assert_eq!(state.approval, None);
    assert_eq!(state.next_change_request, 4);
    let open: Vec<&str> = state
        .open_change_requests()
        .iter()
        .map(|cr| cr.id.as_str())
        .collect();
    assert_eq!(open, ["C3"]);
}

/// The approval line, from a human with write access, on a spec that
/// isn't awaiting approval: ignored as "not awaiting approval".
#[test]
fn approval_line_counts_only_while_awaiting_approval() {
    let s = scenario();
    let t = trust(&s);
    let line = |hash: &str| comment(990, "david", approval_line(hash));
    let cases: [(&str, Vec<Comment>, &str); 3] = [
        // Draft: started, written, never handed off.
        ("draft", s.comments[..1].to_vec(), &s.hashes["H1"]),
        // An open change request after the first hand-off.
        (
            "open change request",
            s.comments[..7].to_vec(),
            &s.hashes["H2"],
        ),
        // Never started at all.
        ("never started", Vec::new(), &s.hashes["H1"]),
    ];
    for (name, mut comments, hash) in cases {
        comments.push(line(hash));
        let state = reduce(&comments, &t, hash);
        assert_eq!(state.state, State::Draft, "{name}");
        assert_eq!(state.approval, None, "{name}");
        let ignored = state.ignored.last().expect(name);
        assert_eq!(ignored.kind.as_deref(), Some("approval_line"), "{name}");
        assert_eq!(
            ignored.reason, "not awaiting approval (the spec was draft)",
            "{name}"
        );
    }
}

#[test]
fn approval_event_counts_only_while_awaiting_approval() {
    let s = scenario();
    let t = trust(&s);
    let h2 = &s.hashes["H2"];
    let mut comments = s.comments[..7].to_vec(); // C1 and C2 open
    let event = SpecApproval {
        hash: h2.clone(),
        by: "david".into(),
        via: Some("chat".into()),
    }
    .to_event("ev_early", "");
    comments.push(event_comment(991, "agent", event));
    let state = reduce(&comments, &t, h2);
    assert_eq!(state.state, State::Draft);
    assert_eq!(state.approval, None);
    assert!(state.ignored[0].reason.starts_with("not awaiting approval"));
}

#[test]
fn a_forge_approval_event_must_be_by_its_author() {
    let s = scenario();
    let t = trust(&s).with_permission("carol", Permission::Write);
    let h3 = &s.hashes["H3"];
    let mut comments = awaiting_approval(&s);
    let event = SpecApproval {
        hash: h3.clone(),
        by: "david".into(),
        via: None,
    }
    .to_event("ev_carol", "");
    comments.push(event_comment(992, "carol", event));
    let state = reduce(&comments, &t, h3);
    assert_eq!(state.state, State::AwaitingApproval);
    assert_eq!(
        state.ignored[0].reason,
        "approval by `david` posted from `carol`: only the approver may post it"
    );
}

#[test]
fn a_submit_at_the_approved_hash_does_not_clear_the_approval() {
    let s = scenario();
    let t = trust(&s);
    let h3 = &s.hashes["H3"];
    let submit = |hash: &str| SpecSubmit {
        hash: hash.to_string(),
        changes: Vec::new(),
    };

    let mut comments = s.comments.clone(); // approved at H3
    comments.push(event_comment(993, "agent", submit(h3).to_event("ev_s", "")));
    let state = reduce(&comments, &t, h3);
    assert_eq!(state.state, State::Approved);
    assert_eq!(state.approval.as_ref().unwrap().hash, *h3);
    assert_eq!(
        state.ignored[0].reason,
        "submitted while approved at the same hash: only a draft can be submitted"
    );

    // Edited after approval (stale, so a draft), a submit at the new hash
    // counts.
    let h4 = "aa".repeat(32);
    let mut comments = s.comments.clone();
    comments.push(event_comment(
        994,
        "agent",
        submit(&h4).to_event("ev_s", ""),
    ));
    let state = reduce(&comments, &t, &h4);
    assert_eq!(state.state, State::AiReview);
    assert_eq!(state.approval, None);
    assert!(state.ignored.is_empty());
}

fn review_event(hash: &str, round: u32, gaps: bool) -> Event {
    use devlore_core::spec::events::{Gap, GapCategory, SpecReview, Verdict};
    SpecReview {
        hash: hash.to_string(),
        round,
        verdict: if gaps { Verdict::Gaps } else { Verdict::Passed },
        gaps: if gaps {
            vec![Gap {
                category: GapCategory::Human,
                text: "Late question.".into(),
            }]
        } else {
            Vec::new()
        },
        agent: None,
    }
    .to_event(format!("ev_r{round}"), "")
}

#[test]
fn gaps_after_the_handoff_are_ignored() {
    let s = scenario();
    let t = trust(&s);
    let h3 = &s.hashes["H3"];
    let mut comments = awaiting_approval(&s);
    comments.push(event_comment(960, "reviewer", review_event(h3, 4, true)));
    let state = reduce(&comments, &t, h3);
    assert_eq!(state.state, State::AwaitingApproval);
    assert_eq!(state.ignored[0].reason, "stale: not the submitted hash");
    assert_eq!(state.next_review_round, 5, "the round is used up");
}

#[test]
fn a_late_pass_at_an_older_hash_does_not_replace_the_newer_one() {
    let s = scenario();
    let t = trust(&s);
    let (h1, h2) = (&s.hashes["H1"], &s.hashes["H2"]);
    // Up to the pass at H2 (round 2), then a late pass for H1.
    let mut comments = s.comments[..5].to_vec();
    comments.push(event_comment(961, "reviewer", review_event(h1, 3, false)));
    let state = reduce(&comments, &t, h2);
    assert_eq!(state.ai_pass.as_ref().unwrap().hash, *h2);
    assert!(state.ai_passed);
    assert_eq!(state.ignored[0].reason, "stale: not the submitted hash");
    assert_eq!(state.next_review_round, 4);
}
