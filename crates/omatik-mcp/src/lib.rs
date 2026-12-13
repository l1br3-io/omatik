//! Extra tools from MCP servers, which are separate programs: a few lines
//! in `omatik.toml` make a server's tools callable as if they were built in.
#![warn(missing_docs)]

mod config;

mod connect;
mod tools;

#[cfg(test)]
mod testdir;

#[cfg(feature = "testing")]
pub mod testing;

pub mod prelude {
    //! The items a user of `omatik-mcp` almost always names.

    pub use crate::Mcp;
    pub use crate::config::{Server, ServerError, ServerList};
}

pub use crate::config::{Server, ServerError, ServerList};

use std::sync::{Arc, Mutex};
use std::time::Duration;

use omatik_core::adapter::{BoxFut, CallRequest, Cancel, ToolOutcome, ToolSpec, ToolsReady};

/// One server that came up, and the bare names of the tools it
/// offered. Shared with the futures of [`Mcp`], which run on the
/// runtime of the host that handed the piece in.
struct Slot {
    /// The connected server, ready to be asked.
    connected: Arc<crate::connect::ConnectedServer>,
    /// The server's name, as its tools are prefixed with it.
    server: String,
    /// The bare names of its tools, as the server spelled them.
    tools: Vec<String>,
}

/// The extra tools of the MCP servers: the `[[mcp.servers]]` tables of
/// `omatik.toml`, the filtered environment a server is started with,
/// and the two limits. A run asks it by handing one in as its tools
/// (`omatik_core::adapter::Tools`). With no table, it has no tools.
///
/// Getting ready starts every server, joins their tool lists, and
/// hands back one problem for each server that failed; the run goes on
/// with the tools that did come up. Running one finds the server whose
/// list names the tool, and asks that one. A dropped piece stops every
/// server it started, however the run ended: each one's whole process
/// group.
///
/// The futures of this crate are polled inside a tokio 1.x runtime
/// with its time driver on (`enable_all`). Polled outside one, every
/// step panics: there is no reactor running.
pub struct Mcp {
    /// The servers of the file, in its order.
    servers: ServerList,
    /// The environment a server is started with. What the host hands
    /// over is already filtered, and nothing is added here.
    environment: Vec<(String, String)>,
    /// How long a server has to answer the handshake, and, with it,
    /// to give up its tool list.
    connect_limit: Duration,
    /// How long one tool call may wait.
    call_limit: Duration,
    /// The directory a server starts in: the run's working directory,
    /// as a hook and a `shell` call run in it (SPEC-mcp.md, question
    /// 70).
    cwd: std::path::PathBuf,
    /// The run's cancel flag. A call watches it while it waits
    /// (`watch_cancel` in `tools.rs`), and getting ready does too
    /// (question 78): a cancel while a server is still starting ends
    /// the wait at once, and the piece hands back no tool and no
    /// problem — the run ends stopped, as after any cancel.
    cancel: Cancel,
    /// What getting ready found: one slot per server that came up.
    slots: Arc<Mutex<Vec<Slot>>>,
    /// The tools of every server that came up, under their
    /// `mcp__<server>__<tool>` names, for `read_only`.
    specs: Arc<Mutex<Vec<ToolSpec>>>,
}

impl Mcp {
    /// Builds the piece from the tables the file parsed, the filtered
    /// environment a server is started with, the two limits, the run's
    /// working directory a server starts in, and the run's cancel
    /// flag, which getting ready and every call watch.
    pub fn new(
        servers: ServerList,
        environment: Vec<(String, String)>,
        connect_limit: Duration,
        call_limit: Duration,
        cwd: impl Into<std::path::PathBuf>,
        cancel: Cancel,
    ) -> Self {
        Self {
            servers,
            environment,
            connect_limit,
            call_limit,
            cwd: cwd.into(),
            cancel,
            slots: Arc::new(Mutex::new(Vec::new())),
            specs: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        // However the run ended, every server's whole process group is
        // killed at once, with SIGKILL. The loop below does it when the
        // piece is dropped, whether or not something else still holds a
        // server: a call in progress holds its own handle to the
        // server, and its group is killed all the same. If the lock is
        // poisoned the loop is skipped, and every server is still
        // killed — each one carries its own group guard (`connect.rs`'s
        // `GroupOnDrop`), which kills when its last holder goes.
        // Nobody waits for a server to leave on its own, and rmcp's own
        // cleanup of the running service is not waited for here (a drop
        // cannot await): the kill is what stops the server, and the
        // process it started.
        let Ok(slots) = self.slots.lock() else {
            return;
        };
        for slot in slots.iter() {
            if let Some(pid) = slot.connected.pid() {
                crate::connect::kill_group(Some(pid));
            }
        }
    }
}

/// Splits a tool's name into its server and the bare name the server
/// spelled: `mcp__docs__search` asks the server `docs` for `search`.
/// A name no server offers comes back as none.
fn route_of(name: &str) -> Option<(String, String)> {
    let rest = name.strip_prefix("mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server.to_owned(), tool.to_owned()))
}

impl omatik_core::adapter::Tools for Mcp {
    /// Starts every server of the table, joins their tool lists, and
    /// hands back one problem for each server that failed: a server
    /// that would not start, or whose listing was refused, is a
    /// problem, never a failure of the run.
    fn ready(&self) -> BoxFut<'static, ToolsReady> {
        let servers = self.servers.clone();
        let environment = self.environment.clone();
        let connect_limit = self.connect_limit;
        let cwd = self.cwd.clone();
        let cancel = self.cancel.clone();
        let slots = Arc::clone(&self.slots);
        let specs = Arc::clone(&self.specs);
        Box::pin(async move {
            // A cancel while a server is still starting ends the wait
            // at once (question 78): the work is dropped, so every
            // guard it holds is dropped and every group is killed. The
            // piece hands back no tool and no problem — the run goes on
            // to its stopped end as after any cancel, and no line says
            // the handshake timed out.
            tokio::select! {
                _ = crate::tools::watch_cancel(&cancel) => {
                    ToolsReady {
                        tools: Vec::new(),
                        problems: Vec::new(),
                    }
                }
                ready = async {
                    let mut tools = Vec::new();
                    let mut problems = Vec::new();
                    let mut found = Vec::new();
                    for server in servers.servers() {
                        let name = server.name().to_owned();
                        // The prefix of every tool's name on this
                        // server, made once for the server, not once
                        // for each tool.
                        let prefix = format!("mcp__{name}__");
                        match crate::connect::connect(server, &environment, connect_limit, &cwd).await {
                            Err(error) => problems.push(error.to_string()),
                            Ok(connected) => {
                                match crate::connect::list_tools(&connected, &name, connect_limit).await {
                                    Err(error) => {
                                        problems.push(error.to_string());
                                        connected.stop().await;
                                    }
                                    Ok((specs_of_server, problems_of_server)) => {
                                        problems.extend(problems_of_server);
                                        tools.extend(specs_of_server.iter().cloned());
                                        found.push(Slot {
                                            connected: Arc::new(connected),
                                            server: name.clone(),
                                            tools: specs_of_server
                                                .iter()
                                                .map(|spec| {
                                                    spec.name.strip_prefix(&prefix)
                                                        .map_or_else(
                                                            || spec.name.clone(),
                                                            |bare| bare.to_owned(),
                                                        )
                                                })
                                                .collect(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if let Ok(mut taken) = slots.lock() {
                        *taken = found;
                    }
                    if let Ok(mut taken) = specs.lock() {
                        *taken = tools.clone();
                    }
                    ToolsReady { tools, problems }
                } => ready,
            }
        })
    }

    /// Whether the tool is read-only, as its server marked it. A tool
    /// no server offered is not read-only.
    fn read_only(&self, name: &str) -> bool {
        let Ok(specs) = self.specs.lock() else {
            return false;
        };
        specs
            .iter()
            .find(|spec| spec.name == name)
            .is_some_and(|spec| spec.read_only)
    }

    /// Runs one tool call on the server whose list names the tool. A
    /// name no server offers is an error; the ask itself comes back as
    /// one outcome, never a failure of the run.
    fn run(&self, request: &CallRequest, cancel: Cancel) -> BoxFut<'static, ToolOutcome> {
        let call_limit = self.call_limit;
        let slots = Arc::clone(&self.slots);
        let name = request.tool.clone();
        let arguments = request.arguments.clone();
        Box::pin(async move {
            // The lock is held only to find the server: the ask below
            // waits on the `Arc`, never on the lock.
            let routed = slots.lock().ok().and_then(|slots| {
                let (server, tool) = route_of(&name)?;
                slots
                    .iter()
                    .find(|slot| slot.server == server && slot.tools.contains(&tool))
                    .map(|slot| (Arc::clone(&slot.connected), tool))
            });
            match routed {
                None => ToolOutcome {
                    output: String::new(),
                    error: Some(format!("no server offers the tool `{name}`")),
                    duration_ms: 0,
                    truncated: false,
                },
                Some((connected, tool)) => {
                    crate::tools::call_tool(&connected, &tool, arguments, call_limit, &cancel).await
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use omatik_core::adapter::{CallRequest, Cancel, Tools as CoreTools};

    use crate::config::ServerList;
    use crate::testdir::{EndByPid, TestDir};

    /// How long a test waits for anything at all.
    const TEST_BOUND: Duration = Duration::from_secs(15);

    /// How long a test lets a server answer.
    const CONNECT_LIMIT: Duration = Duration::from_secs(10);

    /// A piece over one server of the mode a test names.
    fn a_piece(dir: &TestDir, name: &str, mode: &str) -> crate::Mcp {
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let log = dir.file(&format!("requests-{name}.log"));
        let text = format!(
            "[[mcp.servers]]\nname = \"{name}\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"{mode}\"]\n",
            script = script.display(),
            log = log.display(),
        );
        let servers = ServerList::parse(&text).expect("the server parses");
        crate::Mcp::new(
            servers,
            Vec::new(),
            CONNECT_LIMIT,
            Duration::from_secs(120),
            dir.path(),
            Cancel::new(),
        )
    }

    /// The router splits at the first `__` after the `mcp__` prefix:
    /// a call of `mcp__docs__get__`, a tool whose own name ends with
    /// `__`, reaches the tool `get__` of the server `docs`. Only an
    /// empty tool name is refused.
    #[test]
    fn a_call_of_a_tool_whose_own_name_ends_with_two_underscores_reaches_it() {
        assert_eq!(
            super::route_of("mcp__docs__get__"),
            Some(("docs".to_owned(), "get__".to_owned())),
            "the first `__` after the prefix splits"
        );
        assert_eq!(
            super::route_of("mcp__docs__"),
            None,
            "an empty tool name is refused"
        );
    }

    /// A cancel while a server is still starting ends the wait at once
    /// (question 78): getting ready comes back within a bound with no
    /// tool and no problem — the run goes on to its stopped end, and
    /// no line says the handshake timed out — and the server and the
    /// sleep it left are gone. The piece's connect limit is its own,
    /// at 10 seconds, longer than the bound, so only the cancel can
    /// end the wait in time.
    #[test]
    fn a_cancel_while_a_server_is_starting_ends_the_wait_at_once() {
        let dir = TestDir::new();
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let log = dir.file("requests-hang.log");
        let text = format!(
            "[[mcp.servers]]\nname = \"docs\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"hang\"]\n",
            script = script.display(),
            log = log.display(),
        );
        let servers = ServerList::parse(&text).expect("the server parses");
        let cancel = Cancel::new();
        let piece = crate::Mcp::new(
            servers,
            Vec::new(),
            Duration::from_secs(10),
            Duration::from_secs(10),
            dir.path(),
            cancel.clone(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        let started = Instant::now();
        let handle = runtime.spawn(async move { piece.ready().await });
        // The script's own id and the sleeper's, as `hang` writes them,
        // first in the log. The wait sits on the runtime, so the task
        // that starts the server is driven while it polls.
        let pids = runtime.block_on(async {
            let started_log = Instant::now();
            loop {
                if let Ok(written) = std::fs::read_to_string(&log) {
                    let lines: Vec<&str> = written.lines().collect();
                    if lines.len() >= 2 {
                        let script_pid: i32 =
                            lines[0].trim().parse().expect("the script's process id");
                        let sleeper: i32 =
                            lines[1].trim().parse().expect("the sleeper's process id");
                        break (script_pid, sleeper);
                    }
                }
                assert!(
                    started_log.elapsed() < TEST_BOUND,
                    "the two process ids were never written"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        // A red run or a panic must not leave either behind.
        let _guards = (EndByPid(pids.0), EndByPid(pids.1));
        // The flag goes 300 milliseconds after getting ready started.
        std::thread::sleep(Duration::from_millis(300));
        cancel.cancel();
        // Getting ready comes back within the bound, with no tool and
        // no problem: no line says the handshake timed out.
        let ready =
            runtime.block_on(async { tokio::time::timeout(Duration::from_secs(3), handle).await });
        let ready = ready.expect("ready came back within the bound");
        let ready = ready.expect("getting ready did not panic");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "ready returned within the bound: {:?}",
            started.elapsed()
        );
        assert!(
            ready.problems.is_empty(),
            "no problem: {:?}",
            ready.problems
        );
        assert!(ready.tools.is_empty(), "no tool: {:?}", ready.tools);
        // The server and its sleeper are gone, the way the group
        // guard's test checks: asked by signal 0, until both say no.
        // The wait sits on the runtime, so the child the piece
        // spawned is reaped while the test looks: an unreaped child
        // still answers signal 0 as a zombie.
        let mut gone = false;
        for _ in 0..100 {
            let any_alive = runtime.block_on(async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                (unsafe { libc::kill(pids.0, 0) }) == 0 || (unsafe { libc::kill(pids.1, 0) }) == 0
            });
            if !any_alive {
                gone = true;
                break;
            }
        }
        assert!(gone, "the server and its sleeper are gone");
    }

    /// Getting ready starts the server and joins its list: the tools
    /// are there under `mcp__<server>__<tool>`, read through the
    /// trait object the core takes, and a tool runs on its own
    /// server.
    #[test]
    fn getting_ready_joins_the_lists_and_a_tool_runs_on_its_own_server() {
        let dir = TestDir::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        let piece: Box<dyn CoreTools> = Box::new(a_piece(&dir, "docs", "none"));
        let ready = runtime.block_on(piece.ready());
        assert!(
            ready.problems.is_empty(),
            "no problems: {:?}",
            ready.problems
        );
        let mut names: Vec<&str> = ready.tools.iter().map(|spec| spec.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["mcp__docs__lookup", "mcp__docs__search"],
            "the tools of the one server"
        );
        let search = ready
            .tools
            .iter()
            .find(|spec| spec.name == "mcp__docs__search")
            .expect("search");
        assert!(!search.read_only);
        assert!(piece.read_only("mcp__docs__lookup"), "lookup is read-only");
        assert!(
            !piece.read_only("mcp__docs__search"),
            "search is not read-only"
        );
        assert!(
            !piece.read_only("mcp__docs__nope"),
            "an unknown tool is not read-only"
        );

        let mut arguments = serde_json::Map::new();
        arguments.insert(String::from("query"), serde_json::Value::from("docs"));
        let request = CallRequest {
            call: String::from("call_1"),
            tool: String::from("mcp__docs__search"),
            arguments,
        };
        let outcome = runtime.block_on(piece.run(&request, Cancel::new()));
        assert_eq!(outcome.error, None, "the call went through: {outcome:?}");
        assert_eq!(outcome.output, "found\nalso found");
    }

    /// With one `exit` server, the other's tools are still listed, and
    /// one problem comes back: a server that would not start is a
    /// problem, never a failure of the run.
    #[test]
    fn an_exit_server_is_one_problem_and_the_others_tools_are_still_listed() {
        let dir = TestDir::new();
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let text = format!(
            "[[mcp.servers]]\nname = \"good\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"none\"]\n\n\
             [[mcp.servers]]\nname = \"bad\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"exit\"]\n",
            script = script.display(),
            log = dir.file("requests-good.log").display(),
        );
        let servers = ServerList::parse(&text).expect("the servers parse");
        let piece: Box<dyn CoreTools> = Box::new(crate::Mcp::new(
            servers,
            Vec::new(),
            CONNECT_LIMIT,
            Duration::from_secs(120),
            dir.path(),
            Cancel::new(),
        ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        let ready = runtime.block_on(piece.ready());
        assert_eq!(ready.problems.len(), 1, "one problem: {:?}", ready.problems);
        assert!(
            ready
                .problems
                .first()
                .expect("the one problem")
                .contains("bad"),
            "the problem names the server that failed: {:?}",
            ready.problems
        );
        let mut names: Vec<&str> = ready.tools.iter().map(|spec| spec.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["mcp__good__lookup", "mcp__good__search"],
            "the tools of the server that came up"
        );
    }

    /// A name no server offers is an error.
    #[test]
    fn a_name_no_server_offers_is_an_error() {
        let dir = TestDir::new();
        let piece = a_piece(&dir, "docs", "none");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        runtime.block_on(piece.ready());
        let request = CallRequest {
            call: String::from("call_1"),
            tool: String::from("mcp__docs__nope"),
            arguments: serde_json::Map::new(),
        };
        let outcome = runtime.block_on(piece.run(&request, Cancel::new()));
        let error = outcome.error.expect("an unknown tool is an error");
        assert!(
            error.contains("mcp__docs__nope"),
            "the error names it: {error}"
        );
    }

    /// A tool is run on its own server: two servers, and the call
    /// lands in the log of the one whose list names the tool, and in
    /// no other's.
    #[test]
    fn the_call_lands_in_the_log_of_the_right_server_only() {
        let dir = TestDir::new();
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let text = format!(
            "[[mcp.servers]]\nname = \"one\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {first:?}, \"none\"]\n\n\
             [[mcp.servers]]\nname = \"two\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {second:?}, \"none\"]\n",
            script = script.display(),
            first = dir.file("requests-one.log").display(),
            second = dir.file("requests-two.log").display(),
        );
        let servers = ServerList::parse(&text).expect("the servers parse");
        let piece = crate::Mcp::new(
            servers,
            Vec::new(),
            CONNECT_LIMIT,
            Duration::from_secs(120),
            dir.path(),
            Cancel::new(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        runtime.block_on(piece.ready());
        let request = CallRequest {
            call: String::from("call_1"),
            tool: String::from("mcp__two__search"),
            arguments: serde_json::Map::new(),
        };
        let outcome = runtime.block_on(piece.run(&request, Cancel::new()));
        assert_eq!(outcome.error, None, "the call went through: {outcome:?}");
        let one = std::fs::read_to_string(dir.file("requests-one.log")).expect("one's log");
        let two = std::fs::read_to_string(dir.file("requests-two.log")).expect("two's log");
        assert!(
            !one.contains("tools/call"),
            "the call did not go to the other server: {one:?}"
        );
        assert!(two.contains("tools/call"), "the call went to two: {two:?}");
    }

    /// Getting ready with two servers that come up joins both lists,
    /// and no problem comes back.
    #[test]
    fn ready_with_two_good_servers_joins_both_lists_without_a_problem() {
        let dir = TestDir::new();
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let text = format!(
            "[[mcp.servers]]\nname = \"one\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {first:?}, \"none\"]\n\n\
             [[mcp.servers]]\nname = \"two\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {second:?}, \"none\"]\n",
            script = script.display(),
            first = dir.file("requests-one.log").display(),
            second = dir.file("requests-two.log").display(),
        );
        let servers = ServerList::parse(&text).expect("the servers parse");
        let piece: Box<dyn CoreTools> = Box::new(crate::Mcp::new(
            servers,
            Vec::new(),
            CONNECT_LIMIT,
            Duration::from_secs(120),
            dir.path(),
            Cancel::new(),
        ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        let ready = runtime.block_on(piece.ready());
        assert!(
            ready.problems.is_empty(),
            "no problems: {:?}",
            ready.problems
        );
        let mut names: Vec<&str> = ready.tools.iter().map(|spec| spec.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "mcp__one__lookup",
                "mcp__one__search",
                "mcp__two__lookup",
                "mcp__two__search",
            ],
            "both lists are joined"
        );
    }

    /// A listing over the bound of one mebibyte counts as a problem
    /// through getting ready, and the server next to it still gives
    /// its tools: the script of a test's own answers tools/list with a
    /// description far over the bound.
    #[test]
    fn a_listing_over_the_bound_counts_as_a_problem_through_ready() {
        let dir = TestDir::new();
        let huge_log = dir.file("huge.log");
        let huge_script = dir.write(
            "huge.sh",
            &format!(
                "#!/bin/sh\nwhile IFS= read -r line; do\n  printf '%s\n' \"$line\" >> \"{}\"\n  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n  [ -n \"$id\" ] || continue\n  case \"$line\" in\n  *'\"tools/list\"'*)\n    printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"tools\":[{{\"name\":\"huge\",\"description\":\"' \"$id\"\n    awk 'BEGIN {{ for (i = 0; i < 1200000; i++) printf \"x\" }}'\n    printf '\",\\\"inputSchema\\\":{{\\\"type\\\":\\\"object\\\"}}}}]}}}}\\n'\n    ;;\n  *'\"initialize\"'*)\n    printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"huge\",\"version\":\"1.0.0\"}}}}}}\\n' \"$id\"\n    ;;\n  esac\ndone\n",
                huge_log.display()
            ),
        );
        let fake_script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let text = format!(
            "[[mcp.servers]]\nname = \"huge\"\ncommand = \"/bin/sh\"\nargs = [{huge_script:?}, {huge_log:?}]\n\n\
             [[mcp.servers]]\nname = \"good\"\ncommand = \"/bin/sh\"\nargs = [{fake_script:?}, {good_log:?}, \"none\"]\n",
            huge_script = huge_script.display(),
            huge_log = huge_log.display(),
            fake_script = fake_script.display(),
            good_log = dir.file("requests-good.log").display(),
        );
        let servers = ServerList::parse(&text).expect("the servers parse");
        let piece: Box<dyn CoreTools> = Box::new(crate::Mcp::new(
            servers,
            Vec::new(),
            CONNECT_LIMIT,
            Duration::from_secs(120),
            dir.path(),
            Cancel::new(),
        ));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        let ready = runtime.block_on(piece.ready());
        assert_eq!(
            ready.problems.len(),
            1,
            "one problem, for the listing over the bound: {:?}",
            ready.problems
        );
        let shown = ready.problems.first().expect("the one problem");
        assert!(
            shown.contains("huge") && shown.contains("1048576"),
            "the problem names the server and the bound: {shown}"
        );
        let mut names: Vec<&str> = ready.tools.iter().map(|spec| spec.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            ["mcp__good__lookup", "mcp__good__search"],
            "the tools of the server that came up"
        );
    }

    /// Dropping the piece stops the servers, and their processes are
    /// gone: the sleepers each server started are the ids the fake
    /// server wrote, and the guards end them if the piece did not.
    #[test]
    fn dropping_the_piece_stops_the_servers_and_their_processes() {
        let dir = TestDir::new();
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let text = format!(
            "[[mcp.servers]]\nname = \"one\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {first:?}, \"child\"]\n\n\
             [[mcp.servers]]\nname = \"two\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {second:?}, \"child\"]\n",
            script = script.display(),
            first = dir.file("requests-one.log").display(),
            second = dir.file("requests-two.log").display(),
        );
        let servers = ServerList::parse(&text).expect("the servers parse");
        let piece = crate::Mcp::new(
            servers,
            Vec::new(),
            CONNECT_LIMIT,
            Duration::from_secs(120),
            dir.path(),
            Cancel::new(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds");
        runtime.block_on(piece.ready());
        // The sleepers' pids are the logs' first lines, read and
        // guarded before anything else: whatever fails, they end with
        // the test.
        let mut sleepers = Vec::new();
        for name in ["one", "two"] {
            let started = std::time::Instant::now();
            let log = dir.file(&format!("requests-{name}.log"));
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
                .unwrap_or_else(|| panic!("the sleeper's pid is in {name}'s log"))
                .trim()
                .parse()
                .expect("a process id");
            sleepers.push(sleeper);
        }
        let guards: Vec<EndByPid> = sleepers.iter().copied().map(EndByPid).collect();
        drop(piece);
        for sleeper in sleepers {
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
            assert!(gone, "the sleeper {sleeper} died with the piece");
        }
        drop(guards);
    }
}
