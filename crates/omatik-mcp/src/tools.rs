//! rmcp tools to the core's tool type, and results back.
//!
//! What a server sends is untrusted input: at most one mebibyte is
//! taken from one message (SPEC-mcp.md, "The tools"), and every field
//! is taken as it came, never guessed.
//!
//! The two clippy warnings of `SPEC.md` stand here: a slice is never
//! indexed without a bound, and arithmetic never wraps silently.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use omatik_core::adapter::ToolSpec;
use rmcp::model::Tool;

/// At most this many bytes are taken from one message a server sends:
/// a message may hold 1 MiB, and all of it would go to the model
/// without this (SPEC-mcp.md, question 62).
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
    /// No server offers the tool the call names.
    #[error("no server offers the tool `{tool}`")]
    NoSuchTool {
        /// The tool the call names.
        tool: String,
    },
}

/// A tool of rmcp to a tool spec of the core: the name
/// `mcp__<server>__<tool>`, the description and the JSON schema the
/// server gave, and the read-only flag from `readOnlyHint` in the
/// tool's annotations. A tool without the mark is not read-only.
///
/// # Errors
/// When the listing as a whole is over the message bound: the whole
/// listing is one message from the server, and it is refused.
pub(crate) fn tool_specs(server: &str, tools: &[Tool]) -> Result<Vec<ToolSpec>, ToolsError> {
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
    Ok(tools
        .iter()
        .map(|tool| ToolSpec {
            name: format!("mcp__{server}__{}", tool.name),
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
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::MAX_MESSAGE_BYTES;
    use crate::config::ServerList;
    use crate::testdir::{EndByPid, TestDir};
    use omatik_core::adapter::ToolSpec;
    use std::time::Duration;

    /// How long a test waits for anything at all.
    const TEST_BOUND: Duration = Duration::from_secs(15);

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
        crate::connect::connect(&server, &[], Duration::from_secs(10))
            .await
            .expect("the server answers")
    }

    /// Two fake servers: their tools are listed under
    /// `mcp__<server>__<tool>`, each with the description and the
    /// schema its server gave.
    #[test]
    fn two_servers_tools_are_listed_under_their_own_names() {
        let dir = TestDir::new();
        let specs: Vec<ToolSpec> = a_runtime().block_on(async {
            let first = connected(&dir, "docs", "none").await;
            let first_guard = EndByPid(first.pid.expect("the pid is known"));
            let second = connected(&dir, "remote", "none").await;
            let second_guard = EndByPid(second.pid.expect("the pid is known"));
            let mut all = crate::connect::list_tools(&first, "docs", Duration::from_secs(5))
                .await
                .expect("the first listing");
            all.extend(
                crate::connect::list_tools(&second, "remote", Duration::from_secs(5))
                    .await
                    .expect("the second listing"),
            );
            first.stop().await;
            second.stop().await;
            drop(first_guard);
            drop(second_guard);
            all
        });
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
    }

    /// `lookup` carries the read-only mark its server gave, and
    /// `search` does not: a tool without the mark is not read-only.
    #[test]
    fn lookup_is_read_only_and_search_is_not() {
        let dir = TestDir::new();
        let specs = a_runtime().block_on(async {
            let server = connected(&dir, "docs", "none").await;
            let guard = EndByPid(server.pid.expect("the pid is known"));
            let specs = crate::connect::list_tools(&server, "docs", Duration::from_secs(5))
                .await
                .expect("the listing");
            server.stop().await;
            drop(guard);
            specs
        });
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
        let specs: Vec<ToolSpec> = super::tool_specs("docs", &[small]).expect("under the bound");
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs.first().expect("the one spec").name,
            "mcp__docs__search"
        );
    }
}
