//! The command line: parse, dispatch, exit code. `main` only decides
//! and exits; everything it calls returns a value or an error.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

/// The `omatik` command line.
#[derive(Debug, Parser)]
#[command(
    name = "omatik",
    version,
    about = "A light AI agent that works in a shell"
)]
struct Args {
    /// What omatik does.
    #[command(subcommand)]
    command: Command,
}

/// The commands of the binary.
#[derive(Debug, Subcommand)]
enum Command {
    /// Run one prompt with the model, headless: the prompt goes in, the
    /// model's text or the run's events come out, and the exit code says
    /// what happened.
    Run {
        /// The prompt. `-` reads it from standard input; with no
        /// argument the prompt is standard input.
        prompt: Option<String>,
        /// What comes out on standard output.
        #[arg(long, value_enum, default_value_t = Format::Text)]
        format: Format,
        /// Begin from the conversation of that run.
        #[arg(long, value_name = "RUN ID")]
        resume: Option<String>,
        /// Begin from the latest run started in this directory.
        #[arg(long)]
        r#continue: bool,
        /// How many turns a run may take before it stops at the limit.
        #[arg(long, default_value_t = 50, value_name = "N")]
        max_turns: u32,
        /// The policy file. `omatik.toml` in the run's working directory
        /// by default, and the defaults when there is none.
        #[arg(long, value_name = "PATH")]
        policy: Option<PathBuf>,
        /// The model to ask for.
        #[arg(long, value_name = "NAME")]
        model: Option<String>,
        /// Where the model's endpoint answers.
        #[arg(long, value_name = "URL")]
        base_url: Option<String>,
        /// The run's working directory. The current directory by
        /// default.
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
    },
}

/// What `--format` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    /// The model's text on standard output, one line per happening on
    /// standard error.
    Text,
    /// The run's events, one JSON object per line.
    Json,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match dispatch(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("omatik: {error:#}");
            ExitCode::from(2)
        }
    }
}

/// Sends one command to its work.
fn dispatch(args: Args) -> anyhow::Result<ExitCode> {
    match args.command {
        Command::Run {
            prompt,
            format: _,
            resume: _,
            r#continue: _,
            max_turns: _,
            policy: _,
            model: _,
            base_url: _,
            cwd: _,
        } => run(prompt),
    }
}

/// The `run` command: the prompt, then the run.
fn run(prompt: Option<String>) -> anyhow::Result<ExitCode> {
    let prompt = match prompt.as_deref() {
        Some("-") | None => std::io::read_to_string(std::io::stdin()).map_err(|error| {
            anyhow::anyhow!("the prompt on standard input could not be read: {error}")
        })?,
        Some(text) => text.to_owned(),
    };
    if prompt.trim().is_empty() {
        anyhow::bail!("no prompt was given: give it as an argument, or pipe it on standard input");
    }
    // Until the run is wired together, a prompt with nothing to run it
    // with is said so. The tasks after this one hand the pieces in.
    anyhow::bail!("the run command is not wired yet")
}
