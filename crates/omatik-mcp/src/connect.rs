//! Starting a server, the handshake with it, and stopping it.
//!
//! A server of the table is started as a child process
//! (`TokioChildProcess`), with the command and the arguments of the
//! table. It gets exactly the environment the piece was built with,
//! and nothing of omatik's own. It runs in a process group of its own,
//! and stopping it kills that group at once, whatever became of the
//! process omatik started: rmcp's own stop ends that one process only.
//!
//! A server's standard error is left as rmcp has it by default: it
//! goes to the process's own standard error, and nothing of it is read
//! (SPEC-mcp.md, question 63).
//!
//! The futures of this crate are polled inside a tokio 1.x runtime
//! with its time driver on (`enable_all`).
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::time::Duration;

use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};
use rmcp::service::{Peer, RoleClient, serve_client};
use rmcp::transport::TokioChildProcess;
use tokio::process::Command;

use crate::config::Server;

/// How long a server has to answer the handshake, when the piece is
/// built with the default (SPEC-mcp.md, "A run").
pub const DEFAULT_CONNECT_LIMIT: Duration = Duration::from_secs(30);

/// How long the end of a server waits for rmcp's own cleanup, after
/// the group was killed. The group is already gone, so this returns at
/// once; the bound is there so a cleanup that hangs cannot hold the
/// end of a run.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// What went wrong at first contact with a server. Every one of these
/// is a problem of that server, never a failure of the run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConnectError {
    /// Server `{server}`: the command could not start.
    #[error("server `{server}`: the command could not start: {cause}")]
    Spawn {
        /// The server, by its name.
        server: String,
        /// What the system said.
        cause: String,
    },
    /// Server `{server}`: no answer to the handshake within the limit.
    #[error(
        "server `{server}`: no answer to the handshake within {} seconds",
        limit.as_secs()
    )]
    Timeout {
        /// The server, by its name.
        server: String,
        /// The limit that ended the wait.
        limit: Duration,
    },
    /// Server `{server}`: the handshake failed, or the server left
    /// before it was done.
    #[error("server `{server}`: the handshake failed: {cause}")]
    Handshake {
        /// The server, by its name.
        server: String,
        /// What rmcp said.
        cause: String,
    },
}

/// One server that answered the handshake and is ready to be asked.
/// Dropping it kills its whole process group, however the run ended.
#[derive(Debug)]
pub(crate) struct ConnectedServer {
    /// The running client, with the peer the handshake produced.
    service: rmcp::service::RunningService<RoleClient, OmatikClient>,
    /// The process id of the process omatik started, taken at spawn.
    /// The server leads a process group of its own, so this number
    /// names the group. `None` once the group was killed, so a late
    /// drop never signals a reused pid.
    pub(crate) pid: Option<i32>,
}

/// The client omatik is, as the handshake tells it to the server: the
/// newest protocol version this crate speaks, and no capability of its
/// own. Everything a server could ask this client defaults, and the
/// defaults answer `ping` and decline the rest.
#[derive(Debug)]
struct OmatikClient;

impl rmcp::handler::client::ClientHandler for OmatikClient {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("omatik", env!("CARGO_PKG_VERSION")),
        )
        // The newest version that still has the `initialize`
        // handshake; a server answers with one of the versions it
        // speaks, and the fake server of the tests answers with this
        // one (rmcp's `ProtocolVersion::LATEST_WITH_INITIALIZE`).
        .with_protocol_version(ProtocolVersion::V_2025_11_25)
    }
}

/// Builds the command a server of the table is started with: its
/// program, its arguments, and exactly the environment handed in. One
/// function, so a test can read what it made without starting
/// anything.
pub(crate) fn build_command(server: &Server, environment: &[(String, String)]) -> Command {
    let program = server.command().expect("a command server has a command");
    let mut command = Command::new(program);
    command.args(server.args());
    // What a server sees is handed in, never omatik's whole
    // environment: exactly the filtered list, nothing inherited.
    command.env_clear().envs(environment.iter().cloned());
    // The server leads a process group of its own, so the stop can end
    // it and everything it started together.
    command.process_group(0);
    command
}

/// Kills the server's whole process group: the process omatik started
/// and everything it started, at once, with SIGKILL. Nobody waits for
/// a server to leave on its own.
///
/// A third copy of the group kill, one in `crates/omatik-tools/src/
/// shell.rs` (`kill_group` and `GroupOnDrop` there) and one in
/// `crates/omatik-hooks/src/run.rs` (`kill_group` and `GroupOnDrop`
/// there): this crate depends on no other adapter (SPEC-mcp.md,
/// "Safety"), so the pattern is repeated here. A process is never
/// found through the text of `ps`: the number is taken when the
/// process is spawned.
fn kill_group(pid: Option<i32>) {
    if let Some(pid) = pid {
        // The server leads a process group of its own, so the group's
        // number is the pid; a negative pid names the group.
        let group = pid.wrapping_neg();
        // SAFETY: sending SIGKILL to the server's process group ends
        // processes; nothing is written through the signal, and the
        // descriptor table is untouched.
        let _ = unsafe { libc::kill(group, libc::SIGKILL) };
    }
}

impl ConnectedServer {
    /// Stops the server: its whole process group is killed at once,
    /// and rmcp's own cleanup is waited for within a bound, which
    /// reaps the process omatik started. rmcp's own stop alone would
    /// end that one process only, and wait up to six seconds for it.
    pub(crate) async fn stop(mut self) {
        if let Some(pid) = self.pid.take() {
            kill_group(Some(pid));
        }
        // The group is already gone, so rmcp's close returns at once;
        // the bound is the guard for a cleanup that hangs. The result
        // is not ours to keep: the kill above is what stops the
        // server.
        let _ = tokio::time::timeout(STOP_WAIT, self.service.close()).await;
    }
}

impl Drop for ConnectedServer {
    fn drop(&mut self) {
        // However the run ended - a piece dropped mid-run, an error on
        // the way - the group goes with it.
        if let Some(pid) = self.pid.take() {
            kill_group(Some(pid));
        }
    }
}

/// Starts a server and does the handshake with it, within the limit.
/// A server that cannot start, that leaves before it answers, or that
/// never answers within the limit, is a problem: an error, never a
/// failure of the run. The group of a server that fails here is
/// killed before the error goes out.
pub(crate) async fn connect(
    server: &Server,
    environment: &[(String, String)],
    limit: Duration,
) -> Result<ConnectedServer, ConnectError> {
    let name = server.name().to_owned();
    let command = build_command(server, environment);
    let transport = TokioChildProcess::new(command).map_err(|cause| ConnectError::Spawn {
        server: name.clone(),
        cause: cause.to_string(),
    })?;
    // The server leads a process group of its own (`build_command`
    // made it so), so this number names the group, the leader
    // included.
    let pid = transport.id().and_then(|pid| i32::try_from(pid).ok());
    let service = match tokio::time::timeout(limit, serve_client(OmatikClient, transport)).await {
        Err(_limit_over) => {
            // The handshake future was dropped, which closes the
            // server's input; the kill makes sure of the group.
            kill_group(pid);
            return Err(ConnectError::Timeout {
                server: name,
                limit,
            });
        }
        Ok(Err(error)) => {
            kill_group(pid);
            return Err(ConnectError::Handshake {
                server: name,
                cause: error.to_string(),
            });
        }
        Ok(Ok(service)) => service,
    };
    Ok(ConnectedServer { service, pid })
}

/// The peer of a connected server: the asks (`tools/list`,
/// `tools/call`) go through it.
pub(crate) fn peer(connected: &ConnectedServer) -> &Peer<RoleClient> {
    connected.service.peer()
}

/// Lists the tools a connected server offers, within the limit, and
/// turns them into the core's tool specs. The whole listing is one
/// message from the server, and what a server sends is untrusted: a
/// listing over the message bound is refused.
pub(crate) async fn list_tools(
    connected: &ConnectedServer,
    server: &str,
    limit: Duration,
) -> Result<Vec<omatik_core::adapter::ToolSpec>, crate::tools::ToolsError> {
    let tools = match tokio::time::timeout(limit, connected.service.peer().list_all_tools()).await {
        Err(_limit_over) => {
            return Err(crate::tools::ToolsError::AskFailed {
                server: server.to_owned(),
                cause: format!("no answer within {} seconds", limit.as_secs()),
            });
        }
        Ok(Err(error)) => {
            return Err(crate::tools::ToolsError::AskFailed {
                server: server.to_owned(),
                cause: error.to_string(),
            });
        }
        Ok(Ok(tools)) => tools,
    };
    crate::tools::tool_specs(server, &tools)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::config::ServerList;
    use crate::testdir::{EndByPid, TestDir};

    /// How long a test waits for anything at all.
    const TEST_BOUND: Duration = Duration::from_secs(15);

    /// The server table a test writes: the fake script as the command,
    /// the log as its first argument, the mode as its second.
    fn a_server(dir: &TestDir, mode: &str) -> (crate::config::Server, std::path::PathBuf) {
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let log = dir.file("requests.log");
        let text = format!(
            "[[mcp.servers]]\nname = \"docs\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"{mode}\"]\n",
            script = script.display(),
            log = log.display(),
        );
        let server = ServerList::parse(&text)
            .expect("the server parses")
            .servers()
            .first()
            .expect("the one server")
            .clone();
        (server, log)
    }

    /// The fake server is started, answers within the limit, and is
    /// stopped when told: its process is gone.
    #[test]
    fn a_server_answers_and_is_stopped_when_told() {
        let dir = TestDir::new();
        let (server, _log) = a_server(&dir, "none");
        let connected = crate::testdir::block_on(crate::connect::connect(
            &server,
            &[],
            Duration::from_secs(10),
        ))
        .expect("the server answers");
        // The pid the connect call took at spawn, and the guard that
        // ends the process by it if any assert fails on the way.
        let pid = connected.pid.expect("the server's pid is known");
        let _ends_it = EndByPid(pid);
        crate::testdir::block_on(connected.stop());
        // Gone: kill with signal 0 asks whether it is there, and the
        // answer is no once it is reaped.
        let mut gone = false;
        for _ in 0..50 {
            // SAFETY: asking the system whether process `pid` exists;
            // signal 0 changes nothing.
            if unsafe { libc::kill(pid, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(gone, "the server's process is gone");
    }

    /// With `child`, the sleeper the server started is gone too when
    /// the server is stopped. The sleeper's pid comes from the log the
    /// server wrote, never from the text of `ps`.
    #[test]
    fn the_group_kill_reaches_what_the_server_started() {
        let dir = TestDir::new();
        let (server, log) = a_server(&dir, "child");
        let connected = crate::testdir::block_on(crate::connect::connect(
            &server,
            &[],
            Duration::from_secs(10),
        ))
        .expect("the server answers");
        // The sleeper's pid is the log's first line, read and guarded
        // before the first assert.
        let started = std::time::Instant::now();
        let mut pid_line = None;
        while started.elapsed() < TEST_BOUND {
            if let Ok(written) = std::fs::read_to_string(&log)
                && let Some(line) = written.lines().next()
            {
                pid_line = Some(line.to_owned());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let sleeper: i32 = pid_line
            .expect("the sleeper's pid is written")
            .trim()
            .parse()
            .expect("a process id");
        let _ends_the_sleeper = EndByPid(sleeper);
        crate::testdir::block_on(connected.stop());
        let mut gone = false;
        for _ in 0..50 {
            // SAFETY: asking the system whether process `sleeper`
            // exists; signal 0 changes nothing.
            if unsafe { libc::kill(sleeper, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(gone, "the sleeper died with the server");
    }

    /// The command holds the program and the arguments of the table,
    /// and exactly the environment handed in. No key is in it. The
    /// command is read without starting anything.
    #[test]
    fn the_command_holds_the_program_the_arguments_and_exactly_the_environment() {
        let dir = TestDir::new();
        let (server, log) = a_server(&dir, "none");
        let environment = vec![(
            String::from("OMATIK_MCP_TEST_ENV"),
            String::from("invented"),
        )];
        let command = crate::connect::build_command(&server, &environment);
        let std_command = command.as_std();
        assert_eq!(
            std_command.get_program().to_string_lossy(),
            "/bin/sh",
            "the program of the table"
        );
        let arguments: Vec<String> = std_command
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect();
        let script = dir.file("fake-mcp.sh");
        assert_eq!(
            arguments,
            vec![
                script.display().to_string(),
                log.display().to_string(),
                String::from("none"),
            ],
            "the arguments of the table, in order"
        );
        let mut given: Vec<(String, String)> = environment.clone();
        given.sort();
        let mut carried: Vec<(String, String)> = std_command
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        carried.sort();
        assert_eq!(carried, given, "exactly the environment handed in");
    }

    /// A server that exits at once is a problem, and one that never
    /// answers ends at the limit. Neither is a failure of the run:
    /// both come back as errors, and the errors name the server.
    #[test]
    fn exit_and_silent_are_problems_and_the_second_ends_at_the_limit() {
        let dir = TestDir::new();
        let (exit_server, _log) = a_server(&dir, "exit");
        let error = crate::testdir::block_on(crate::connect::connect(
            &exit_server,
            &[],
            Duration::from_secs(10),
        ))
        .expect_err("a server that exits at once is a problem");
        assert!(
            error.to_string().contains("docs"),
            "the error names the server: {error}"
        );

        let (silent_server, _log) = a_server(&dir, "silent");
        let started = std::time::Instant::now();
        let error = crate::testdir::block_on(crate::connect::connect(
            &silent_server,
            &[],
            Duration::from_secs(1),
        ))
        .expect_err("a server that never answers is a problem");
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(1) && waited < Duration::from_secs(5),
            "the wait ended at the limit, not much later: {waited:?}"
        );
        let shown = error.to_string();
        assert!(
            shown.contains("docs") && shown.contains("1 second"),
            "the error names the server and the limit: {shown}"
        );
    }
}
