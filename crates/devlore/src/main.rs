//! The `devlore` command-line interface.

#![forbid(unsafe_code)]

mod content;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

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
    /// Show bundled skills
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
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
        Command::Skill {
            command: SkillCommand::Show { name },
        } => skill_show(&Source::from_env(), &name),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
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
    let mut out = io::stdout().lock();
    match out.write_all(&text).and_then(|()| out.flush()) {
        // A closed pipe (`devlore skill show x | head`) is not an error.
        Err(err) if err.kind() != io::ErrorKind::BrokenPipe => {
            Err(format!("could not write to stdout: {err}"))
        }
        _ => Ok(()),
    }
}
