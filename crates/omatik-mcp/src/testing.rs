//! The fake MCP server of the tests, built only with the `testing`
//! feature.
//!
//! It is a small `sh` script. A test writes the script to a file,
//! starts it with `/bin/sh`, and names it in `[[mcp.servers]]`. It
//! reads a request at a time from its standard input and answers from
//! a table: `initialize`, `tools/list`, `tools/call`. Every request it
//! gets is appended to its log file, whose path is its first argument,
//! so a test can see what it was asked.
//!
//! Its second argument chooses how it behaves. Nothing: it answers.
//! `exit`: it exits at once. `silent`: it never answers. `image`: a
//! call answers with an image. `slow`: a call answers after some
//! seconds. `big`: a call answers with a text far over the bound of
//! question 62 in `SPEC-mcp.md`. `child`: before it answers anything,
//! it starts a `sleep` that would run for a long time, and writes that
//! process's id to the log file on a line of its own. `hang`: like
//! `child`, with the script's own process id written beside the
//! sleeper's, and then it never answers, as `silent` does. `where`: it
//! writes the directory it runs in first in the log. `env`: it writes
//! the names of its variables first in the log. `die`: it answers the
//! handshake and leaves at the call.
//!
//! It talks to nothing but the test that started it: no port is
//! opened, and its answers are fixed words.

/// The text of the script, as the test writes it to a file.
pub fn script_text() -> String {
    String::from(
        r#"#!/bin/sh
# The fake MCP server of the omatik-mcp tests. The first argument is
# the log file, where every request is appended; the second chooses how
# it behaves: nothing, exit, silent, image, slow, big, child, hang,
# where, env, die.
log="$1"
mode="${2:-}"

case "$mode" in
exit)
  exit 0
  ;;
child)
  # A sleep that would run for a long time, and its process id on a
  # line of its own, first in the log.
  /bin/sleep 3000 &
  echo $! >> "$log"
  ;;
hang)
  # A sleep that would run for a long time, the script's own process
  # id and the sleeper's on lines of their own, first in the log; then
  # no answer, ever.
  /bin/sleep 3000 &
  echo $$ >> "$log"
  echo $! >> "$log"
  ;;
where)
  # The directory the server runs in, first in the log.
  pwd -P >> "$log"
  ;;
env)
  # The names of the variables the server was given, never their
  # values, first in the log.
  env | sed 's/=.*//' | sort >> "$log"
  ;;
esac

while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  case "$mode" in
  silent | hang)
    continue
    ;;
  esac
  # The id the request carries; a line without one is not a request,
  # and gets no answer.
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
  *'"tools/call"'*)
    case "$mode" in
    slow)
      sleep 2
      ;;
    die)
      # The server leaves in the middle of a call: the connection ends
      # with nothing back.
      exit 0
      ;;
    esac
    case "$mode" in
    image)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"image","data":"aGk=","mimeType":"image/png"}]}}\n' "$id"
      ;;
    big)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"BEGIN' "$id"
      awk 'BEGIN { for (i = 0; i < 29990; i++) printf "x" }'
      printf 'END"}]}}\n'
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"found"},{"type":"text","text":"also found"}]}}\n' "$id"
      ;;
    esac
    ;;
  *'"tools/list"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"search","description":"Search the fake docs","inputSchema":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}},{"name":"lookup","description":"Look up one entry","inputSchema":{"type":"object","properties":{"key":{"type":"string"}}},"annotations":{"readOnlyHint":true}}]}}\n' "$id"
    ;;
  *'"initialize"'*)
    printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"fake-mcp","version":"1.0.0"}}}\n' "$id"
    ;;
  esac
done
"#,
    )
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{Receiver, TryRecvError, channel};
    use std::time::{Duration, Instant};

    use crate::testdir::{EndByGroup, EndByPid, TestDir};

    /// How long a test waits for one answer, at most. Long enough for
    /// a loaded machine; short enough that a wrong design fails
    /// instead of hanging.
    const ANSWER_BOUND: Duration = Duration::from_secs(10);

    /// One running fake server: its process, its answers on a channel,
    /// and its standard input.
    struct FakeRun {
        child: Child,
        answers: Receiver<String>,
        stdin: std::process::ChildStdin,
    }

    impl FakeRun {
        /// Starts the script with `/bin/sh`, without rmcp. The log
        /// file's path is the script's first argument, the mode its
        /// second.
        fn start(script: &std::path::Path, log: &std::path::Path, mode: &str) -> Self {
            use std::os::unix::process::CommandExt;

            let mut child = Command::new("/bin/sh")
                .arg(script)
                .arg(log)
                .arg(mode)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                // The fake leads a process group of its own, so the
                // test's group guard ends it and everything it started
                // together.
                .process_group(0)
                .spawn()
                .expect("the fake server starts");
            let stdout = child
                .stdout
                .take()
                .expect("the fake server's standard output is piped");
            let stdin = child
                .stdin
                .take()
                .expect("the fake server's standard input is piped");
            let (sender, receiver) = channel();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if sender.send(line).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            Self {
                child,
                answers: receiver,
                stdin,
            }
        }

        /// Sends one line without waiting for an answer.
        fn send(&mut self, request: &str) {
            self.stdin
                .write_all(request.as_bytes())
                .expect("the request goes out");
            self.stdin.write_all(b"\n").expect("the line ends");
            self.stdin.flush().expect("the request is written");
        }

        /// Sends one request and waits for its answer, within the
        /// bound. None when nothing came.
        fn ask(&mut self, request: &str, bound: Duration) -> Option<String> {
            self.send(request);
            self.answers.recv_timeout(bound).ok()
        }

        /// The script's process id, for the guard that ends it.
        fn pid(&self) -> i32 {
            i32::try_from(self.child.id()).expect("the pid fits an i32")
        }

        /// Whether the script has ended, waited for within the bound.
        fn has_ended(&mut self, bound: Duration) -> bool {
            let started = Instant::now();
            while started.elapsed() < bound {
                if self.child.try_wait().expect("the wait is asked").is_some() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            self.child.try_wait().expect("the wait is asked").is_some()
        }

        /// Drops what the channel holds, so the next `ask` waits for
        /// the next answer alone. A channel with nothing in it is left
        /// alone at once.
        fn drain(&self) {
            loop {
                match self.answers.try_recv() {
                    Ok(_) => continue,
                    Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return,
                }
            }
        }
    }

    /// Starts the fake server in a fresh directory, and the guard that
    /// ends it: the server leads a process group of its own, and the
    /// guard kills that group by the server's own pid, made before any
    /// assert of the test. A failing assert leaves no server behind,
    /// and nothing the server started either - even a test that never
    /// learned a sleeper's pid.
    fn started(dir: &TestDir, mode: &str) -> (FakeRun, EndByGroup, std::path::PathBuf) {
        let script = dir.write("fake-mcp.sh", &super::script_text());
        let log = dir.file("requests.log");
        let run = FakeRun::start(&script, &log, mode);
        let guard = EndByGroup(run.pid());
        (run, guard, log)
    }

    /// The `initialize` request a test asks first.
    fn an_initialize(id: u64) -> String {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"initialize\",\
             \"params\":{{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{{}},\
             \"clientInfo\":{{\"name\":\"omatik-test\",\"version\":\"0.0.0\"}}}}}}"
        )
    }

    /// A `tools/list` request with an id of the test's choosing, so
    /// the echo of whatever the number is seen.
    fn a_tools_list(id: u64) -> String {
        format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/list\"}}")
    }

    /// A `tools/call` request for `search`.
    fn a_call(id: u64) -> String {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\
             \"params\":{{\"name\":\"search\",\"arguments\":{{\"query\":\"docs\"}}}}}}"
        )
    }

    /// An `initialize` request gets an answer whose protocol version
    /// is `2025-11-25`; `tools/list` gets the two tools, `lookup`
    /// marked read-only; `tools/call` gets `found`.
    #[test]
    fn the_table_answers_initialize_tools_list_and_call() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "none");

        let answer = run.ask(&an_initialize(0), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        assert_eq!(
            given
                .get("result")
                .and_then(|result| result.get("protocolVersion"))
                .and_then(serde_json::Value::as_str),
            Some("2025-11-25"),
            "the protocol version of the answer: {given}"
        );

        let answer = run.ask(&a_tools_list(1), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        let tools = given
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(serde_json::Value::as_array)
            .expect("the two tools");
        assert_eq!(tools.len(), 2, "the two tools: {given}");
        assert_eq!(
            tools
                .first()
                .and_then(|tool| tool.get("name"))
                .and_then(serde_json::Value::as_str),
            Some("search")
        );
        let lookup = tools.get(1).expect("the second tool");
        assert_eq!(
            lookup.get("name").and_then(serde_json::Value::as_str),
            Some("lookup")
        );
        assert_eq!(
            lookup
                .get("annotations")
                .and_then(|annotations| annotations.get("readOnlyHint"))
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "lookup is marked read-only: {lookup}"
        );
        assert!(
            tools
                .first()
                .expect("the first tool")
                .get("annotations")
                .is_none(),
            "search carries no read-only mark"
        );

        let answer = run.ask(&a_call(2), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        let text = given
            .get("result")
            .and_then(|result| result.get("content"))
            .and_then(serde_json::Value::as_array)
            .and_then(|content| content.first())
            .and_then(|part| part.get("text"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(text, Some("found"), "the call is answered: {given}");

        drop(guard);
    }

    /// The request's id comes back in its answer, whatever the number;
    /// and a line that is not a request gets no answer.
    #[test]
    fn the_id_comes_back_and_a_line_that_is_not_a_request_gets_no_answer() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "none");

        let answer = run
            .ask(&a_tools_list(4242), ANSWER_BOUND)
            .expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        assert_eq!(
            given.get("id").and_then(serde_json::Value::as_u64),
            Some(4242),
            "whatever the number comes back: {given}"
        );

        // A notification has no id, and garbage is not JSON: neither
        // gets an answer, and the next request's answer carries the
        // next request's id alone.
        run.send("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}");
        run.drain();
        let answer = run.ask(&a_tools_list(7), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        assert_eq!(
            given.get("id").and_then(serde_json::Value::as_u64),
            Some(7),
            "the notification got no answer: {given}"
        );

        run.send("hello");
        run.drain();
        let answer = run.ask(&a_tools_list(8), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        assert_eq!(
            given.get("id").and_then(serde_json::Value::as_u64),
            Some(8),
            "the garbage got no answer: {given}"
        );

        drop(guard);
    }

    /// Every request the script gets is in the log file, in the order
    /// they were asked.
    #[test]
    fn every_request_is_in_the_log_file() {
        let dir = TestDir::new();
        let (mut run, guard, log) = started(&dir, "none");
        let first = an_initialize(0);
        let second = a_tools_list(1);
        let third = a_call(2);
        for request in [&first, &second, &third] {
            run.ask(request, ANSWER_BOUND).expect("an answer");
        }
        drop(guard);
        let written = std::fs::read_to_string(&log).expect("the log is written");
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "the three requests, and nothing more: {written:?}"
        );
        assert_eq!(lines.first().copied(), Some(first.as_str()));
        assert_eq!(lines.get(1).copied(), Some(second.as_str()));
        assert_eq!(lines.get(2).copied(), Some(third.as_str()));
    }

    /// With `exit`, the script ends at once.
    #[test]
    fn with_exit_the_script_ends_at_once() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "exit");
        assert!(
            run.has_ended(Duration::from_secs(5)),
            "the script exits at once"
        );
        drop(guard);
    }

    /// With `silent`, the script answers nothing within the second
    /// the test waits — a hold of one second, with the handshake's
    /// own 30-second limit far beyond it, is what "never answers"
    /// stands for here; nothing pins the whole of that limit.
    #[test]
    fn with_silent_the_script_never_answers() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "silent");
        let answer = run.ask(&a_tools_list(1), Duration::from_secs(1));
        assert!(answer.is_none(), "no answer within the wait: {answer:?}");
        drop(guard);
    }

    /// With `image`, a call is answered with an image.
    #[test]
    fn with_image_a_call_is_answered_with_an_image() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "image");
        let answer = run.ask(&a_call(3), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        let part = given
            .get("result")
            .and_then(|result| result.get("content"))
            .and_then(serde_json::Value::as_array)
            .and_then(|content| content.first())
            .expect("one part of content");
        assert_eq!(
            part.get("type").and_then(serde_json::Value::as_str),
            Some("image"),
            "the part is an image: {given}"
        );
        assert_eq!(
            part.get("mimeType").and_then(serde_json::Value::as_str),
            Some("image/png")
        );
        drop(guard);
    }

    /// With `slow`, a call is answered after some seconds, not at
    /// once.
    #[test]
    fn with_slow_a_call_is_answered_after_some_seconds() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "slow");
        let started = Instant::now();
        let answer = run.ask(&a_call(4), ANSWER_BOUND).expect("an answer");
        assert!(
            started.elapsed() >= Duration::from_millis(1_500),
            "the answer was slow, not at once: {:?}",
            started.elapsed()
        );
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        assert!(given.get("result").is_some(), "an answer came: {given}");
        drop(guard);
    }

    /// With `big`, a call is answered with a text far over the bound
    /// of question 62: thirty thousand characters.
    #[test]
    fn with_big_a_call_is_answered_with_a_text_far_over_the_bound() {
        let dir = TestDir::new();
        let (mut run, guard, _log) = started(&dir, "big");
        let answer = run.ask(&a_call(5), ANSWER_BOUND).expect("an answer");
        let given: serde_json::Value =
            serde_json::from_str(answer.trim()).expect("the answer is one JSON object");
        let text = given
            .get("result")
            .and_then(|result| result.get("content"))
            .and_then(serde_json::Value::as_array)
            .and_then(|content| content.first())
            .and_then(|part| part.get("text"))
            .and_then(serde_json::Value::as_str)
            .expect("one text part");
        // BEGIN, 29,990 x's, END: 29,998 characters, far over the
        // 20,000 bound, and the two ends tell apart.
        assert_eq!(text.chars().count(), 29_998, "far over the 20,000 bound");
        assert!(text.starts_with("BEGIN"), "the payload has a first end");
        assert!(text.ends_with("END"), "the payload has a last end");
        drop(guard);
    }

    /// With `child`, the script starts a long sleep before it answers
    /// anything: the log's first line parses as a process id, and the
    /// guard ends that process whenever the test ends. That the pid is
    /// the sleeper's own is how the script is written (`echo $!`
    /// before the read loop), not something a pid can prove - another
    /// process's number parses the same way.
    #[test]
    fn with_child_the_sleeper_pid_is_the_first_line_of_the_log() {
        let dir = TestDir::new();
        let (_run, guard, log) = started(&dir, "child");
        let started = Instant::now();
        let mut pid_line = None;
        while started.elapsed() < ANSWER_BOUND {
            if let Ok(written) = std::fs::read_to_string(&log)
                && let Some(line) = written.lines().next()
            {
                pid_line = Some(line.to_owned());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let pid_line = pid_line.expect("the sleeper's process id is written");
        let sleeper: i32 = pid_line.trim().parse().expect("a process id");
        let _ends_the_sleeper = EndByPid(sleeper);
        drop(guard);
    }

    /// The group guard reaches what the server left, where a guard
    /// that kills by one pid does not: a `sleep` of the script's own
    /// survives the script's death, and dies with the group's kill.
    /// The pids come from the spawn and the log, never from `ps`.
    #[test]
    fn the_group_guard_reaches_a_sleep_a_pid_kill_misses() {
        let dir = TestDir::new();
        let (mut run, _guard, log) = started(&dir, "child");
        let started = Instant::now();
        let mut pid_line = None;
        while started.elapsed() < ANSWER_BOUND {
            if let Ok(written) = std::fs::read_to_string(&log)
                && let Some(line) = written.lines().next()
            {
                pid_line = Some(line.to_owned());
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let sleeper: i32 = pid_line
            .expect("the sleeper's process id is written")
            .trim()
            .parse()
            .expect("a process id");
        let script_pid = run.pid();
        // A guard that kills by one pid: the script dies, its sleep
        // does not.
        drop(EndByPid(script_pid));
        run.child.wait().expect("the script is waited for");
        // SAFETY: asking the system whether process `sleeper` exists;
        // signal 0 changes nothing.
        let alive_after_pid_kill = unsafe { libc::kill(sleeper, 0) } == 0;
        // The group guard: the group's number is the script's pid, and
        // the sleep is in it.
        drop(EndByGroup(script_pid));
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
        assert!(
            alive_after_pid_kill,
            "the sleep outlived the script, which is the point"
        );
        assert!(gone, "the group guard ended the sleep");
    }
}
