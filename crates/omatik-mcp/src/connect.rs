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
//! goes to omatik's standard error, and nothing of it is read
//! (SPEC-mcp.md, question 63).
//!
//! The futures of this crate are polled inside a tokio 1.x runtime
//! with its time driver on (`enable_all`).
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::time::Duration;

use rmcp::model::{ClientCapabilities, ClientConfig, Implementation, ProtocolVersion};
use rmcp::service::{RoleClient, serve_client};
use rmcp::transport::TokioChildProcess;
use tokio::process::Command;

use crate::config::Server;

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
/// Dropping it kills its whole process group, however the run ended:
/// the guard is what kills.
#[derive(Debug)]
pub(crate) struct ConnectedServer {
    /// The running client, with the peer the handshake produced.
    service: rmcp::service::RunningService<RoleClient, OmatikClient>,
    /// The guard that ends the group whenever this value goes.
    group: GroupOnDrop,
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
/// program, its arguments, exactly the environment handed in, and the
/// directory it starts in, the run's working directory as a hook and a
/// `shell` call run in it (SPEC-mcp.md, question 70). One function, so
/// a test can read what it made without starting anything.
pub(crate) fn build_command(
    server: &Server,
    environment: &[(String, String)],
    cwd: &std::path::Path,
) -> Command {
    let program = server.command().expect("a command server has a command");
    let mut command = Command::new(program);
    command.args(server.args());
    // What a server sees is handed in, never omatik's whole
    // environment: exactly the filtered list, nothing inherited.
    command.env_clear().envs(environment.iter().cloned());
    // The server runs where the run runs, as a hook and a `shell`
    // call do: a server that resolves a path against its directory
    // sees the one the run names.
    command.current_dir(cwd);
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
pub(crate) fn kill_group(pid: Option<i32>) {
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

/// Ends the server's process group the moment the last holder of the
/// server goes: a handshake dropped before it ends, a connected server
/// dropped mid-run, the end of the run. It kills at once, with no
/// runtime and no awaiting: rmcp's own cleanup on a drop is a kill it
/// schedules on the runtime, and it reaches the one process omatik
/// started only; with no runtime left to run it, nothing is killed.
///
/// The shape is the hooks crate's `GroupOnDrop`
/// (`crates/omatik-hooks/src/run.rs`), which is itself the second copy
/// of the one in the shell tool (`crates/omatik-tools/src/shell.rs`).
#[derive(Debug)]
struct GroupOnDrop {
    /// The process id of the process omatik started, taken at spawn;
    /// the group's number, the leader included. `None` for a server
    /// over HTTP: no process was started, so there is no group, and a
    /// drop kills nothing - a stop closes the connection. `None` too
    /// when the pid could not be read at the spawn (a system that does
    /// not hand it out): the guard then kills nothing, and the server
    /// is left to rmcp's own cleanup.
    pid: Option<i32>,
}

impl Drop for GroupOnDrop {
    fn drop(&mut self) {
        kill_group(self.pid);
    }
}

impl ConnectedServer {
    /// The peer of the running client: the asks (`tools/list`,
    /// `tools/call`) go through it.
    pub(crate) fn peer(&self) -> &rmcp::service::Peer<RoleClient> {
        self.service.peer()
    }

    /// The process id of the process omatik started, while the server
    /// lives. The server leads a process group of its own, so the
    /// number names the group. `None` for a server over HTTP.
    pub(crate) fn pid(&self) -> Option<i32> {
        self.group.pid
    }

    /// Stops the server: its whole process group is killed at once,
    /// before the close, and rmcp's own cleanup is waited for within a
    /// bound, which reaps the process omatik started. rmcp's own stop
    /// alone would end that one process only, and wait up to six
    /// seconds for it.
    pub(crate) async fn stop(mut self) {
        kill_group(self.group.pid);
        // The group is already gone, so rmcp's close returns at once;
        // the bound is the guard for a cleanup that hangs. The result
        // is not ours to keep: the kill before it is what stops the
        // server.
        let closed = close_ended(self.service.close(), STOP_WAIT).await;
        // The close ended: the child is reaped. The guard is armed off,
        // so its drop never signals a group whose number another
        // process may hold by then. A close that hung, and one that
        // answered with an error, leave the guard armed, and its drop
        // signals once more.
        if closed {
            self.group.pid = None;
        }
    }
}

/// Waits for rmcp's own close of a server, within `bound`, and says
/// whether the close ended. Only a close that ended well counts as
/// ended: one that answers with an error does not, and neither does
/// one that hangs, which is left to the bound. An error counts as not
/// ended so the pid stays on the group's guard, and its drop signals
/// the group once more. The group is killed
/// before the close is waited for, so the close returns at once as a
/// rule: the bound is there so a cleanup that hangs cannot hold the
/// end of a run.
async fn close_ended<T, E>(close: impl IntoFuture<Output = Result<T, E>>, bound: Duration) -> bool {
    matches!(tokio::time::timeout(bound, close).await, Ok(Ok(_)))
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
    cwd: &std::path::Path,
) -> Result<ConnectedServer, ConnectError> {
    // A server with a command is a child process. One with a `url` is
    // reached over HTTP, in the full build only: the parse refuses a
    // `url` without the feature, so this arm is out of reach there.
    if server.url().is_some() {
        #[cfg(feature = "http")]
        return connect_http(server, limit).await;
        #[cfg(not(feature = "http"))]
        {
            return Err(ConnectError::Spawn {
                server: server.name().to_owned(),
                cause: String::from("the server has a `url`, and this build has no HTTP transport"),
            });
        }
    }
    connect_child(server, environment, limit, cwd).await
}

/// Starts a server of the table as a child process and does the
/// handshake with it, within the limit.
async fn connect_child(
    server: &Server,
    environment: &[(String, String)],
    limit: Duration,
    cwd: &std::path::Path,
) -> Result<ConnectedServer, ConnectError> {
    let name = server.name().to_owned();
    let command = build_command(server, environment, cwd);
    let transport = TokioChildProcess::new(command).map_err(|cause| ConnectError::Spawn {
        server: name.clone(),
        cause: cause.to_string(),
    })?;
    // The server leads a process group of its own (`build_command`
    // made it so), so this number names the group, the leader
    // included. The guard made here covers every path from here on:
    // the handshake at its limit, a handshake that fails, a server
    // dropped mid-run, the end of the run.
    let group = GroupOnDrop {
        pid: transport.id().and_then(|pid| i32::try_from(pid).ok()),
    };
    let service = match tokio::time::timeout(limit, serve_client(OmatikClient, transport)).await {
        Err(_limit_over) => {
            // The handshake future was dropped, which closes the
            // server's input; the guard is what kills the group.
            return Err(ConnectError::Timeout {
                server: name,
                limit,
            });
        }
        Ok(Err(error)) => {
            return Err(ConnectError::Handshake {
                server: name,
                cause: error.to_string(),
            });
        }
        Ok(Ok(service)) => service,
    };
    Ok(ConnectedServer { service, group })
}

/// Reaches a server of the table over the streamable HTTP transport,
/// within the limit. That transport brings `reqwest`, which is why it
/// is not in the default build (SPEC-mcp.md, "Two build shapes"). A
/// server over HTTP has no directory of its own: the url names where
/// it is.
#[cfg(feature = "http")]
async fn connect_http(server: &Server, limit: Duration) -> Result<ConnectedServer, ConnectError> {
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

    let name = server.name().to_owned();
    let url = server.url().expect("a url server has a url").to_owned();
    // What a server sends is untrusted: the transport's own limits are
    // ours, one mebibyte per message. The child-process transport has
    // no such knob: rmcp 3.12.1 reads a child's line with a limit of
    // 16 MiB of its own, and its builder exposes no way to lower it
    // (the Findings of tasks/mcp.md).
    let mut config = StreamableHttpClientTransportConfig::with_uri(url);
    // rmcp's own default: the initialize may come back without a
    // session id, and when a server gives one, it is sent back on
    // every later request. The tests' scripted server gives none.
    config.allow_stateless = true;
    config.max_json_response_size = crate::tools::MAX_MESSAGE_BYTES;
    config.max_sse_event_size = crate::tools::MAX_MESSAGE_BYTES;
    let transport = rmcp::transport::StreamableHttpClientTransport::from_config(config);
    let service = match tokio::time::timeout(limit, serve_client(OmatikClient, transport)).await {
        Err(_limit_over) => {
            return Err(ConnectError::Timeout {
                server: name,
                limit,
            });
        }
        Ok(Err(error)) => {
            return Err(ConnectError::Handshake {
                server: name,
                cause: error.to_string(),
            });
        }
        Ok(Ok(service)) => service,
    };
    // No process was started, so the guard holds no pid: a drop kills
    // nothing, and a stop closes the connection.
    Ok(ConnectedServer {
        service,
        group: GroupOnDrop { pid: None },
    })
}

/// Lists the tools a connected server offers, within the limit, and
/// turns them into the core's tool specs. The whole listing is one
/// message from the server, and what a server sends is untrusted: a
/// listing over the message bound is refused.
pub(crate) async fn list_tools(
    connected: &ConnectedServer,
    server: &str,
    limit: Duration,
) -> Result<(Vec<omatik_core::adapter::ToolSpec>, Vec<String>), crate::tools::ToolsError> {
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
            dir.path(),
        ))
        .expect("the server answers");
        // The pid the connect call took at spawn, and the guard that
        // ends the process by it if any assert fails on the way.
        let pid = connected.pid().expect("the server's pid is known");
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

    /// The wait for rmcp's own close, with a close that never answers:
    /// the answer is no, and the wait ends at the bound it was given,
    /// not later. `stop` keeps the guard armed on that answer.
    #[test]
    fn a_close_that_never_answers_is_answered_no_at_its_bound() {
        let bound = Duration::from_millis(200);
        let started = std::time::Instant::now();
        let ended = crate::testdir::block_on(super::close_ended(
            std::future::pending::<Result<(), std::convert::Infallible>>(),
            bound,
        ));
        let waited = started.elapsed();
        assert!(!ended, "a close that hangs did not end");
        assert!(
            waited >= bound && waited < Duration::from_secs(10),
            "the wait ended at the bound: {waited:?}"
        );
    }

    /// The same wait, with a close that answers: the answer is yes.
    #[test]
    fn a_close_that_answers_is_answered_yes() {
        let ended = crate::testdir::block_on(super::close_ended(
            std::future::ready(Ok::<(), std::convert::Infallible>(())),
            Duration::from_secs(2),
        ));
        assert!(ended, "the close ended");
    }

    /// The same wait, with a close that answers with an error: the
    /// answer is no, so the pid stays on the group's guard and its drop
    /// signals the group once more.
    #[test]
    fn a_close_that_answers_with_an_error_is_answered_no() {
        let ended = crate::testdir::block_on(super::close_ended(
            std::future::ready(Err::<(), _>("the close failed")),
            Duration::from_secs(2),
        ));
        assert!(!ended, "a close that failed did not end well");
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
            dir.path(),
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
    /// exactly the environment handed in, and the directory handed in.
    /// No key is in it. The command is read without starting anything.
    #[test]
    fn the_command_holds_the_program_the_arguments_and_exactly_the_environment() {
        let dir = TestDir::new();
        let (server, log) = a_server(&dir, "none");
        let environment = vec![(
            String::from("OMATIK_MCP_TEST_ENV"),
            String::from("invented"),
        )];
        let command = crate::connect::build_command(&server, &environment, dir.path());
        assert_eq!(
            command.as_std().get_current_dir(),
            Some(dir.path()),
            "the command starts in the directory handed in"
        );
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

    /// A scripted HTTP server on 127.0.0.1 with port 0, answering
    /// each request from a table. Built only for these tests: the
    /// crate depends on no other adapter, so these tests carry their
    /// own (the fake model server of the `openai` crate is the
    /// pattern, not a dependency).
    #[cfg(all(test, feature = "http"))]
    mod http_tests {
        use std::io::{Read, Write};
        use std::net::{SocketAddr, TcpListener, TcpStream};
        use std::time::Duration;

        use crate::config::ServerList;

        /// The runtime one test holds: the service a connect spawns
        /// lives only while the runtime that polled it lives.
        fn a_runtime() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("the test runtime builds")
        }

        /// The id a request body carries, as text.
        fn id_of(body: &str) -> Option<String> {
            let id_at = body.find("\"id\":")?;
            let start = id_at.saturating_add("\"id\":".len());
            let digits: String = body
                .get(start..)
                .unwrap_or_default()
                .chars()
                .take_while(|character| character.is_ascii_digit())
                .collect();
            if digits.is_empty() {
                None
            } else {
                Some(digits)
            }
        }

        /// One scripted HTTP server: a table of answers, one request
        /// at a time. `silent` accepts and never answers.
        struct FakeHttpMcp {
            address: SocketAddr,
        }

        impl FakeHttpMcp {
            fn start(mode: &'static str) -> Self {
                let listener = TcpListener::bind(("127.0.0.1", 0)).expect("the listener binds");
                let address = listener.local_addr().expect("the address is known");
                std::thread::spawn(move || {
                    // The accept loop ends when the listener closes,
                    // which is when the test process ends.
                    while let Ok((stream, _)) = listener.accept() {
                        std::thread::spawn(move || serve(stream, mode));
                    }
                });
                Self { address }
            }

            /// The address as the `url` of a server table names it.
            fn url(&self) -> String {
                format!("http://{}:{}/mcp", self.address.ip(), self.address.port())
            }
        }

        /// Reads one request: the head to the blank line, then the
        /// body as its content-length names. None when nothing whole
        /// came in.
        fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
            let mut raw = Vec::new();
            let mut buffer = [0_u8; 4096];
            let head_end = loop {
                if let Some(at) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    break at;
                }
                let read = stream.read(&mut buffer).ok()?;
                if read == 0 {
                    return None;
                }
                raw.extend_from_slice(buffer.get(..read).unwrap_or_default());
            };
            let head =
                String::from_utf8_lossy(raw.get(..head_end).unwrap_or_default()).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim_ascii()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim_ascii().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            let mut body = raw
                .get(head_end.saturating_add(4)..)
                .unwrap_or_default()
                .to_vec();
            while body.len() < length {
                let read = stream.read(&mut buffer).ok()?;
                if read == 0 {
                    break;
                }
                body.extend_from_slice(buffer.get(..read).unwrap_or_default());
            }
            body.truncate(length);
            Some((head, String::from_utf8_lossy(&body).into_owned()))
        }

        /// One answer of the table: status, headers, body.
        fn answer(method_in_body: Option<&str>, body: &str) -> Vec<u8> {
            let payload = match method_in_body {
                Some("initialize") => {
                    let id = id_of(body).unwrap_or_else(|| String::from("0"));
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":\"2025-11-25\",                         \"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"fake-http\",\"version\":\"1.0.0\"}}}}}}"
                    )
                }
                Some("tools/list") => {
                    let id = id_of(body).unwrap_or_else(|| String::from("0"));
                    // The two tools, as raw text: the same table the
                    // fake `sh` server answers from.
                    let tools = concat!(
                        r#"{"name":"search","description":"Search the fake docs","inputSchema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}},"#,
                        r#"{"name":"lookup","description":"Look up one entry","inputSchema":{"type":"object","properties":{"key":{"type":"string"}}},"annotations":{"readOnlyHint":true}}"#,
                    );
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"tools\":[{tools}]}}}}"
                    )
                }
                Some("tools/call") => {
                    let id = id_of(body).unwrap_or_else(|| String::from("0"));
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"found\"}},                         {{\"type\":\"text\",\"text\":\"also found\"}}]}}}}"
                    )
                }
                // A notification carries no id: accepted, no answer.
                _ => String::new(),
            };
            if payload.is_empty() {
                return b"HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_vec();
            }
            let mut answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                payload.len()
            )
            .into_bytes();
            answer.extend_from_slice(payload.as_bytes());
            answer
        }

        /// Serves one connection: reads the request, answers from the
        /// table, closes. `silent` never answers; `exit` closes at
        /// once.
        fn serve(mut stream: TcpStream, mode: &str) {
            if mode == "exit" {
                return;
            }
            if mode == "silent" {
                // The test's own bound ends the wait; this thread
                // holds the connection open and says nothing.
                std::thread::sleep(Duration::from_secs(120));
                return;
            }
            let Some((head, body)) = read_request(&mut stream) else {
                return;
            };
            let is_request_line = head.lines().next().unwrap_or_default().starts_with("POST");
            let method = if is_request_line {
                ["initialize", "tools/list", "tools/call"]
                    .into_iter()
                    .find(|method| body.contains(&format!("\"method\":\"{method}\"")))
            } else {
                // A GET or DELETE of the session: refused like a
                // server that supports none of it.
                let _ = &stream;
                let _ = stream
                    .write_all(b"HTTP/1.1 405 Method Not Allowed\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                return;
            };
            let _ = stream.write_all(&answer(method, &body));
            let _ = stream.flush();
        }

        /// A connected HTTP server of the mode a test names.
        async fn connected(name: &str, mode: &'static str) -> crate::connect::ConnectedServer {
            let fake = FakeHttpMcp::start(mode);
            let text = format!(
                "[[mcp.servers]]\nname = \"{name}\"\nurl = \"{}\"\n",
                fake.url()
            );
            let server = ServerList::parse(&text)
                .expect("the server parses")
                .servers()
                .first()
                .expect("the one server")
                .clone();
            // A server over HTTP has no directory; the piece still
            // hands one in, and the transport takes none.
            crate::connect::connect(
                &server,
                &[],
                Duration::from_secs(10),
                std::path::Path::new(""),
            )
            .await
            .expect("the server answers")
        }

        /// Over HTTP: the tools are listed under
        /// `mcp__<server>__<tool>`, and a call is answered.
        #[test]
        fn over_http_tools_are_listed_and_a_call_is_answered() {
            let outcome = a_runtime().block_on(async {
                let server = connected("remote", "none").await;
                let (specs, problems) =
                    crate::connect::list_tools(&server, "remote", Duration::from_secs(5))
                        .await
                        .expect("the listing");
                assert!(problems.is_empty(), "nothing is left out: {problems:?}");
                let mut arguments = serde_json::Map::new();
                arguments.insert(String::from("query"), serde_json::Value::from("docs"));
                let outcome = crate::tools::call_tool(
                    &server,
                    "search",
                    arguments,
                    Duration::from_secs(120),
                    &omatik_core::adapter::Cancel::new(),
                )
                .await;
                server.stop().await;
                (specs, outcome)
            });
            let mut names: Vec<&str> = outcome.0.iter().map(|spec| spec.name.as_str()).collect();
            names.sort_unstable();
            assert_eq!(
                names,
                ["mcp__remote__lookup", "mcp__remote__search"],
                "the tools over HTTP"
            );
            let lookup = outcome
                .0
                .iter()
                .find(|spec| spec.name == "mcp__remote__lookup")
                .expect("lookup");
            assert!(lookup.read_only, "the mark came over HTTP");
            assert_eq!(outcome.1.error, None, "{:?}", outcome.1);
            assert_eq!(outcome.1.output, "found\nalso found");
        }

        /// Over HTTP: a server that closes the connection at once is a
        /// problem, not a failure of the run.
        #[test]
        fn over_http_a_server_that_exits_at_once_is_a_problem() {
            let fake = FakeHttpMcp::start("exit");
            let text = format!(
                "[[mcp.servers]]\nname = \"gone\"\nurl = \"{}\"\n",
                fake.url()
            );
            let server = ServerList::parse(&text)
                .expect("the server parses")
                .servers()
                .first()
                .expect("the one server")
                .clone();
            let error = a_runtime()
                .block_on(crate::connect::connect(
                    &server,
                    &[],
                    Duration::from_secs(5),
                    std::path::Path::new(""),
                ))
                .expect_err("a server that closes at once is a problem");
            assert!(
                error.to_string().contains("gone"),
                "the error names the server: {error}"
            );
        }

        /// Over HTTP: a server that will not answer is a problem, at
        /// the limit, and not a failure of the run.
        #[test]
        fn over_http_a_server_that_will_not_answer_is_a_problem() {
            let started = std::time::Instant::now();
            let fake = FakeHttpMcp::start("silent");
            let text = format!(
                "[[mcp.servers]]\nname = \"far\"\nurl = \"{}\"\n",
                fake.url()
            );
            let server = ServerList::parse(&text)
                .expect("the server parses")
                .servers()
                .first()
                .expect("the one server")
                .clone();
            let error = a_runtime()
                .block_on(crate::connect::connect(
                    &server,
                    &[],
                    Duration::from_secs(1),
                    std::path::Path::new(""),
                ))
                .expect_err("no answer is a problem");
            let waited = started.elapsed();
            assert!(
                waited >= Duration::from_secs(1) && waited < Duration::from_secs(10),
                "the wait ended at the limit: {waited:?}"
            );
            let shown = error.to_string();
            assert!(
                shown.contains("far") && shown.contains("1 second"),
                "the error names the server and the limit: {shown}"
            );
        }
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
            dir.path(),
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
            dir.path(),
        ))
        .expect_err("a server that never answers is a problem");
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_secs(1) && waited < Duration::from_secs(10),
            "the wait ended at the limit, not much later: {waited:?}"
        );
        let shown = error.to_string();
        assert!(
            shown.contains("docs") && shown.contains("1 second"),
            "the error names the server and the limit: {shown}"
        );
    }

    /// The server runs in the directory the piece was built with, the
    /// run's working directory: the fake with `where` writes the
    /// directory it runs in as the log's first line.
    #[test]
    fn the_server_runs_in_the_directory_handed_in() {
        let dir = TestDir::new();
        let (server, log) = a_server(&dir, "where");
        let _connected = crate::testdir::block_on(crate::connect::connect(
            &server,
            &[],
            Duration::from_secs(10),
            dir.path(),
        ))
        .expect("the server answers");
        let started = std::time::Instant::now();
        let mut first_line = None;
        while started.elapsed() < TEST_BOUND {
            if let Ok(written) = std::fs::read_to_string(&log)
                && let Some(line) = written.lines().next()
            {
                first_line = Some(line.to_owned());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let where_it_ran = first_line
            .expect("the directory is written")
            .trim()
            .to_owned();
        assert_eq!(
            std::fs::canonicalize(&where_it_ran).expect("the server's directory resolves"),
            std::fs::canonicalize(dir.path()).expect("the test's directory resolves"),
            "the server ran in the directory handed in, not omatik's own"
        );
    }

    /// A script of a test's own, for the two tests of a handshake
    /// that never answers: it writes its own process id as the log's
    /// first line and the sleeper's as the second, then reads its
    /// standard input and never answers anything. Written here, not a
    /// mode of the fake: the smaller change, and the two tests need
    /// both pids, which no mode of the fake writes.
    fn a_silent_script(dir: &TestDir) -> (std::path::PathBuf, std::path::PathBuf) {
        let log = dir.file("hold.log");
        let script = dir.write(
            "hold.sh",
            &format!(
                "#!/bin/sh\necho $$ >> \"{}\"\n/bin/sleep 3000 &\necho $! >> \"{}\"\ncat > /dev/null\n",
                log.display(),
                log.display()
            ),
        );
        (script, log)
    }

    /// A server of the script of a test's own.
    fn a_silent_server(dir: &TestDir) -> crate::config::Server {
        let (script, log) = a_silent_script(dir);
        let text = format!(
            "[[mcp.servers]]\nname = \"hold\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}]\n",
            script = script.display(),
            log = log.display(),
        );
        ServerList::parse(&text)
            .expect("the server parses")
            .servers()
            .first()
            .expect("the one server")
            .clone()
    }

    /// Whether the process is gone, waited for with a bound: kill
    /// with signal 0 asks whether it is there, and the answer is no
    /// once a process is reaped. A sleeper of a killed group is
    /// another parent's to reap, so it goes; a leader of our own dies
    /// to a zombie until someone reaps it, and the two tests of the
    /// dropped handshake ask the system for it where it stands.
    fn gone_within(pid: i32, bound: std::time::Duration) -> bool {
        let started = std::time::Instant::now();
        while started.elapsed() < bound {
            // SAFETY: asking the system whether process `pid` exists;
            // signal 0 changes nothing.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// A handshake that ends at its limit stops the server and what it
    /// started: the group is killed on that branch, and the sleeper's
    /// pid comes from the log, never from the text of `ps`.
    #[test]
    fn a_handshake_at_its_limit_ends_the_server_and_what_it_started() {
        let dir = TestDir::new();
        let server = a_silent_server(&dir);
        let error = crate::testdir::block_on(crate::connect::connect(
            &server,
            &[],
            Duration::from_secs(1),
            dir.path(),
        ))
        .expect_err("no answer is a problem");
        // The guards are made as soon as the pids are read, before any
        // assert that can fail: whatever fails, they end.
        let log = dir.file("hold.log");
        let started = std::time::Instant::now();
        let mut pids = None;
        while started.elapsed() < TEST_BOUND {
            if let Ok(written) = std::fs::read_to_string(&log) {
                let lines: Vec<&str> = written.lines().collect();
                if lines.len() >= 2 {
                    let server_pid: i32 = lines
                        .first()
                        .copied()
                        .unwrap_or_default()
                        .trim()
                        .parse()
                        .expect("the server's pid");
                    let sleeper: i32 = lines
                        .get(1)
                        .copied()
                        .unwrap_or_default()
                        .trim()
                        .parse()
                        .expect("the sleeper's pid");
                    pids = Some((server_pid, sleeper));
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let (server_pid, sleeper) = pids.expect("both pids are written");
        let _ends_the_server = EndByPid(server_pid);
        let _ends_the_sleeper = EndByPid(sleeper);
        assert!(
            matches!(error, super::ConnectError::Timeout { .. }),
            "the limit ended the handshake: {error}"
        );
        assert!(
            gone_within(sleeper, Duration::from_secs(10)),
            "the sleeper is gone with the group"
        );
    }

    /// A handshake dropped before it ends stops the server and what it
    /// started, with no runtime left to run anything: the guard kills
    /// the group the moment the handshake's value goes. The server's
    /// own pid is the log's first line, the sleeper's the second; both
    /// come from the log, never from the text of `ps`.
    #[test]
    fn a_handshake_dropped_before_its_end_ends_the_server_and_what_it_started() {
        let dir = TestDir::new();
        let server = a_silent_server(&dir);
        let log = dir.file("hold.log");
        let outcome = crate::testdir::block_on(async {
            // Pinned in a box, so the drop below drops the handshake
            // itself: dropping a pin drops nothing.
            let mut connect_future = Box::pin(crate::connect::connect(
                &server,
                &[],
                Duration::from_secs(60),
                dir.path(),
            ));
            // The handshake runs while the log is read: it must not
            // end before its time.
            let mut pids = None;
            let started = std::time::Instant::now();
            while started.elapsed() < TEST_BOUND {
                if let Ok(written) = std::fs::read_to_string(&log) {
                    let lines: Vec<&str> = written.lines().collect();
                    if lines.len() >= 2 {
                        let server_pid: i32 = lines
                            .first()
                            .copied()
                            .unwrap_or_default()
                            .trim()
                            .parse()
                            .expect("the server's pid");
                        let sleeper: i32 = lines
                            .get(1)
                            .copied()
                            .unwrap_or_default()
                            .trim()
                            .parse()
                            .expect("the sleeper's pid");
                        pids = Some((server_pid, sleeper));
                        break;
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                    ended = &mut connect_future => {
                        panic!("the handshake ended before its limit: {ended:?}");
                    }
                }
            }
            let (server_pid, sleeper) = pids.expect("both pids are written");
            // The guards are made before the drop and before any
            // assert that can fail: whatever fails, they end.
            let _ends_the_server = EndByPid(server_pid);
            let _ends_the_sleeper = EndByPid(sleeper);
            drop(connect_future);
            // The sleeper is another parent's to reap, so its death is
            // seen. The leader is this test process's own child, and
            // nobody is left to reap it: a wait without hanging says
            // whether the kill landed - the pid comes back reaped, or
            // it was not a child to wait for, or it still runs.
            let sleeper_gone =
                std::thread::spawn(move || gone_within(sleeper, Duration::from_secs(10)))
                    .join()
                    .expect("the wait ends");
            let mut status = 0;
            // SAFETY: waiting for this test's own child without
            // hanging; only that child's end is taken.
            let leader = unsafe { libc::waitpid(server_pid, &mut status, libc::WNOHANG) };
            (sleeper_gone, leader)
        });
        assert!(outcome.0, "the sleeper is gone with the group");
        assert_ne!(
            outcome.1, 0,
            "the server's process is dead, not still running"
        );
    }

    /// The names of the variables a `/bin/sh` started exactly this way
    /// carries: the handed ones, and whatever the shell adds of its
    /// own. The list is taken from a shell the test starts with the
    /// same environment and nothing inherited, so the test hardcodes
    /// no name of any machine.
    fn sh_environment_names(environment: &[(String, String)]) -> Vec<String> {
        let listed = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("env | sed 's/=.*//' | sort")
            .env_clear()
            .envs(environment.iter().cloned())
            .output()
            .expect("the baseline shell runs");
        assert!(
            listed.status.success(),
            "the baseline shell ends well: {:?}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let mut names = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        names
    }

    /// The server gets exactly the environment handed in, and nothing
    /// of omatik's own: the names it logs are the handed ones and the
    /// shell's own additions, and no other.
    #[test]
    fn the_server_gets_exactly_the_handed_environment() {
        let dir = TestDir::new();
        let (server, log) = a_server(&dir, "env");
        let environment = vec![
            (
                String::from("OMATIK_MCP_TEST_ENV"),
                String::from("invented"),
            ),
            (
                String::from("OMATIK_MCP_TEST_SECOND"),
                String::from("also invented"),
            ),
        ];
        let expected = sh_environment_names(&environment);
        let _connected = crate::testdir::block_on(crate::connect::connect(
            &server,
            &environment,
            Duration::from_secs(10),
            dir.path(),
        ))
        .expect("the server answers");
        // The filter drops every line that holds `jsonrpc`, and that
        // is right: the env block's lines are bare names - the script
        // itself strips the `=` and the value with sed - so the only
        // lines that hold the word are the request lines the loop
        // logs, and none of them is a variable name.
        let names: std::collections::BTreeSet<String> =
            String::from_utf8_lossy(&std::fs::read(&log).expect("the log is written"))
                .lines()
                .filter(|line| !line.contains("\"jsonrpc\""))
                .map(str::to_owned)
                .collect();
        let expected: std::collections::BTreeSet<String> = expected.into_iter().collect();
        assert_eq!(
            names, expected,
            "the names are the handed ones and the shell's own, and no other"
        );
    }

    /// The handshake proposes the protocol version the client speaks:
    /// `2025-11-25`, the newest with an `initialize` step. rmcp does
    /// not check that a server's answer matches, so the request the
    /// fake logged is what pins it.
    #[test]
    fn the_handshake_proposes_2025_11_25() {
        let dir = TestDir::new();
        let (server, log) = a_server(&dir, "none");
        let _connected = crate::testdir::block_on(crate::connect::connect(
            &server,
            &[],
            Duration::from_secs(10),
            dir.path(),
        ))
        .expect("the server answers");
        let started = std::time::Instant::now();
        let mut asked = None;
        while started.elapsed() < TEST_BOUND {
            if let Ok(written) = std::fs::read_to_string(&log)
                && let Some(line) = written.lines().find(|line| line.contains("\"initialize\""))
            {
                asked = Some(line.to_owned());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let asked: serde_json::Value =
            serde_json::from_str(asked.expect("the initialize request is in the log").trim())
                .expect("the request is one JSON object");
        assert_eq!(
            asked
                .get("params")
                .and_then(|params| params.get("protocolVersion"))
                .and_then(serde_json::Value::as_str),
            Some("2025-11-25"),
            "the version the handshake proposes: {asked}"
        );
    }
}
