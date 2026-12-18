//! The `devlore` command-line interface.

#![forbid(unsafe_code)]

mod auth_cmd;

use std::io::{self, Read, Write};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use devlore::config_cmd::{self, Failure};
use devlore::content::{self, ContentError, Source};
use devlore::{InputFile, Output, spec_cmd, text_cmd};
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
            let hashes = match hash {
                Some(arg) => spec_cmd::parse_approve_hashes(&arg, n, &children)?,
                None => Default::default(),
            };
            spec_cmd::approve_pinned(agent(config)?.as_ref(), config, n, &by, &children, &hashes)
        }
        SpecCommand::Hash { n } => spec_cmd::hash(agent(config)?.as_ref(), n),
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
