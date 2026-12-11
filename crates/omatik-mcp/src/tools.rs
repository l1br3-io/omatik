//! rmcp tools to the core's tool type, and results back.
//!
//! What a server sends is untrusted input. The bound of one mebibyte
//! per message is kept at this crate's layer, after rmcp parsed the
//! line: rmcp reads a child server's line with a limit of 16 MiB of
//! its own, and 3.12.1 gives no way to lower it, so one message can
//! make omatik hold that much before this crate sees it. Over HTTP the
//! transport's two size limits are set to one mebibyte. Within the
//! crate, a listing over the bound is refused, and a result of any
//! size reaches the model as its first and last 10,000 characters
//! only. Every field is taken as it came, never guessed.
//!
//! The two clippy warnings of `SPEC.md` stand here: a slice is never
//! indexed without a bound, and arithmetic never wraps silently.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use std::time::Duration;

use omatik_core::adapter::ToolSpec;
use rmcp::model::Tool;

/// The most bytes a listing of tools may take: a message may hold 1
/// MiB, and all of it would go to the model without this (SPEC-mcp.md,
/// question 62). The bound is kept here, after rmcp parsed the line;
/// see the comment at the top of this file.
pub(crate) const MAX_MESSAGE_BYTES: usize = 1_024 * 1_024;

/// What went wrong with what a server offered or answered. Every one
/// of these is a problem or an error of that server, never a failure
/// of the run.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub(crate) enum ToolsError {
    /// Server `{server}`: a message over the bound was refused.
    #[error(
        "server `{server}`: a message over the bound of {max} bytes is refused, \
         and this one was over it"
    )]
    MessageTooBig {
        /// The server, by its name.
        server: String,
        /// The bound the message went over.
        max: usize,
    },
    /// Server `{server}`: the ask failed, or no answer came within the
    /// limit.
    #[error("server `{server}`: {cause}")]
    AskFailed {
        /// The server, by its name.
        server: String,
        /// What rmcp said, or the limit that ended the wait.
        cause: String,
    },
}

/// A tool of rmcp to a tool spec of the core: the name
/// `mcp__<server>__<tool>`, the description and the JSON schema the
/// server gave, and the read-only flag from `readOnlyHint` in the
/// tool's annotations. A tool without the mark is not read-only. A
/// tool whose name in omatik is one the model's API refuses is left
/// out, and the problems name the server, the tool, and the rule
/// (SPEC-mcp.md, question 69); the rest stay.
///
/// # Errors
/// When the listing as a whole is over the message bound: the whole
/// listing is one message from the server, and it is refused.
pub(crate) fn tool_specs(
    server: &str,
    tools: &[Tool],
) -> Result<(Vec<ToolSpec>, Vec<String>), ToolsError> {
    let mut bytes = 0_usize;
    for tool in tools {
        // One separator byte per tool, so the count of the message's
        // payload is not understated by the envelope it travels in.
        let written = serde_json::to_vec(tool).map_or(usize::MAX, |written| written.len());
        bytes = bytes.saturating_add(written).saturating_add(1);
    }
    if bytes > MAX_MESSAGE_BYTES {
        return Err(ToolsError::MessageTooBig {
            server: server.to_owned(),
            max: MAX_MESSAGE_BYTES,
        });
    }
    let mut specs = Vec::new();
    let mut problems = Vec::new();
    for tool in tools {
        // The router (`route_of` in `lib.rs`) splits at the first `__`
        // after the `mcp__` prefix and refuses an empty tool, so a
        // call of `mcp__<server>__` would come back as no server
        // offers it: a tool with an empty name is left out. That is
        // the only name the router cannot reach: a tool whose own
        // name ends with `__` (say `get__`, composed
        // `mcp__docs__get__`) splits into server and tool, and its
        // call goes through.
        if tool.name.is_empty() {
            problems.push(format!(
                "server `{server}`: a tool with an empty name is left out: the name \
                 omatik gives it, `mcp__{server}__`, leaves an empty tool name after \
                 the `__` of the prefix"
            ));
            continue;
        }
        let name = format!("mcp__{server}__{}", tool.name);
        if let Some(rule) = name_rule_broken(&name) {
            problems.push(format!(
                "server `{server}`: the tool `{}` is left out: the name omatik gives it, \
                 `{name}`, {rule}",
                tool.name
            ));
            continue;
        }
        specs.push(ToolSpec {
            name,
            description: tool
                .description
                .as_ref()
                .map_or(String::new(), |description| description.to_string()),
            schema: serde_json::Value::Object((*tool.input_schema).clone()),
            read_only: tool
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint)
                .unwrap_or(false),
        });
    }
    Ok((specs, problems))
}

/// The rule of the model's API a tool's name in omatik breaks, if
/// any: at most 64 characters, and only ASCII letters, digits, `-`
/// and `_` (SPEC-mcp.md, question 69). One such tool would make every
/// request of the run fail there, with an error that named neither
/// the server nor the tool.
fn name_rule_broken(name: &str) -> Option<&'static str> {
    if name.chars().count() > 64 {
        Some("is over the 64 characters the model's API takes in a name")
    } else if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(
            "holds a character outside the ASCII letters, digits, `-` and `_` \
             the model's API takes in a name",
        )
    } else {
        None
    }
}

/// How many characters of a result are kept from the start.
pub(crate) const OUTPUT_HEAD_CHARS: usize = 10_000;

/// How many characters of a result are kept from the end.
pub(crate) const OUTPUT_TAIL_CHARS: usize = 10_000;

/// How many characters of a result are over the caps.
const OUTPUT_CAP_CHARS: usize = OUTPUT_HEAD_CHARS + OUTPUT_TAIL_CHARS;

/// How many bytes the tail keeps at most: ten thousand characters
/// never take more than this, and the three slack bytes keep the last
/// whole character of the window when the front is trimmed.
const TAIL_BYTE_CAP: usize = OUTPUT_TAIL_CHARS.saturating_mul(4).saturating_add(3);

/// What is kept of one result: the first ten thousand characters, the
/// last ten thousand, and the count of everything.
///
/// A third copy of the keeper: one is in `crates/omatik-tools/src/
/// shell.rs` (`OUTPUT_HEAD_CHARS`, `OUTPUT_TAIL_CHARS`, the
/// `OutputKeeper` and its note of the cut of the same shape) and one
/// in `crates/omatik-hooks/src/run.rs` (the same names): this crate
/// depends on no other adapter (SPEC-mcp.md, "Safety"), so the keeper
/// is repeated here. What it feeds on differs: a server's answer
/// arrives whole (rmcp parsed the message before this crate saw it),
/// so the keeper is fed text parts, not byte chunks.
struct OutputKeeper {
    /// The first characters, as they came.
    head: String,
    /// How many characters the head holds.
    head_chars: usize,
    /// The last characters, as bytes, always cut on character
    /// boundaries.
    tail: String,
    /// Characters seen, over the caps included.
    total: usize,
}

impl OutputKeeper {
    fn new() -> Self {
        Self {
            head: String::new(),
            head_chars: 0,
            tail: String::new(),
            total: 0,
        }
    }

    /// Takes one run of text. Plain one-byte-character runs move in
    /// bulk; anything else goes character by character.
    fn push_str(&mut self, text: &str) {
        if text.is_ascii() {
            self.total = self.total.saturating_add(text.len());
            if self.head_chars < OUTPUT_HEAD_CHARS {
                let room = OUTPUT_HEAD_CHARS.saturating_sub(self.head_chars);
                let (fits, rest) = text.split_at(room.min(text.len()));
                self.head.push_str(fits);
                self.head_chars = self.head_chars.saturating_add(fits.len());
                self.push_tail(rest);
            } else {
                self.push_tail(text);
            }
        } else {
            for character in text.chars() {
                self.push_char(character);
            }
        }
    }

    /// Takes one character.
    fn push_char(&mut self, character: char) {
        self.total = self.total.saturating_add(1);
        if self.head_chars < OUTPUT_HEAD_CHARS {
            self.head.push(character);
            self.head_chars = self.head_chars.saturating_add(1);
        } else {
            let mut encoded = [0u8; 4];
            self.push_tail(character.encode_utf8(&mut encoded));
        }
    }

    /// Appends to the tail and trims its front, so it holds the last
    /// characters and nothing more.
    fn push_tail(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.tail.push_str(text);
        let over = self.tail.len().saturating_sub(TAIL_BYTE_CAP);
        if over > 0 {
            let mut drop = over;
            while drop < self.tail.len() && !self.tail.is_char_boundary(drop) {
                drop = drop.saturating_add(1);
            }
            self.tail.drain(..drop);
        }
    }

    /// The text: everything under the caps, or the head, the note, and
    /// the tail when the caps cut. The flag says whether they cut.
    fn finish(self) -> (String, bool) {
        if self.total <= OUTPUT_CAP_CHARS {
            let mut body = self.head;
            body.push_str(&self.tail);
            (body, false)
        } else {
            let cut = self.total.saturating_sub(OUTPUT_CAP_CHARS);
            let skip = self.tail.chars().count().saturating_sub(OUTPUT_TAIL_CHARS);
            let tail: String = self.tail.chars().skip(skip).collect();
            (
                format!("{}\n[..., {cut} characters cut, ...]\n{tail}", self.head),
                true,
            )
        }
    }
}

/// The text of one content part: the part's own text, or a short line
/// in its place, because omatik has no image input (SPEC-mcp.md, "The
/// tools").
fn part_text(part: &rmcp::model::ContentBlock) -> String {
    match part {
        rmcp::model::ContentBlock::Text(text) => text.text.clone(),
        rmcp::model::ContentBlock::Image(image) => {
            format!("[an image of {}, not shown]", image.mime_type)
        }
        rmcp::model::ContentBlock::Audio(audio) => {
            format!("[an audio clip of {}, not shown]", audio.mime_type)
        }
        rmcp::model::ContentBlock::Resource(resource) => {
            format!("[a resource at {}, not shown]", uri_of(&resource.resource))
        }
        rmcp::model::ContentBlock::ResourceLink(link) => {
            format!("[a link to {}, not shown]", link.uri)
        }
        // The union is non-exhaustive: a block the protocol adds later
        // is a short line in its place, like any other.
        _ => String::from("[a part of no kind omatik knows, not shown]"),
    }
}

/// The address of a resource, whatever shape it came in.
fn uri_of(resource: &rmcp::model::ResourceContents) -> &str {
    match resource {
        rmcp::model::ResourceContents::TextResourceContents { uri, .. } => uri,
        rmcp::model::ResourceContents::BlobResourceContents { uri, .. } => uri,
        // The enum is non-exhaustive: an address it adds later is
        // spelled unknown, never guessed.
        _ => "unknown",
    }
}

/// Asks a connected server to run one of its tools, with the arguments
/// the model gave, within the handed-in limit. The run's cancel flag
/// is looked at while the call waits: when it is set, the call ends at
/// once. Whatever comes back - an answer, a server error, a limit, a
/// cancel - comes back as one outcome of the core, never a failure of
/// the run.
pub(crate) async fn call_tool(
    connected: &crate::connect::ConnectedServer,
    tool: &str,
    arguments: serde_json::Map<String, serde_json::Value>,
    call_limit: Duration,
    cancel: &omatik_core::adapter::Cancel,
) -> omatik_core::adapter::ToolOutcome {
    let started = std::time::Instant::now();
    let mut params = rmcp::model::CallToolRequestParams::new(tool.to_owned());
    params.arguments = Some(arguments);
    let call = connected.peer().call_tool(params);
    tokio::select! {
        result = tokio::time::timeout(call_limit, call) => {
            let duration_ms = elapsed_ms(&started);
            match result {
                Ok(Ok(answer)) => {
                    let mut outcome = outcome_from_result(answer);
                    outcome.duration_ms = duration_ms;
                    outcome
                }
                Ok(Err(error)) => omatik_core::adapter::ToolOutcome {
                    output: String::new(),
                    error: Some(format!("the server failed: {error}")),
                    duration_ms,
                    truncated: false,
                },
                Err(_limit_over) => omatik_core::adapter::ToolOutcome {
                    output: String::new(),
                    error: Some(format!(
                        "the tool call timed out after {} seconds",
                        call_limit.as_secs()
                    )),
                    duration_ms,
                    truncated: false,
                },
            }
        }
        _ = watch_cancel(cancel) => omatik_core::adapter::ToolOutcome {
            output: String::new(),
            error: Some(String::from("the run was cancelled")),
            duration_ms: elapsed_ms(&started),
            truncated: false,
        },
    }
}

/// Looks at the run's cancel flag, over and over, while the call
/// waits. The core's `Cancel` is a flag, not a signal, so the watching
/// is a poll; the slice is short enough that a cancel lands at once,
/// and long enough that the wait costs nothing.
pub(crate) async fn watch_cancel(cancel: &omatik_core::adapter::Cancel) {
    loop {
        if cancel.is_cancelled() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// How long since `started`, in milliseconds. A wait longer than a
/// u64 holds is beyond absurd; the answer is the largest number then.
fn elapsed_ms(started: &std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// One answer of the server to one outcome of the core: the text
/// parts are joined with a line break between them, anything else is
/// a short line in its place, and the whole of it is kept within the
/// caps, an error as much as an answer, and the outcome says when the
/// caps cut. A server that said its result is an error says so as the
/// tool's error text, and not as output: the model gets one of the
/// two. Structured content beside the parts (question 68 in
/// `SPEC-mcp.md`) comes along only when there is no text part: then
/// the model gets the JSON as one line of text.
fn outcome_from_result(answer: rmcp::model::CallToolResult) -> omatik_core::adapter::ToolOutcome {
    let mut keeper = OutputKeeper::new();
    let mut saw_text = false;
    for (position, part) in answer.content.iter().enumerate() {
        if matches!(part, rmcp::model::ContentBlock::Text(_)) {
            saw_text = true;
        }
        if position > 0 {
            keeper.push_str("\n");
        }
        keeper.push_str(&part_text(part));
    }
    if let Some(structured) = &answer.structured_content
        && !saw_text
    {
        // The JSON is one line, as serde_json writes it compactly.
        // Beside short lines it follows them; with nothing before it,
        // it is the whole answer.
        if !answer.content.is_empty() {
            keeper.push_str("\n");
        }
        keeper.push_str(&serde_json::to_string(structured).unwrap_or_default());
    }
    let (body, truncated) = keeper.finish();
    if answer.is_error == Some(true) {
        omatik_core::adapter::ToolOutcome {
            output: String::new(),
            error: Some(body),
            duration_ms: 0,
            truncated,
        }
    } else {
        omatik_core::adapter::ToolOutcome {
            output: body,
            error: None,
            duration_ms: 0,
            truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MAX_MESSAGE_BYTES;
    use crate::config::ServerList;
    use crate::testdir::{EndByPid, TestDir};
    use omatik_core::adapter::ToolSpec;
    use std::time::Duration;

    /// The runtime one test holds: the service a connect spawns lives
    /// only while the runtime that polled it lives, so every step of a
    /// test - connect, listings, calls, stops - runs on one runtime.
    fn a_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds")
    }

    /// A connected fake server of the mode a test names.
    async fn connected(dir: &TestDir, name: &str, mode: &str) -> crate::connect::ConnectedServer {
        let script = dir.write("fake-mcp.sh", &crate::testing::script_text());
        let log = dir.file(&format!("requests-{name}.log"));
        let text = format!(
            "[[mcp.servers]]\nname = \"{name}\"\ncommand = \"/bin/sh\"\nargs = [{script:?}, {log:?}, \"{mode}\"]\n",
            script = script.display(),
            log = log.display(),
        );
        let server = ServerList::parse(&text)
            .expect("the server parses")
            .servers()
            .first()
            .expect("the one server")
            .clone();
        crate::connect::connect(&server, &[], Duration::from_secs(10), dir.path())
            .await
            .expect("the server answers")
    }

    /// Two fake servers: their tools are listed under
    /// `mcp__<server>__<tool>`, each with the description and the
    /// schema its server gave.
    #[test]
    fn two_servers_tools_are_listed_under_their_own_names() {
        let dir = TestDir::new();
        let (specs, problems) = a_runtime().block_on(async {
            let first = connected(&dir, "docs", "none").await;
            let first_guard = EndByPid(first.pid().expect("the pid is known"));
            let second = connected(&dir, "remote", "none").await;
            let second_guard = EndByPid(second.pid().expect("the pid is known"));
            let mut all = crate::connect::list_tools(&first, "docs", Duration::from_secs(5))
                .await
                .expect("the first listing");
            all.0.extend(
                crate::connect::list_tools(&second, "remote", Duration::from_secs(5))
                    .await
                    .expect("the second listing")
                    .0,
            );
            first.stop().await;
            second.stop().await;
            drop(first_guard);
            drop(second_guard);
            all
        });
        assert!(problems.is_empty(), "nothing is left out: {problems:?}");
        let mut names: Vec<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "mcp__docs__lookup",
                "mcp__docs__search",
                "mcp__remote__lookup",
                "mcp__remote__search",
            ],
            "every tool under its own server's name"
        );
        let search = specs
            .iter()
            .find(|spec| spec.name == "mcp__docs__search")
            .expect("docs' search");
        assert_eq!(search.description, "Search the fake docs");
        let query = search
            .schema
            .get("properties")
            .and_then(|properties| properties.get("query"))
            .expect("the schema the server gave");
        assert_eq!(query.get("type"), Some(&serde_json::Value::from("string")));
        let lookup = specs
            .iter()
            .find(|spec| spec.name == "mcp__docs__lookup")
            .expect("docs' lookup");
        assert_eq!(lookup.description, "Look up one entry");
        let key = lookup
            .schema
            .get("properties")
            .and_then(|properties| properties.get("key"))
            .expect("the schema the server gave lookup");
        assert_eq!(key.get("type"), Some(&serde_json::Value::from("string")));
    }

    /// `lookup` carries the read-only mark its server gave, and
    /// `search` does not: a tool without the mark is not read-only.
    #[test]
    fn lookup_is_read_only_and_search_is_not() {
        let dir = TestDir::new();
        let (specs, problems) = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "none").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let specs = crate::connect::list_tools(&server, "docs", Duration::from_secs(5))
                .await
                .expect("the listing");
            server.stop().await;
            drop(guard);
            specs
        });
        assert!(problems.is_empty(), "nothing is left out: {problems:?}");
        let lookup = specs
            .iter()
            .find(|spec| spec.name == "mcp__docs__lookup")
            .expect("lookup");
        assert!(lookup.read_only, "the server marked lookup read-only");
        let search = specs
            .iter()
            .find(|spec| spec.name == "mcp__docs__search")
            .expect("search");
        assert!(!search.read_only, "search carries no mark");
    }

    /// A message over the bound of question 62 in `SPEC-mcp.md` is
    /// refused: one listing of more than 1 MiB is an error that names
    /// the server and the bound, whatever the tools in it say. The
    /// listing a server sends is untrusted input.
    #[test]
    fn a_listing_over_the_message_bound_is_refused() {
        // The struct is non-exhaustive to its crate: built by its
        // default and filled by field.
        let mut huge = rmcp::model::Tool::default();
        huge.name = "search".into();
        huge.description = Some("x".repeat(MAX_MESSAGE_BYTES + 1).into());
        let error =
            super::tool_specs("docs", &[huge]).expect_err("a listing over the bound is refused");
        let shown = error.to_string();
        assert!(shown.contains("docs"), "the server is named: {shown}");
        assert!(
            shown.contains(&MAX_MESSAGE_BYTES.to_string()),
            "the bound is named: {shown}"
        );
    }

    /// A tool whose serialized listing sits under the bound is taken:
    /// the bound is about the size, and nothing else is turned away.
    #[test]
    fn a_listing_under_the_bound_is_taken() {
        let mut small = rmcp::model::Tool::default();
        small.name = "search".into();
        small.description = Some("small".into());
        let (specs, problems): (Vec<ToolSpec>, Vec<String>) =
            super::tool_specs("docs", &[small]).expect("under the bound");
        assert!(problems.is_empty(), "nothing is left out: {problems:?}");
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs.first().expect("the one spec").name,
            "mcp__docs__search"
        );
    }

    /// A tool whose name in omatik is over the 64 characters the
    /// model's API takes in a name is left out, and a problem names
    /// the server, the tool, and the rule (question 69 in
    /// `SPEC-mcp.md`).
    #[test]
    fn a_tool_whose_name_is_over_64_characters_is_left_out() {
        let mut long = rmcp::model::Tool::default();
        // mcp__docs__ is 11 characters; 70 more go over 64.
        long.name = "a".repeat(70).into();
        long.description = Some("small".into());
        let (specs, problems) =
            super::tool_specs("docs", &[long]).expect("the listing itself is taken");
        assert!(specs.is_empty(), "the tool is left out: {specs:?}");
        assert_eq!(problems.len(), 1, "one problem: {problems:?}");
        let shown = problems.first().expect("the one problem");
        assert!(shown.contains("docs"), "the server is named: {shown}");
        assert!(
            shown.contains(&"a".repeat(70)),
            "the tool is named: {shown}"
        );
        assert!(shown.contains("64"), "the rule is named: {shown}");
    }

    /// A tool whose name in omatik holds a character outside ASCII
    /// letters, digits, `-` and `_` is left out, with a problem that
    /// names the rule.
    #[test]
    fn a_tool_whose_name_holds_a_character_outside_the_set_is_left_out() {
        let mut odd = rmcp::model::Tool::default();
        odd.name = "search engine".into();
        let (specs, problems) =
            super::tool_specs("docs", &[odd]).expect("the listing itself is taken");
        assert!(specs.is_empty(), "the tool is left out: {specs:?}");
        assert_eq!(problems.len(), 1, "one problem: {problems:?}");
        assert!(
            problems.first().expect("the one problem").contains("ASCII"),
            "the rule is named: {problems:?}"
        );
    }

    /// A name of exactly 64 characters stays: the bound is the most
    /// the API takes, and 64 is within it.
    #[test]
    fn a_name_of_exactly_64_characters_stays() {
        let mut exact = rmcp::model::Tool::default();
        // mcp__docs__ is 11 characters; 53 more make 64.
        exact.name = "a".repeat(53).into();
        exact.description = Some("small".into());
        let (specs, problems) = super::tool_specs("docs", &[exact]).expect("the listing is taken");
        assert!(problems.is_empty(), "nothing is refused: {problems:?}");
        assert_eq!(specs.len(), 1, "the tool stays");
    }

    /// The bound is exact: a listing of exactly the bound is taken,
    /// and one byte more is refused.
    #[test]
    fn a_listing_of_exactly_the_bound_is_taken_and_one_byte_more_is_refused() {
        // The bytes of one tool with an empty description, so the
        // test can fill a description up to the bound exactly. One
        // separator byte is counted with each tool.
        let base = {
            let mut tool = rmcp::model::Tool::default();
            tool.name = "search".into();
            tool.description = Some(String::new().into());
            serde_json::to_vec(&tool)
                .expect("the tool serializes")
                .len()
        };
        let fill = MAX_MESSAGE_BYTES.saturating_sub(1).saturating_sub(base);
        let mut exact = rmcp::model::Tool::default();
        exact.name = "search".into();
        exact.description = Some("x".repeat(fill).into());
        let (specs, problems) =
            super::tool_specs("docs", &[exact]).expect("a listing at the bound is taken");
        assert!(problems.is_empty(), "nothing is left out: {problems:?}");
        assert_eq!(specs.len(), 1, "the tool at the bound stays");

        let mut over = rmcp::model::Tool::default();
        over.name = "search".into();
        over.description = Some("x".repeat(fill.saturating_add(1)).into());
        let error = super::tool_specs("docs", &[over]).expect_err("one byte more is refused");
        assert!(
            error.to_string().contains(&MAX_MESSAGE_BYTES.to_string()),
            "the error names the bound: {error}"
        );
    }

    /// A tool whose name is empty is left out, with a problem: its
    /// name in omatik would be `mcp__<server>__`, which no call can
    /// reach - the router splits at the first `__` after the prefix
    /// and refuses an empty tool.
    #[test]
    fn a_tool_with_an_empty_name_is_left_out() {
        let mut empty = rmcp::model::Tool::default();
        empty.name = "".into();
        empty.description = Some("small".into());
        let (specs, problems) =
            super::tool_specs("docs", &[empty]).expect("the listing itself is taken");
        assert!(specs.is_empty(), "the tool is left out: {specs:?}");
        assert_eq!(problems.len(), 1, "one problem: {problems:?}");
        let shown = problems.first().expect("the one problem");
        assert!(shown.contains("docs"), "the server is named: {shown}");
        assert!(shown.contains("empty"), "the rule is named: {shown}");
    }

    /// A tool whose own name ends with `__` is listed: its name in
    /// omatik is `mcp__docs__get__`, and the router splits at the
    /// first `__` after the prefix, so a call reaches the tool
    /// `get__`. Only the empty name is unreachable.
    #[test]
    fn a_tool_whose_own_name_ends_with_two_underscores_is_listed() {
        let mut trailing = rmcp::model::Tool::default();
        trailing.name = "get__".into();
        trailing.description = Some("small".into());
        let (specs, problems) =
            super::tool_specs("docs", &[trailing]).expect("the listing itself is taken");
        assert!(
            problems.is_empty(),
            "nothing about the name is refused: {problems:?}"
        );
        assert_eq!(specs.len(), 1, "the tool is listed: {specs:?}");
        assert_eq!(
            specs.first().expect("the one tool").name,
            "mcp__docs__get__",
            "the name as the model spells it"
        );
    }

    /// A call of `search` goes to the server with the arguments the
    /// model gave, and the two text parts of the answer come back
    /// joined, with a line break between them.
    #[test]
    fn a_call_returns_found_and_two_text_parts_are_joined() {
        let dir = TestDir::new();
        let outcome = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "none").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let mut arguments = serde_json::Map::new();
            arguments.insert(
                String::from("query"),
                serde_json::Value::from("the query the model gave"),
            );
            let outcome = super::call_tool(
                &server,
                "search",
                arguments,
                Duration::from_secs(120),
                &omatik_core::adapter::Cancel::new(),
            )
            .await;
            server.stop().await;
            drop(guard);
            outcome
        });
        assert_eq!(outcome.error, None, "nothing went wrong: {outcome:?}");
        assert!(!outcome.truncated, "nothing was cut: {outcome:?}");
        assert_eq!(outcome.output, "found\nalso found", "the parts are joined");
    }

    /// With `image`, a part that is not text becomes a short line of
    /// text in its place.
    #[test]
    fn an_image_becomes_a_short_line() {
        let dir = TestDir::new();
        let outcome = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "image").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let outcome = super::call_tool(
                &server,
                "search",
                serde_json::Map::new(),
                Duration::from_secs(120),
                &omatik_core::adapter::Cancel::new(),
            )
            .await;
            server.stop().await;
            drop(guard);
            outcome
        });
        assert_eq!(outcome.error, None, "an image is not an error: {outcome:?}");
        assert_eq!(
            outcome.output, "[an image of image/png, not shown]",
            "the image became its exact short line"
        );
    }

    /// An error from the server comes back as the tool's error text.
    #[test]
    fn a_server_error_comes_back_as_the_tools_error_text() {
        // The struct is non-exhaustive to its crate: built by its
        // default and filled by field.
        let mut result = rmcp::model::CallToolResult::default();
        result.is_error = Some(true);
        result.content = vec![rmcp::model::ContentBlock::text("no way")];
        let outcome = super::outcome_from_result(result);
        assert_eq!(outcome.output, "", "an error carries no output");
        assert_eq!(
            outcome.error.as_deref(),
            Some("no way"),
            "the server's error text is the tool's error text"
        );
        assert!(!outcome.truncated);
    }

    /// With `big`, what comes back is the head, the line that says how
    /// many characters were cut, and the tail, and `truncated` is
    /// true. The payload carries a marker at its start and another at
    /// its end, so the head and the tail cannot be told apart wrongly:
    /// the head starts with the first, and the output ends with the
    /// last.
    #[test]
    fn a_big_result_is_kept_as_head_notice_and_tail() {
        let dir = TestDir::new();
        let outcome = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "big").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let outcome = super::call_tool(
                &server,
                "search",
                serde_json::Map::new(),
                Duration::from_secs(120),
                &omatik_core::adapter::Cancel::new(),
            )
            .await;
            server.stop().await;
            drop(guard);
            outcome
        });
        assert!(outcome.truncated, "the bound cut the result");
        // BEGIN, then 9,995 x's to the head cap of 10,000 characters;
        // 9,998 characters cut; then 9,997 x's and END to the tail
        // cap.
        let expected = format!(
            "BEGIN{}\n[..., 9998 characters cut, ...]\n{}END",
            "x".repeat(9_995),
            "x".repeat(9_997),
        );
        assert_eq!(outcome.output, expected, "head, notice, tail, exactly");
        assert_eq!(outcome.error, None);
    }

    /// With `slow` and a limit of one second, the call ends with an
    /// error that says the limit ended it.
    #[test]
    fn a_call_over_its_limit_ends_with_an_error_that_says_so() {
        let dir = TestDir::new();
        let outcome = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "slow").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let outcome = super::call_tool(
                &server,
                "search",
                serde_json::Map::new(),
                Duration::from_secs(1),
                &omatik_core::adapter::Cancel::new(),
            )
            .await;
            server.stop().await;
            drop(guard);
            outcome
        });
        let error = outcome.error.expect("the limit is an error");
        assert!(
            error.contains("timed out") && error.contains("1 second"),
            "the error names the limit: {error}"
        );
    }

    /// An error from the server is kept the same way as an answer:
    /// over the caps, it comes back as head, the notice, and tail,
    /// and the outcome says it was cut (SPEC-mcp.md, "The tools").
    #[test]
    fn an_error_over_the_caps_is_cut_and_says_so() {
        let mut result = rmcp::model::CallToolResult::default();
        result.is_error = Some(true);
        result.content = vec![rmcp::model::ContentBlock::text("x".repeat(25_000))];
        let outcome = super::outcome_from_result(result);
        let error = outcome.error.expect("an error is the error text");
        assert_eq!(outcome.output, "", "an error carries no output");
        assert!(outcome.truncated, "the caps cut the error text");
        let expected = format!(
            "{}\n[..., 5000 characters cut, ...]\n{}",
            "x".repeat(super::OUTPUT_HEAD_CHARS),
            "x".repeat(super::OUTPUT_TAIL_CHARS),
        );
        assert_eq!(error, expected, "head, notice, tail, exactly");
    }

    /// A result may carry structured content (question 68 in
    /// `SPEC-mcp.md`): with no text part, the model gets the JSON as
    /// one line of text, as serde_json writes it compactly.
    #[test]
    fn structured_content_alone_comes_back_as_one_line_of_json() {
        let mut result = rmcp::model::CallToolResult::default();
        result.structured_content = Some(serde_json::json!({ "answer": 42 }));
        let outcome = super::outcome_from_result(result);
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.output, r#"{"answer":42}"#);
        assert!(!outcome.truncated);
    }

    /// With text parts beside the structured content, they are the
    /// output, as before, and the JSON is not repeated: the test fails
    /// when the JSON is added to the text, or when the text is left
    /// out.
    #[test]
    fn text_parts_beside_structured_content_are_the_output() {
        let mut result = rmcp::model::CallToolResult::default();
        result.structured_content = Some(serde_json::json!({ "answer": 42 }));
        result.content = vec![rmcp::model::ContentBlock::text("found")];
        let outcome = super::outcome_from_result(result);
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.output, "found");
        assert!(
            !outcome.output.contains(r#""answer""#),
            "the JSON is not repeated in the text: {:?}",
            outcome.output
        );
    }

    /// An image beside the structured content keeps its short line,
    /// and the JSON line follows it.
    #[test]
    fn an_image_beside_structured_content_keeps_its_line_and_the_json_follows() {
        let mut result = rmcp::model::CallToolResult::default();
        result.structured_content = Some(serde_json::json!({ "answer": 42 }));
        result.content = vec![rmcp::model::ContentBlock::image("aGk=", "image/png")];
        let outcome = super::outcome_from_result(result);
        assert_eq!(
            outcome.output,
            "[an image of image/png, not shown]\n{\"answer\":42}"
        );
    }

    /// A part of audio becomes its short line in its place.
    #[test]
    fn an_audio_part_becomes_its_short_line() {
        let mut result = rmcp::model::CallToolResult::default();
        result.content = vec![rmcp::model::ContentBlock::audio("aGk=", "audio/wav")];
        let outcome = super::outcome_from_result(result);
        assert_eq!(outcome.output, "[an audio clip of audio/wav, not shown]");
    }

    /// An embedded resource becomes its short line, with its address.
    #[test]
    fn a_resource_part_becomes_its_short_line_with_the_address() {
        let mut result = rmcp::model::CallToolResult::default();
        result.content = vec![rmcp::model::ContentBlock::resource(
            rmcp::model::ResourceContents::text("the file's text", "file:///tmp/a.txt"),
        )];
        let outcome = super::outcome_from_result(result);
        assert_eq!(
            outcome.output,
            "[a resource at file:///tmp/a.txt, not shown]"
        );
    }

    /// A resource link becomes its short line, with its address.
    #[test]
    fn a_resource_link_becomes_its_short_line_with_the_address() {
        let mut result = rmcp::model::CallToolResult::default();
        result.content = vec![rmcp::model::ContentBlock::ResourceLink(
            rmcp::model::Resource::new("file:///tmp/b.txt", "b.txt"),
        )];
        let outcome = super::outcome_from_result(result);
        assert_eq!(outcome.output, "[a link to file:///tmp/b.txt, not shown]");
    }

    /// An error result follows the same rule into its error text: with
    /// a text part, the text is the error; with only structured
    /// content, the JSON is.
    #[test]
    fn an_error_with_text_takes_the_text_and_with_only_json_takes_the_json() {
        let mut text_error = rmcp::model::CallToolResult::default();
        text_error.is_error = Some(true);
        text_error.structured_content = Some(serde_json::json!({ "answer": 42 }));
        text_error.content = vec![rmcp::model::ContentBlock::text("no way")];
        let outcome = super::outcome_from_result(text_error);
        assert_eq!(
            outcome.error.as_deref(),
            Some("no way"),
            "the text part is the error"
        );

        let mut json_error = rmcp::model::CallToolResult::default();
        json_error.is_error = Some(true);
        json_error.structured_content = Some(serde_json::json!({ "answer": 42 }));
        let outcome = super::outcome_from_result(json_error);
        assert_eq!(
            outcome.error.as_deref(),
            Some(r#"{"answer":42}"#),
            "the JSON is the error"
        );
    }

    /// Structured content over the caps is kept within them: head,
    /// the notice, and the tail, and the outcome says it was cut.
    #[test]
    fn structured_content_over_the_caps_is_kept_as_head_notice_and_tail() {
        let mut result = rmcp::model::CallToolResult::default();
        result.structured_content = Some(serde_json::json!({ "x": "y".repeat(25_000) }));
        let outcome = super::outcome_from_result(result);
        assert!(outcome.truncated, "the caps cut the JSON");
        assert!(
            outcome.output.starts_with(r#"{"x":"#),
            "the head is from the start: {:?}",
            outcome.output.chars().take(20).collect::<String>()
        );
        assert!(
            outcome.output.contains("characters cut"),
            "the notice is in the middle"
        );
        assert!(
            outcome.output.ends_with("\"}"),
            "the tail keeps the end: {:?}",
            outcome.output.chars().skip(40).take(10).collect::<String>()
        );
    }

    /// The arguments the model gave reach the server: the fake logs
    /// every request, and the tools/call line carries them.
    #[test]
    fn the_arguments_the_model_give_reach_the_server() {
        let dir = TestDir::new();
        let (log, outcome) = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "none").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let log = dir.file("requests-docs.log");
            let mut arguments = serde_json::Map::new();
            arguments.insert(
                String::from("query"),
                serde_json::Value::from("the exact words of the model"),
            );
            arguments.insert(String::from("limit"), serde_json::Value::from(7));
            let outcome = super::call_tool(
                &server,
                "search",
                arguments,
                Duration::from_secs(120),
                &omatik_core::adapter::Cancel::new(),
            )
            .await;
            server.stop().await;
            drop(guard);
            (log, outcome)
        });
        assert_eq!(outcome.error, None, "{outcome:?}");
        let written = std::fs::read_to_string(&log).expect("the log is written");
        let asked = written
            .lines()
            .find(|line| line.contains("\"tools/call\""))
            .expect("the call is in the log");
        let asked: serde_json::Value =
            serde_json::from_str(asked.trim()).expect("the request is one JSON object");
        assert_eq!(
            asked
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(serde_json::Value::as_str),
            Some("search"),
            "the tool of the call: {asked}"
        );
        assert_eq!(
            asked
                .pointer("/params/arguments/query")
                .map(|value| value.to_string()),
            Some("\"the exact words of the model\"".to_owned()),
            "the arguments the model gave: {asked}"
        );
        assert_eq!(
            asked
                .pointer("/params/arguments/limit")
                .and_then(serde_json::Value::as_u64),
            Some(7),
            "the arguments the model gave: {asked}"
        );
    }

    /// A server that leaves while a call waits: the call ends with an
    /// error that says the server failed, and never hangs. The fake's
    /// `die` mode answers the handshake, then exits at the call.
    #[test]
    fn a_server_that_dies_while_a_call_waits_ends_the_call_with_an_error() {
        let dir = TestDir::new();
        let outcome = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "die").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let outcome = super::call_tool(
                &server,
                "search",
                serde_json::Map::new(),
                Duration::from_secs(30),
                &omatik_core::adapter::Cancel::new(),
            )
            .await;
            server.stop().await;
            drop(guard);
            outcome
        });
        let error = outcome.error.expect("a dead server is an error");
        assert!(
            error.contains("server") || error.contains("failed") || error.contains("closed"),
            "the error says what happened: {error}"
        );
    }

    /// The run's cancel flag set while the call waits: the call ends
    /// at once with an error that says the run was cancelled.
    #[test]
    fn a_cancel_while_the_call_waits_ends_it_at_once() {
        let dir = TestDir::new();
        let cancel = omatik_core::adapter::Cancel::new();
        let setter = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            setter.cancel();
        });
        let started = std::time::Instant::now();
        let outcome = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "slow").await;
            let guard = EndByPid(server.pid().expect("the pid is known"));
            let outcome = super::call_tool(
                &server,
                "search",
                serde_json::Map::new(),
                Duration::from_secs(120),
                &cancel,
            )
            .await;
            server.stop().await;
            drop(guard);
            outcome
        });
        // The bound guards "cancelled, and not left waiting": the
        // cancel lands at 300 ms, the slow call itself would answer at
        // 2 s, and under load the end can come late. 1.9 s keeps the
        // proof that the call ended before the slow answer, with a
        // second of slack.
        assert!(
            started.elapsed() < Duration::from_millis(1_900),
            "the cancel ended the call before the slow answer: {:?}",
            started.elapsed()
        );
        let error = outcome.error.expect("a cancelled call is an error");
        assert!(error.contains("cancel"), "the error says so: {error}");
    }
}
