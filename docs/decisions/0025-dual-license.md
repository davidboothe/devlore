# 0025. devlore is dual-licensed MIT OR Apache-2.0

- Status: Accepted
- Date: 2026-12-15

## Context

The repo is public. Without a licence, nobody else may legally use it. MIT is short and widely understood but silent on patents; Apache-2.0 adds an explicit patent grant and patent retaliation, but is longer and isn't GPLv2-compatible.

## Decision

devlore is licensed under MIT OR Apache-2.0, at the user's option (`LICENSE-MIT`, `LICENSE-APACHE`), as is the Rust ecosystem's convention. Contributions are accepted under the same terms.

## Consequences

- Each user picks the licence that suits them.
- Every crate declares `license = "MIT OR Apache-2.0"`.
