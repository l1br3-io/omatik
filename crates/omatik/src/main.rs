//! The command line: parse, dispatch, exit code. `main` only decides
//! and exits; everything it calls returns a value or an error. The
//! machine is read here, at the edge: the current directory, the
//! environment, and whether each output stream is a terminal, once
//! each, and handed down.

use std::io::IsTerminal as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

// The library part of this package: the command calls into it.
use omatik::output::Mode;
use omatik::run::RunRequest;
use omatik::settings::Flags;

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
        /// 50 by default, and `max_turns` in `omatik.toml` between this
        /// flag and that default.
        #[arg(long, value_name = "N")]
        max_turns: Option<u32>,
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
    /// Hold a session with the model, line by line: a prompt, the
    /// streamed answer, and an answer to each question the policy
    /// raises. The same flags as `run`, except `--format`.
    Chat {
        /// Begin from the conversation of that run.
        #[arg(long, value_name = "RUN ID")]
        resume: Option<String>,
        /// Begin from the latest run started in this directory.
        #[arg(long)]
        r#continue: bool,
        /// How many turns a run may take before it stops at the limit.
        /// 50 by default, and `max_turns` in `omatik.toml` between this
        /// flag and that default.
        #[arg(long, value_name = "N")]
        max_turns: Option<u32>,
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
        /// The session's working directory. The current directory by
        /// default.
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
    },
    /// Start the server other programs drive: runs are started over
    /// HTTP, their events streamed back, their questions answered over
    /// the same routes.
    Serve {
        /// The address to listen on. The loopback address by default:
        /// an address others can reach needs a token.
        #[arg(long, value_name = "ADDR", default_value = "127.0.0.1:8931")]
        addr: String,
        /// The token every request must carry. The environment value
        /// OMATIK_SERVE_TOKEN when it is not given here; a long random
        /// token is owed to any address that is not loopback.
        #[arg(long, value_name = "TOKEN")]
        token: Option<String>,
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
    // The edge: whether standard error is a terminal, read once, the
    // way text mode is told, so the lines this command writes there get
    // the same care.
    let err_is_terminal = std::io::stderr().is_terminal();
    match dispatch(args, err_is_terminal) {
        Ok(code) => code,
        Err(error) => {
            // The error's own text, and not the chain: each error the
            // dispatch hands back says the whole reason itself. To a
            // terminal the line is escaped, the way the lines of text
            // mode are: the parse error of a broken `omatik.toml`
            // prints the line of the file that failed, and a control of
            // direction in it must not read as something else.
            let line = format!("omatik: {error}");
            eprintln!("{}", omatik::output::for_stream(&line, err_is_terminal));
            ExitCode::from(2)
        }
    }
}

/// The machine's facts, read once, at the edge: the current directory
/// and the environment. A variable whose name or value is not text is
/// passed over: a command could not take it, and a mask cannot match
/// it.
fn machine() -> anyhow::Result<(PathBuf, Vec<(String, String)>)> {
    let current_directory = std::env::current_dir()
        .map_err(|error| anyhow::anyhow!("the current directory could not be read: {error}"))?;
    let environment = std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            let value = value.into_string().ok()?;
            Some((name, value))
        })
        .collect();
    Ok((current_directory, environment))
}

/// Sends one command to its work, with the machine read once, here.
fn dispatch(args: Args, err_is_terminal: bool) -> anyhow::Result<ExitCode> {
    match args.command {
        Command::Run {
            prompt,
            format,
            resume,
            r#continue,
            max_turns,
            policy,
            model,
            base_url,
            cwd,
        } => {
            let (current_directory, environment) = machine()?;
            let mode = match format {
                Format::Text => Mode::Text {
                    out_is_terminal: std::io::stdout().is_terminal(),
                },
                Format::Json => Mode::Json,
            };
            Ok(omatik::run::run(
                RunRequest {
                    prompt,
                    mode,
                    err_is_terminal,
                    flags: Flags {
                        model,
                        base_url,
                        max_turns,
                        policy,
                        cwd,
                    },
                    resume,
                    continue_latest: r#continue,
                },
                &current_directory,
                environment,
            )?)
        }
        Command::Chat {
            resume,
            r#continue,
            max_turns,
            policy,
            model,
            base_url,
            cwd,
        } => {
            let (current_directory, environment) = machine()?;
            // The edge, once more: whether the stream the model's text
            // goes to is a terminal, and whether the session's colors
            // are on — no NO_COLOR, and a terminal. Both travel into
            // the session as values; nothing of the machine is read
            // below this line.
            let out_is_terminal = std::io::stdout().is_terminal();
            let colors = out_is_terminal && std::env::var_os("NO_COLOR").is_none();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(omatik::chat::ChatError::Runtime)?;
            Ok(omatik::chat::serve(
                omatik::chat::ChatRequest {
                    lines: Box::new(omatik::chat::TerminalLines),
                    out_is_terminal,
                    err_is_terminal,
                    colors,
                    flags: Flags {
                        model,
                        base_url,
                        max_turns,
                        policy,
                        cwd,
                    },
                    resume,
                    continue_latest: r#continue,
                    stop: None,
                },
                runtime,
                &current_directory,
                environment,
            )?)
        }
        Command::Serve { addr, token } => {
            // The machine is read once, here: the environment is what
            // each run's settings and the builder read for the run's
            // own directory.
            let (_serve_current_directory, serve_environment) = machine()?;
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| anyhow::anyhow!("the runtime could not start: {error}"))?;
            omatik::serve::command(addr, token, runtime, serve_environment)
        }
    }
}
