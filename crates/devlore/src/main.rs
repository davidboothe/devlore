//! The `devlore` command-line interface.

#![forbid(unsafe_code)]

mod auth_cmd;
mod config_cmd;
mod content;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

use config_cmd::Failure;
use content::{ContentError, Source};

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
    /// Show bundled skills
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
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
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Auth(args) => auth(args),
        Command::Config(args) => config(args),
        Command::Skill {
            command: SkillCommand::Show { name },
        } => skill_show(&Source::from_env(), &name).map_err(Failure::Message),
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
