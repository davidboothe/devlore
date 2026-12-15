# 0003. The issue body is the only copy of a spec

- Status: Accepted
- Date: 2026-12-14

## Context

A spec could live as a file in the repo, in the issue, or both. Two copies drift, and reviewers would need to know which one is authoritative.

## Decision

The spec is the issue body and nothing else. Mockup images live on the assets branch ([0010](0010-assets-branch.md)) and are linked from the body.

## Consequences

- Humans review the spec where they already work, and the forge's edit history is its history.
- Approval can be pinned to a hash of the body.
- Specs aren't versioned alongside the code that implements them; the approval hash and the PR's reference to it link the two.
