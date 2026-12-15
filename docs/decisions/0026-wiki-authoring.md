# 0026. Wiki pages are written in the wiki; the config reference is generated

- Status: Accepted
- Date: 2026-12-15

## Context

The wiki is the user manual ([0017](0017-docs-in-repo-adrs-wiki-for-users.md)). Most pages are prose that's easiest to edit in place, but the configuration reference must match the config schema exactly.

## Decision

Wiki pages are written directly in the wiki. The configuration reference page is generated from the JSON Schema and pushed to the wiki by the release workflow.

## Consequences

- The config reference can never drift from the binary's schema.
- Hand-written pages aren't reviewed in PRs.
