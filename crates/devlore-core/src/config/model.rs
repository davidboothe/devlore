//! Every config key devlore knows: the single source of truth.
//!
//! Each declaration below emits the typed struct (what the rest of devlore
//! reads), the [`Shape`](super::schema::Shape) the strict validator checks
//! every layer against, and through it the JSON Schema printed by
//! `devlore config schema`. Add or change a key here and all three follow.
//!
//! Scopes follow docs/design/config.md and ADR 0019: `[shared]` keys are team
//! policy and may only be set in the built-in defaults, presets and the
//! project file; `[personal]` keys may be set in any layer. A field without a
//! scope inherits its parent's.

use std::collections::BTreeMap;

use crate::{config_enum, config_object, config_union};

config_object! {
    /// The resolved config: what devlore uses after merging every layer.
    pub struct Config {
        /// Config schema version. Currently `1`.
        [shared] version: ConfigVersion,
        /// Preset to build on: a bundled preset's name (`base`) or a path relative to this file (`./presets/studio.yaml`).
        [shared] extends: String,
        /// Required devlore version range, e.g. `>=0.4`.
        [shared] devlore: String,
        /// About the project.
        [shared] project: Project,
        /// The forge the project lives on.
        [shared] forge: Forge,
        /// Logical actors and the forge accounts they act as.
        [shared] identities: BTreeMap<String, Identity>,
        /// Workflow toggles.
        [shared] workflow: Workflow,
        /// Spec rules: AI review, AC levels, lint and spec types.
        [shared] spec: Spec,
        /// Merge policy.
        [shared] merge: Merge,
        /// Milestone runner settings.
        [shared] milestone: Milestone,
        /// Branch name prefixes.
        [shared] branches: Branches,
        /// Label colors and descriptions, by label name.
        [shared] labels: BTreeMap<String, Label>,
        /// The assets branch.
        [shared] assets: Assets,
        /// Named project commands: `install`, `verify`, `verify_ui`, `dev`, ...
        [shared] commands: BTreeMap<String, String>,
        /// Docs agents read.
        [shared] docs: Docs,
        /// Per role: which agent plays it and how it's started (personal), and the role extension (shared).
        [personal] roles: BTreeMap<String, Role>,
        /// Where devlore starts agents.
        [personal] launcher: Launcher,
        /// How a human sees progress.
        [personal] presence: Presence,
        /// Known agents, by id.
        [personal] agents: BTreeMap<String, Agent>,
        /// Orca settings, used only when the launcher or presence is `orca`.
        [personal] orca: Orca,
        /// Per-issue port formulas, e.g. `app: "4000+n"`.
        [personal] ports: BTreeMap<String, Port>,
        /// Local paths.
        [personal] paths: Paths,
        /// Docker settings.
        [shared] docker: Docker,
        /// Token sources per identity (never the token itself).
        [personal] auth: BTreeMap<String, AuthSource>,
        /// You, the human: your own forge login and where your token comes from. Not an identity: agents never act as the human.
        [personal] human: Human,
    }
}

/// The config schema version this binary reads.
pub const CONFIG_VERSION: i64 = 1;

/// `version`: always [`CONFIG_VERSION`]; any other value is an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigVersion;

impl serde::Serialize for ConfigVersion {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i64(CONFIG_VERSION)
    }
}

impl<'de> serde::Deserialize<'de> for ConfigVersion {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = <i64 as serde::Deserialize>::deserialize(d)?;
        if v == CONFIG_VERSION {
            Ok(ConfigVersion)
        } else {
            Err(serde::de::Error::custom(format!(
                "unsupported config version {v}, expected {CONFIG_VERSION}"
            )))
        }
    }
}

impl crate::config::schema::Describe for ConfigVersion {
    fn shape() -> crate::config::schema::Shape {
        crate::config::schema::Shape::IntConst(CONFIG_VERSION)
    }
}

config_object! {
    /// About the project.
    pub struct Project {
        /// The project's display name.
        name: String,
    }
}

config_enum! {
    /// Which forge backend.
    pub enum ForgeKind {
        /// GitHub.
        Github = "github",
        /// Gitea.
        Gitea = "gitea",
    }
}

config_object! {
    /// The forge the project lives on.
    pub struct Forge {
        /// `github` or `gitea`.
        kind: ForgeKind,
        /// Base URL, e.g. `http://fynix-dev:3000`.
        url: String,
        /// `owner/name`.
        repo: String,
        /// The repository's default branch.
        default_branch: String,
    }
}

config_object! {
    /// A logical actor's forge account.
    pub struct Identity {
        /// The forge login.
        user: String,
    }
}

config_object! {
    /// Workflow toggles.
    pub struct Workflow {
        /// Whether the brainstorm step is offered.
        brainstorm: bool,
        /// Whether the drift check runs before building.
        drift_check: bool,
        /// Whether QA runs before merging.
        qa: bool,
        /// Review settings.
        review: Review,
    }
}

config_object! {
    /// Review settings.
    pub struct Review {
        /// Escalate after this many failed fix checks.
        fix_check_limit: i64,
    }
}

config_enum! {
    /// Whether specs get an AI review before human review.
    pub enum AiReview {
        /// Hand-off needs a passing AI review at the current hash.
        Required = "required",
        /// AI review may be skipped.
        Optional = "optional",
        /// No AI review.
        Off = "off",
    }
}

config_object! {
    /// Spec rules.
    pub struct Spec {
        /// Whether specs need an AI review.
        ai_review: AiReview,
        /// Acceptance criteria settings.
        ac: Ac,
        /// Spec lint settings.
        lint: Lint,
        /// Spec types, by id.
        types: BTreeMap<String, SpecType>,
    }
}

config_object! {
    /// Acceptance criteria settings.
    pub struct Ac {
        /// The test levels an AC may name, in order.
        levels: Vec<String>,
        /// How tests carry AC ids, for `devlore ac coverage`.
        test_id_pattern: String,
    }
}

config_enum! {
    /// How a lint finding is reported.
    pub enum LintLevel {
        /// Not checked.
        Off = "off",
        /// A warning.
        Warn = "warn",
        /// An error.
        Error = "error",
    }
}

config_object! {
    /// Spec lint settings.
    pub struct Lint {
        /// Flag file paths and line numbers in a spec.
        code_references: LintLevel,
    }
}

config_object! {
    /// A spec type.
    pub struct SpecType {
        /// Per-type override of `spec.ai_review`.
        ai_review: AiReview,
        /// The type's sections, in order. Replaces whole, because order matters.
        sections: Vec<Section>,
    }
}

config_enum! {
    /// A condition under which a section is required.
    pub enum RequiredWhen {
        /// Required when the spec header says `ui: true`.
        WhenUi = "when_ui",
    }
}

config_union! {
    /// Whether a section is required: always, never, or under a condition.
    pub enum Required {
        /// Always (`true`) or never (`false`).
        Always(bool),
        /// Under a condition.
        When(RequiredWhen),
    }
}

config_enum! {
    /// Content a section must contain.
    pub enum MustContain {
        /// A mermaid fence.
        Mermaid = "mermaid",
        /// A markdown table.
        Table = "table",
    }
}

config_enum! {
    /// A section with special structure.
    pub enum SectionKind {
        /// The acceptance criteria section.
        AcceptanceCriteria = "acceptance_criteria",
    }
}

config_object! {
    /// A section of a spec type.
    pub struct Section {
        /// The section's id in structured input.
        id: String,
        /// The rendered heading.
        heading: String,
        /// Whether the section is required.
        required: Required,
        /// Content the section must contain.
        must_contain: MustContain,
        /// A section with special structure.
        kind: SectionKind,
        /// Minimum number of entries, for list-like sections.
        min: i64,
    }
}

config_enum! {
    /// How a PR is merged.
    pub enum MergeMethod {
        /// Squash merge.
        Squash = "squash",
        /// Merge commit.
        Merge = "merge",
        /// Rebase.
        Rebase = "rebase",
    }
}

config_object! {
    /// Merge policy.
    pub struct Merge {
        /// `squash`, `merge` or `rebase`.
        method: MergeMethod,
        /// Branch rules; the first rule matching the PR's target branch wins.
        rules: Vec<MergeRule>,
        /// CI checks that must pass at the head. Empty means none.
        required_checks: Vec<String>,
        /// Milestone branch settings.
        milestone_branches: MilestoneBranches,
    }
}

config_enum! {
    /// Who may press the merge button.
    pub enum Merger {
        /// An agent may merge once the gates pass.
        Agent = "agent",
        /// A human must approve the merge.
        Human = "human",
    }
}

config_enum! {
    /// A level that may opt in to agent merges.
    pub enum MergeLevel {
        /// A milestone's setting.
        Milestone = "milestone",
        /// An issue's setting.
        Issue = "issue",
    }
}

config_object! {
    /// A merge rule for a target branch pattern.
    pub struct MergeRule {
        /// Target branch glob, e.g. `milestone/*`.
        target: String,
        /// `agent` or `human`.
        merger: Merger,
        /// Levels that may loosen this rule to `agent`.
        allow_agent_when: Vec<MergeLevel>,
    }
}

config_object! {
    /// Milestone branch settings.
    pub struct MilestoneBranches {
        /// Whether milestones get their own branch.
        enabled: bool,
        /// The branch name prefix.
        prefix: String,
    }
}

config_object! {
    /// Milestone runner settings.
    pub struct Milestone {
        /// How many issues of a milestone run at once.
        max_parallel_issues: i64,
        /// Minutes between ticks.
        tick_minutes: i64,
    }
}

config_object! {
    /// Branch name prefixes.
    pub struct Branches {
        /// Prefix for task branches.
        task_prefix: String,
        /// Prefix for spec branches.
        spec_prefix: String,
    }
}

config_object! {
    /// A label's look.
    pub struct Label {
        /// Hex color, e.g. `#d73a4a`.
        color: String,
        /// Description shown on the forge.
        description: String,
    }
}

config_object! {
    /// The assets branch.
    pub struct Assets {
        /// Branch that holds mockups and QA media.
        branch: String,
    }
}

config_object! {
    /// Docs agents read.
    pub struct Docs {
        /// Read before every task.
        always_read: Vec<String>,
        /// Read when relevant.
        read_when_relevant: Vec<String>,
    }
}

config_enum! {
    /// How a role's agent is started.
    pub enum Via {
        /// As a sub-agent of the orchestrator.
        Subagent = "subagent",
        /// As its own agent in the issue's worktree, through the launcher.
        Launcher = "launcher",
    }
}

config_object! {
    /// Who plays a role, and how.
    pub struct Role {
        /// The agent id, e.g. `claude` or `codex`.
        [personal] agent: String,
        /// `subagent` or `launcher`.
        [personal] via: Via,
        /// A role extension file; shared, because it changes what the role does.
        [shared] extension: String,
    }
}

config_enum! {
    /// Where devlore starts agents.
    pub enum Launcher {
        /// Orca when available, otherwise local.
        Auto = "auto",
        /// `git worktree` plus the agent's headless command.
        Local = "local",
        /// Through the `orca` CLI.
        Orca = "orca",
    }
}

config_enum! {
    /// How a human sees progress.
    pub enum Presence {
        /// Orca when available, otherwise none.
        Auto = "auto",
        /// Orca board and tabs.
        Orca = "orca",
        /// Nothing beyond the forge.
        None = "none",
    }
}

config_object! {
    /// A known agent.
    pub struct Agent {
        /// Headless command for the `local` launcher, e.g. `claude -p`.
        command: String,
        /// The agent's id in Orca.
        orca_id: String,
        /// Whether it supports sub-agents.
        subagents: bool,
    }
}

config_object! {
    /// Orca settings.
    pub struct Orca {
        /// The Orca repo selector.
        repo: String,
        /// Board column ids, by stage.
        columns: BTreeMap<String, String>,
    }
}

config_union! {
    /// A port: a fixed number, or a formula of the issue number `n`.
    pub enum Port {
        /// A fixed port.
        Number(i64),
        /// A formula such as `4000+n`.
        Formula(String),
    }
}

config_object! {
    /// Local paths.
    pub struct Paths {
        /// devlore's cache directory.
        cache: String,
        /// Where the `local` launcher puts issue worktrees.
        worktrees: String,
    }
}

config_object! {
    /// Docker settings.
    pub struct Docker {
        /// Prefix for compose project names.
        compose_prefix: String,
    }
}

config_object! {
    /// The human using devlore: their own forge account, kept apart from
    /// the identities agents act as (ADR 0006).
    pub struct Human {
        /// Your forge login, e.g. `david`.
        user: String,
        /// An environment variable holding your token (after `DEVLORE_TOKEN_HUMAN`).
        env: String,
        /// An OS keychain entry for your token.
        keychain: String,
        /// A token file path.
        file: String,
    }
}

config_object! {
    /// Where an identity's token comes from.
    pub struct AuthSource {
        /// An environment variable name.
        env: String,
        /// An OS keychain entry.
        keychain: String,
        /// A token file path.
        file: String,
    }
}
