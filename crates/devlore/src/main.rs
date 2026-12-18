//! The `devlore` command-line interface.

#![forbid(unsafe_code)]

mod auth_cmd;
#[cfg(all(feature = "test-fake-forge", debug_assertions))]
mod fake_forge_cmd;

use std::io::{self, Read, Write};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use devlore::config_cmd::{self, Failure};
use devlore::content::{self, ContentError, Source};
use devlore::run_cmd::{self, RunEnv};
use devlore::{InputFile, Output, build_cmd, spec_cmd, text_cmd};
use devlore_core::build::events::{DriftVerdict, QaVerdict};
use devlore_core::config::Config;
use devlore_forge::Forge;

/// `<crate version> (<short sha> <commit date>)`, from `build.rs`.
const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("DEVLORE_BUILD_INFO"),
    ")"
);

#[derive(Debug, Parser)]
#[command(
    name = "devlore",
    about = "Take work from an idea to a merged pull request",
    version = VERSION
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Store and check forge tokens
    Auth(AuthArgs),
    /// Show, query and check the resolved config
    Config(ConfigArgs),
    /// Show bundled skills, or load one with config values filled in
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// Show a role's text with the project's override applied
    Role {
        #[command(subcommand)]
        command: RoleCommand,
    },
    /// Write, review, hand off and approve specs
    Spec {
        #[command(subcommand)]
        command: SpecCommand,
    },
    /// Open, approve and merge an issue's PR
    Pr {
        #[command(subcommand)]
        command: PrCommand,
    },
    /// Submit the PR's full review, or the developer's response to it
    Review {
        #[command(subcommand)]
        command: BuildReviewCommand,
    },
    /// Submit a drift check of an approved spec
    Drift {
        #[command(subcommand)]
        command: DriftCommand,
    },
    /// Submit a fix check
    Fixcheck {
        #[command(subcommand)]
        command: FixcheckCommand,
    },
    /// Submit the tie-breaker's rulings
    Ruling {
        #[command(subcommand)]
        command: FileSubmitCommand,
    },
    /// Submit a QA result
    Qa {
        #[command(subcommand)]
        command: QaCommand,
    },
    /// Resolve escalations with the human's decision
    Escalation {
        #[command(subcommand)]
        command: EscalationCommand,
    },
    /// Print the one next action for an issue (never writes)
    Next {
        issue: u64,
        /// Print the action as JSON
        #[arg(long)]
        json: bool,
    },
    /// List a PR's review findings and where each stands
    Findings { pr: u64 },
    /// Move an issue to a stage, if the stage's guards pass
    Stage {
        #[command(subcommand)]
        command: StageCommand,
    },
    /// Start, watch and stop an agent's run in an issue's worktree
    Run {
        #[command(subcommand)]
        command: RunCommand,
    },
    /// Test-only (debug builds with feature `test-fake-forge`): act on the
    /// fake forge
    #[cfg(all(feature = "test-fake-forge", debug_assertions))]
    #[command(hide = true)]
    FakeForge {
        #[command(subcommand)]
        command: FakeForgeCommand,
    },
}

/// Test-only: what fake agents do on the fake forge that real ones do with
/// git.
#[cfg(all(feature = "test-fake-forge", debug_assertions))]
#[derive(Debug, Subcommand)]
enum FakeForgeCommand {
    /// `git push` of the checked-out branch, to the fake forge
    Push {
        /// The branch a new branch starts from (default: the fake's
        /// default branch)
        #[arg(long)]
        base: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RunCommand {
    /// Start the role `next` asks for (or --role) in the issue's worktree;
    /// returns once the run is live
    Start {
        issue: u64,
        /// The role to run instead of the one `next` asks for
        #[arg(long)]
        role: Option<String>,
        /// The mode to run the role in
        #[arg(long)]
        mode: Option<String>,
    },
    /// Show an issue's run, or every issue worktree's
    Status { issue: Option<u64> },
    /// Stop an issue's live run: the agent and everything it started
    Stop { issue: u64 },
    /// Print the issue's latest run log
    Log { issue: u64 },
    /// Internal: the process a run lives under
    #[command(hide = true)]
    Supervise {
        /// Internal: the supervisor's watchdog
        #[arg(long)]
        watchdog: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PrCommand {
    /// Open the issue's PR from the current branch and record it
    Open {
        issue: u64,
        /// The branch to open the PR from (default: the checked-out branch)
        #[arg(long)]
        branch: Option<String>,
        /// The target branch (default: `forge.default_branch`, else `main`)
        #[arg(long)]
        base: Option<String>,
        /// Markdown added to the PR body, e.g. what you assumed
        #[arg(long)]
        body: Option<String>,
    },
    /// Record the human's merge approval given in chat, pinned to the head
    Approve {
        pr: u64,
        /// The PR head you worked at, as `devlore next <issue> --json`
        /// printed it (at least 7 hex digits); a push since refuses
        #[arg(long)]
        head: String,
        /// The human's forge login
        #[arg(long)]
        by: String,
    },
    /// Check every merge gate and who may merge, then merge at that head
    Merge {
        pr: u64,
        /// The head to merge (as `next` printed it); default: the PR head
        #[arg(long)]
        head: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum BuildReviewCommand {
    /// Submit the full review's findings: `{"findings": [...]}`
    Submit {
        pr: u64,
        /// The PR head you worked at, as `devlore next <issue> --json`
        /// printed it (at least 7 hex digits); a push since refuses
        #[arg(long)]
        head: String,
        #[arg(long)]
        findings: String,
    },
    /// Submit the developer's response: `{"responses": [...]}`
    Respond {
        pr: u64,
        #[arg(long)]
        file: String,
    },
}

#[derive(Debug, Subcommand)]
enum FixcheckCommand {
    /// Submit the fix check: `{"results": [...]}`
    Submit {
        pr: u64,
        /// The PR head you worked at, as `devlore next <issue> --json`
        /// printed it (at least 7 hex digits); a push since refuses
        #[arg(long)]
        head: String,
        #[arg(long)]
        file: String,
    },
}

#[derive(Debug, Subcommand)]
enum FileSubmitCommand {
    /// Submit the JSON file
    Submit {
        pr: u64,
        #[arg(long)]
        file: String,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum DriftArg {
    Minor,
    Major,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum QaArg {
    Pass,
    Fail,
}

#[derive(Debug, Subcommand)]
enum DriftCommand {
    /// Submit the drift check at the approved spec hash
    Submit {
        issue: u64,
        #[arg(long, value_enum)]
        verdict: DriftArg,
        /// The drift check's notes (markdown)
        #[arg(long)]
        notes: String,
    },
}

#[derive(Debug, Subcommand)]
enum QaCommand {
    /// Submit QA at the PR head
    Submit {
        pr: u64,
        /// The PR head you worked at, as `devlore next <issue> --json`
        /// printed it (at least 7 hex digits); a push since refuses
        #[arg(long)]
        head: String,
        #[arg(long, value_enum)]
        verdict: QaArg,
        /// The QA notes (markdown)
        #[arg(long)]
        notes: String,
    },
}

#[derive(Debug, Subcommand)]
enum EscalationCommand {
    /// Resolve every open escalation (and major drift) as the human decided in chat
    Resolve {
        issue: u64,
        /// The human's forge login
        #[arg(long)]
        by: String,
        /// The human's decision (markdown)
        #[arg(long)]
        notes: String,
    },
}

#[derive(Debug, Subcommand)]
enum StageCommand {
    /// Set the issue's stage, checking the stage's guards
    Set { issue: u64, stage: String },
}

#[derive(Debug, Subcommand)]
enum RoleCommand {
    /// Print the role an agent receives: the universal text, then
    /// `.devlore/roles/<role>.md` (`mode: append`, the default) or only
    /// that file (`mode: replace`)
    Show {
        /// The role, e.g. `spec-reviewer`
        role: String,
    },
}

#[derive(Debug, Subcommand)]
enum SpecCommand {
    /// Create an issue from the request on stdin, or adopt issue <N> (its
    /// body becomes the request), and record the original request
    Start {
        /// An existing issue to adopt
        n: Option<u64>,
        /// The title of the new issue
        #[arg(long)]
        title: Option<String>,
        /// The spec type
        #[arg(long = "type", default_value = "feature")]
        spec_type: String,
    },
    /// Print the JSON skeleton for a spec type
    Template {
        /// The spec type, e.g. `feature`
        spec_type: String,
    },
    /// Parse the current body back into JSON
    Read {
        n: u64,
        /// Print JSON (the only format)
        #[arg(long, required = true)]
        json: bool,
    },
    /// Run every check on issue <N>'s body, or on a JSON file
    Validate {
        n: Option<u64>,
        /// A spec JSON file (checked against issue <N>'s history when given)
        #[arg(long)]
        file: Option<String>,
    },
    /// Print the body a JSON file renders to
    Render {
        #[arg(long)]
        file: String,
    },
    /// Validate a JSON file, render it and replace issue <N>'s body
    Write {
        n: u64,
        #[arg(long)]
        file: String,
    },
    /// Submit the spec for AI review (draft -> ai_review)
    Submit {
        n: u64,
        /// Outcomes for open change requests: `[{"id","outcome","note"}]`
        #[arg(long)]
        changes: Option<String>,
    },
    /// The AI reviewer's commands
    Review {
        #[command(subcommand)]
        command: ReviewCommand,
    },
    /// Record the human's change requests
    Changes {
        #[command(subcommand)]
        command: ChangesCommand,
    },
    /// Hand the spec to the human (-> awaiting_approval)
    Handoff { n: u64 },
    /// Record the human's approval given in chat, pinned to the body hash
    Approve {
        n: u64,
        /// The human's forge login
        #[arg(long)]
        by: String,
        /// Children the approval covers, e.g. `13,14`
        #[arg(long, value_delimiter = ',')]
        children: Vec<u64>,
        /// The hash the human approved (from the hand-off comment; at
        /// least 12 hex digits). With --children: `12=<hash>,13=<hash>`
        #[arg(long)]
        hash: Option<String>,
    },
    /// Print the current body's hash
    Hash { n: u64 },
}

#[derive(Debug, Subcommand)]
enum ReviewCommand {
    /// Submit the AI review's gaps (`[]` passes at the reviewed hash)
    Submit {
        n: u64,
        /// The hash of the body you reviewed (`spec read` prints it), or
        /// at least its first 12 hex digits
        #[arg(long)]
        hash: String,
        #[arg(long)]
        file: String,
    },
}

#[derive(Debug, Subcommand)]
enum ChangesCommand {
    /// Add numbered change requests: `[{"text"}]`
    Add {
        n: u64,
        #[arg(long)]
        file: String,
    },
}

#[derive(Debug, Args)]
struct ConfigArgs {
    #[command(subcommand)]
    command: ConfigCommand,
    /// Set a config key for this run, e.g. `--set roles.reviewer.agent=codex`
    /// (repeatable; wins over the environment and every file)
    #[arg(long = "set", value_name = "KEY=VALUE", global = true)]
    set: Vec<String>,
}

#[derive(Debug, Args)]
struct AuthArgs {
    #[command(subcommand)]
    command: AuthCommand,
    /// Log each forge request to stderr (tokens are never shown)
    #[arg(long, short, global = true)]
    verbose: bool,
}

#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Check a token with the forge and store it in the OS keychain
    Set {
        /// The identity, e.g. `reviewer`, or `human` for your own token (the `human` key)
        identity: String,
    },
    /// Check every configured identity's token, and the human's, with the forge
    Check,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Print the merged config
    Show {
        /// Print one `key: value` line per value instead of YAML
        #[arg(long)]
        resolved: bool,
        /// Name the layer (and file and line) each value came from
        #[arg(long)]
        origin: bool,
    },
    /// Print one value: a scalar as is, a map or list as JSON
    Get {
        /// The key, e.g. `merge.method` or `merge.rules[0].target`
        key: String,
    },
    /// Check every layer: unknown keys, wrong types, shared keys set too high
    Validate,
    /// Print the JSON Schema for config files
    Schema,
}

#[derive(Debug, Subcommand)]
enum SkillCommand {
    /// Print a bundled skill's SKILL.md
    Show {
        /// The skill's name, such as `hello`
        name: String,
    },
    /// Print a skill with this project's config values filled in
    Load {
        /// The skill's name, such as `spec`
        name: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::Run {
        command: RunCommand::Supervise { watchdog },
    } = cli.command
    {
        let code = if watchdog {
            devlore_launch::supervise::watchdog(io::stdin())
        } else {
            devlore_launch::supervise::supervise(io::stdin(), io::stdout())
        };
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let result = match cli.command {
        Command::Auth(args) => auth(args),
        Command::Config(args) => config(args),
        Command::Skill {
            command: SkillCommand::Show { name },
        } => skill_show(&Source::from_env(), &name).map_err(Failure::Message),
        Command::Skill {
            command: SkillCommand::Load { name },
        } => config_cmd::resolve(Vec::new())
            .and_then(|r| text_cmd::skill_load(&Source::from_env(), &r.tree, &name))
            .and_then(print),
        Command::Role {
            command: RoleCommand::Show { role },
        } => current_dir()
            .and_then(|cwd| {
                text_cmd::role_show(&Source::from_env(), &config_cmd::project_root(&cwd), &role)
            })
            .and_then(print),
        Command::Spec { command } => spec(command).and_then(print),
        Command::Run { command } => run(command).and_then(print),
        #[cfg(all(feature = "test-fake-forge", debug_assertions))]
        Command::FakeForge {
            command: FakeForgeCommand::Push { base },
        } => current_dir()
            .and_then(|cwd| fake_forge_cmd::push(&cwd, base.as_deref()))
            .and_then(print),
        other => build(other).and_then(print),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Message(message)) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
        Err(Failure::Rendered(text)) => {
            eprintln!("{text}");
            ExitCode::FAILURE
        }
        Err(Failure::Silent) => ExitCode::FAILURE,
    }
}

fn auth(args: AuthArgs) -> Result<(), Failure> {
    match args.command {
        AuthCommand::Set { identity } => auth_cmd::set(Vec::new(), &identity, args.verbose),
        AuthCommand::Check => match auth_cmd::check(Vec::new(), args.verbose)? {
            true => Ok(()),
            // The table already says what failed.
            false => Err(Failure::Silent),
        },
    }
}

fn config(args: ConfigArgs) -> Result<(), Failure> {
    let flags = args.set;
    let out = match args.command {
        ConfigCommand::Show { resolved, origin } => config_cmd::show(flags, resolved, origin)?,
        ConfigCommand::Get { key } => config_cmd::get(flags, &key)?,
        ConfigCommand::Validate => config_cmd::validate(flags)?,
        ConfigCommand::Schema => config_cmd::schema(),
    };
    write_stdout(out.as_bytes()).map_err(Failure::Message)
}

fn current_dir() -> Result<std::path::PathBuf, Failure> {
    std::env::current_dir()
        .map_err(|e| Failure::Message(format!("could not read the working directory: {e}")))
}

/// Prints a command's output; a failed command exits 1 silently after it.
fn print(out: Output) -> Result<(), Failure> {
    if !out.stderr.is_empty() {
        eprint!("{}", out.stderr);
    }
    write_stdout(out.stdout.as_bytes()).map_err(Failure::Message)?;
    if out.success {
        Ok(())
    } else {
        Err(Failure::Silent)
    }
}

/// The agent identity's handle on the forge.
fn agent(config: &Config) -> Result<Box<dyn Forge>, Failure> {
    auth_cmd::identity_forge(config, spec_cmd::AGENT)
}

fn read_stdin() -> Result<String, Failure> {
    let mut text = String::new();
    io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| Failure::Message(format!("could not read stdin: {e}")))?;
    Ok(text)
}

fn spec(command: SpecCommand) -> Result<Output, Failure> {
    let config = config_cmd::resolve(Vec::new())?.config;
    let config = &config;
    match command {
        SpecCommand::Start {
            n,
            title,
            spec_type,
        } => {
            let request = match n {
                Some(_) => None,
                None => Some(read_stdin()?),
            };
            spec_cmd::start(
                agent(config)?.as_ref(),
                config,
                n,
                title.as_deref(),
                &spec_type,
                request.as_deref(),
            )
        }
        SpecCommand::Template { spec_type } => spec_cmd::template(config, &spec_type),
        SpecCommand::Read { n, json: _ } => spec_cmd::read_json(agent(config)?.as_ref(), config, n),
        SpecCommand::Validate { n, file } => match (n, file) {
            (Some(n), None) => spec_cmd::validate_issue(agent(config)?.as_ref(), config, n),
            (n, Some(file)) => {
                let file = InputFile::read(&file)?;
                match n {
                    Some(_) => {
                        let forge = agent(config)?;
                        spec_cmd::validate_file(Some(forge.as_ref()), config, n, &file)
                    }
                    None => spec_cmd::validate_file(None, config, None, &file),
                }
            }
            (None, None) => Err(Failure::Message(
                "give an issue number or --file <spec.json>".into(),
            )),
        },
        SpecCommand::Render { file } => spec_cmd::render_file(config, &InputFile::read(&file)?),
        SpecCommand::Write { n, file } => {
            let file = InputFile::read(&file)?;
            spec_cmd::write(agent(config)?.as_ref(), config, n, &file)
        }
        SpecCommand::Submit { n, changes } => {
            let changes = changes.as_deref().map(InputFile::read).transpose()?;
            spec_cmd::submit(agent(config)?.as_ref(), config, n, changes.as_ref())
        }
        SpecCommand::Review {
            command: ReviewCommand::Submit { n, hash, file },
        } => {
            let file = InputFile::read(&file)?;
            let reviewer = auth_cmd::identity_forge(config, spec_cmd::REVIEWER)?;
            spec_cmd::review_submit(reviewer.as_ref(), config, n, &hash, &file)
        }
        SpecCommand::Changes {
            command: ChangesCommand::Add { n, file },
        } => {
            let file = InputFile::read(&file)?;
            spec_cmd::changes_add(agent(config)?.as_ref(), config, n, &file)
        }
        SpecCommand::Handoff { n } => spec_cmd::handoff(agent(config)?.as_ref(), config, n),
        SpecCommand::Approve {
            n,
            by,
            children,
            hash,
        } => {
            // Before any forge read: a launched agent run records no
            // human decision.
            run_cmd::refuse_in_launched_run(config)?;
            let hashes = match hash {
                Some(arg) => spec_cmd::parse_approve_hashes(&arg, n, &children)?,
                None => Default::default(),
            };
            spec_cmd::approve_pinned(agent(config)?.as_ref(), config, n, &by, &children, &hashes)
        }
        SpecCommand::Hash { n } => spec_cmd::hash(agent(config)?.as_ref(), n),
    }
}

/// The target branch's shared config, resolved as the project layer.
fn policy(forge: &dyn Forge, branch: &str, text: Option<&str>) -> Result<Config, Failure> {
    Ok(config_cmd::resolve_for_branch(forge, branch, text)?.config)
}

/// The branch checked out in the working directory.
fn current_branch() -> Result<String, Failure> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .map_err(|e| Failure::Message(format!("could not run git: {e}")))?;
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || branch.is_empty() || branch == "HEAD" {
        return Err(Failure::Message(
            "could not tell the checked-out branch: pass --branch".into(),
        ));
    }
    Ok(branch)
}

fn run(command: RunCommand) -> Result<Output, Failure> {
    let config = config_cmd::resolve(Vec::new())?.config;
    let config = &config;
    let env = RunEnv::from_process()?;
    let policy: build_cmd::PolicyFn<'_> = &policy;
    match command {
        RunCommand::Start { issue, role, mode } => run_cmd::start(
            agent(config)?.as_ref(),
            config,
            policy,
            &env,
            issue,
            role.as_deref(),
            mode.as_deref(),
        ),
        RunCommand::Status { issue } => run_cmd::status(config, &env, issue),
        RunCommand::Stop { issue } => run_cmd::stop(config, &env, issue),
        RunCommand::Log { issue } => run_cmd::log(config, &env, issue),
        RunCommand::Supervise { .. } => unreachable!("dispatched in main"),
    }
}

fn reviewer(config: &Config) -> Result<Box<dyn Forge>, Failure> {
    auth_cmd::identity_forge(config, spec_cmd::REVIEWER)
}

fn build(command: Command) -> Result<Output, Failure> {
    let config = config_cmd::resolve(Vec::new())?.config;
    let config = &config;
    let policy: build_cmd::PolicyFn<'_> = &policy;
    match command {
        Command::Pr { command } => match command {
            PrCommand::Open {
                issue,
                branch,
                base,
                body,
            } => {
                let branch = match branch {
                    Some(b) => b,
                    None => current_branch()?,
                };
                let body = body.as_deref().map(InputFile::read).transpose()?;
                build_cmd::pr_open(
                    agent(config)?.as_ref(),
                    config,
                    policy,
                    issue,
                    &branch,
                    base.as_deref(),
                    body.as_ref(),
                )
            }
            PrCommand::Approve { pr, head, by } => {
                run_cmd::refuse_in_launched_run(config)?;
                build_cmd::pr_approve(agent(config)?.as_ref(), config, policy, pr, &head, &by)
            }
            PrCommand::Merge { pr, head } => {
                build_cmd::pr_merge(agent(config)?.as_ref(), config, policy, pr, head.as_deref())
            }
        },
        Command::Review { command } => match command {
            BuildReviewCommand::Submit { pr, head, findings } => {
                let file = InputFile::read(&findings)?;
                build_cmd::review_submit(
                    agent(config)?.as_ref(),
                    reviewer(config)?.as_ref(),
                    config,
                    policy,
                    pr,
                    &head,
                    &file,
                )
            }
            BuildReviewCommand::Respond { pr, file } => {
                let file = InputFile::read(&file)?;
                build_cmd::review_respond(agent(config)?.as_ref(), config, policy, pr, &file)
            }
        },
        Command::Fixcheck {
            command: FixcheckCommand::Submit { pr, head, file },
        } => {
            let file = InputFile::read(&file)?;
            build_cmd::fixcheck_submit(
                agent(config)?.as_ref(),
                reviewer(config)?.as_ref(),
                config,
                policy,
                pr,
                &head,
                &file,
            )
        }
        Command::Ruling {
            command: FileSubmitCommand::Submit { pr, file },
        } => {
            let file = InputFile::read(&file)?;
            build_cmd::ruling_submit(
                agent(config)?.as_ref(),
                reviewer(config)?.as_ref(),
                config,
                policy,
                pr,
                &file,
            )
        }
        Command::Drift {
            command:
                DriftCommand::Submit {
                    issue,
                    verdict,
                    notes,
                },
        } => {
            let notes = InputFile::read(&notes)?;
            let verdict = match verdict {
                DriftArg::Minor => DriftVerdict::Minor,
                DriftArg::Major => DriftVerdict::Major,
            };
            build_cmd::drift_submit(
                agent(config)?.as_ref(),
                config,
                policy,
                issue,
                verdict,
                &notes,
            )
        }
        Command::Qa {
            command:
                QaCommand::Submit {
                    pr,
                    head,
                    verdict,
                    notes,
                },
        } => {
            let notes = InputFile::read(&notes)?;
            let verdict = match verdict {
                QaArg::Pass => QaVerdict::Pass,
                QaArg::Fail => QaVerdict::Fail,
            };
            build_cmd::qa_submit(
                agent(config)?.as_ref(),
                config,
                policy,
                pr,
                &head,
                verdict,
                &notes,
            )
        }
        Command::Escalation {
            command: EscalationCommand::Resolve { issue, by, notes },
        } => {
            run_cmd::refuse_in_launched_run(config)?;
            let notes = InputFile::read(&notes)?;
            build_cmd::escalation_resolve(
                agent(config)?.as_ref(),
                config,
                policy,
                issue,
                &by,
                &notes,
            )
        }
        Command::Next { issue, json } => {
            build_cmd::next_cmd(agent(config)?.as_ref(), config, policy, issue, json)
        }
        Command::Findings { pr } => {
            build_cmd::findings(agent(config)?.as_ref(), config, policy, pr)
        }
        Command::Stage {
            command: StageCommand::Set { issue, stage },
        } => {
            run_cmd::refuse_in_launched_run(config)?;
            build_cmd::stage_set(agent(config)?.as_ref(), config, policy, issue, &stage)
        }
        Command::Auth(_)
        | Command::Config(_)
        | Command::Skill { .. }
        | Command::Role { .. }
        | Command::Spec { .. }
        | Command::Run { .. } => unreachable!("dispatched in main"),
        #[cfg(all(feature = "test-fake-forge", debug_assertions))]
        Command::FakeForge { .. } => unreachable!("dispatched in main"),
    }
}

/// Writes to stdout. A closed pipe (`devlore ... | head`) is not an error.
fn write_stdout(bytes: &[u8]) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => {
            Err(format!("could not write to stdout: {err}"))
        }
        _ => Ok(()),
    }
}

/// Prints the skill's `SKILL.md` exactly as stored.
fn skill_show(source: &Source, name: &str) -> Result<(), String> {
    let no_skill = || format!("no skill named '{name}'");
    let path = content::skill_path(name).ok_or_else(no_skill)?;
    let text = match source.read(&path) {
        Ok(text) => text,
        Err(ContentError::NotFound { .. }) => return Err(no_skill()),
        Err(err) => return Err(err.to_string()),
    };
    write_stdout(&text)
}
