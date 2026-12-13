//! The `[[mcp.servers]]` table of `omatik.toml`, and its checks.
//!
//! Every other key at the top of the file belongs to another part of it
//! (`model` is `cli`'s, `[[rules]]` is the policy's, `[[hooks]]` is the
//! hooks crate's) and is left alone. A mistake in a server is an error
//! that names the server: a mistake is never a server that is quietly
//! skipped.
//!
//! The shape is the hooks crate's `HookList::parse`
//! (`crates/omatik-hooks/src/config.rs`): the whole text is read as a
//! TOML document, this crate's own table is taken out of it, and every
//! other key is left alone.
#![warn(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

use serde::Deserialize;

/// What a reader of `omatik.toml` says for text that is not valid
/// TOML: the first line of the TOML reader's own display, which names
/// the line and the column, and the reason, with the line of the file
/// left out, and the value of a wrong type cut to its kind. The full
/// words are in the doc comment of the first copy,
/// `not_valid_toml_message` in `crates/omatik-policy/src/file.rs`;
/// this crate may not depend on that one (the adapters stand alone),
/// so the shape is repeated here.
fn not_valid_toml_message(error: &toml::de::Error) -> String {
    let whole = error.to_string();
    // The first line of the display is the header, `TOML parse error
    // at line L, column C`, for every error that carries a span and
    // its input; the readers of this workspace read a whole text, so
    // every error they hand back carries both. An error that carries
    // neither shows the message alone: taking the first line then
    // would give the message, and the message again. One such error
    // can be made by hand (serde's `custom`), and none is known to
    // come out of a reader here; the guard is there for one that does.
    match whole.lines().next() {
        Some(header) if header.starts_with("TOML parse error") => {
            format!("{header}: {}", without_value(error.message()))
        }
        // A message made by hand can end in a line break; a message of
        // a reader is one line, and ends in none.
        _ => without_value(whole.trim_end()),
    }
}

/// The reason of a TOML error, with the value of a wrong type or of a
/// value that is not one cut: the kind and the expectation are kept,
/// the value is not. The first copy is beside the one above.
fn without_value(reason: &str) -> String {
    let cut = |kind: &str, rest: &str| {
        let Some(at) = rest.rfind(", expected") else {
            return format!("{kind}: {rest}");
        };
        let kind_of_value = rest
            .get(..at)
            .unwrap_or(rest)
            .split(['`', '"'])
            .next()
            .unwrap_or_default()
            .trim_end();
        let expected = rest.get(at..).unwrap_or(rest);
        format!("{kind}: {kind_of_value}{expected}")
    };
    if let Some(rest) = reason.strip_prefix("invalid type: ") {
        cut("invalid type", rest)
    } else if let Some(rest) = reason.strip_prefix("invalid value: ") {
        cut("invalid value", rest)
    } else {
        reason.to_owned()
    }
}

/// What went wrong while reading the servers.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    /// The text is not valid TOML. The message names the line, the
    /// column and the reason, and shows no line of the file.
    #[error("omatik.toml is not valid TOML: {}", not_valid_toml_message(.0))]
    Toml(#[from] toml::de::Error),
    /// The `mcp.servers` key is not a list of tables, as
    /// `[[mcp.servers]]` writes it.
    #[error("`mcp.servers` must be a list of tables, as `[[mcp.servers]]` writes it")]
    BadServers,
    /// Server `index`: the server has no `name`, so its tools could
    /// never be told apart.
    #[error("server {index}: the server has no `name`")]
    MissingName {
        /// The server's number, counting from 1.
        index: u32,
    },
    /// Server `{server}`: the name is not letters, digits, `-` and `_`
    /// starting with a letter, or it holds `__`.
    #[error(
        "server `{server}`: the name must be ASCII letters, digits, `-` and `_`, \
         start with a letter, and hold no `__`"
    )]
    BadName {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: it has a key this module does not know.
    #[error("server `{server}`: unknown key `{key}`")]
    UnknownKey {
        /// The server, named as the file wrote it.
        server: String,
        /// The key the server carries.
        key: String,
    },
    /// Server `{server}`: it has both `command` and `url`.
    #[error("server `{server}`: a server has either a `command` or a `url`, not both")]
    BothSet {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: it has neither `command` nor `url`.
    #[error("server `{server}`: a server needs a `command` or a `url`, and has neither")]
    NeitherSet {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: `command` is not text, so it names no
    /// command.
    #[error("server `{server}`: `command` is not a command")]
    BadCommand {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: `args` is not a list of strings.
    #[error("server `{server}`: `args` is not a list of strings")]
    BadArgs {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: `args` is given, and the server has a `url`,
    /// so there is no command to give arguments to.
    #[error("server `{server}`: `args` goes with `command`, and this server has a `url`")]
    ArgsWithUrl {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: `url` is not text, so it names no address.
    #[error("server `{server}`: `url` is not an address")]
    BadUrl {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: a server with a `url` is reached over HTTP,
    /// and this build has no HTTP transport. The full build is needed.
    #[error(
        "server `{server}`: `url` needs the full build (the `mcp-http` feature of \
         `omatik`), and this build has no HTTP transport"
    )]
    UrlNeedsFullBuild {
        /// The server, named as the file wrote it.
        server: String,
    },
    /// Server `{server}`: a second server with the name already used.
    /// A tool is named `mcp__<server>__<tool>`, so a name has to stay
    /// unambiguous there.
    #[error("server `{server}`: the name is already used by another server")]
    UsedName {
        /// The server, named as the file wrote it.
        server: String,
    },
}

/// One server of the file: a command with its arguments, or an address.
/// It comes out of [`ServerList::parse`] only; the parse is where every
/// check lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// The server's name, as its tools are named `mcp__<server>__<tool>`.
    name: String,
    /// The command, as the server is started. Set when the server has
    /// no `url`.
    command: Option<String>,
    /// The command's arguments, in the order of the file.
    args: Vec<String>,
    /// The address, for a server reached over HTTP. Set only in the
    /// full build, and only when the server has no `command`.
    url: Option<String>,
}

impl Server {
    /// The server's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The command, when the server is started as a child process.
    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    /// The command's arguments, in the order of the file.
    pub fn args(&self) -> &[String] {
        &self.args
    }

    /// The address, when the server is reached over HTTP.
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }
}

/// The `[[mcp.servers]]` tables of `omatik.toml`, in the order of the
/// file. With no table there are no servers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerList {
    servers: Vec<Server>,
}

/// The file's shape, as far as this crate reads it. Every other key at
/// the top is another part's and is left alone; so is every key inside
/// `mcp` but `servers`.
#[derive(Debug, Default, Deserialize)]
struct Document {
    /// The `mcp` key as the file wrote it, or none.
    #[serde(default)]
    mcp: Option<toml::Value>,
}

/// The keys a server may carry.
const SERVER_KEYS: [&str; 4] = ["name", "command", "args", "url"];

/// A server's number, counting from 1, as the errors spell it when the
/// server has no usable name.
fn server_number(position: usize) -> u32 {
    // A file with more servers than fit in 32 bits is beyond absurd;
    // the number of the last of them would be wrong, and the run is
    // out of memory long before.
    u32::try_from(position).map_or(u32::MAX, |position| position.saturating_add(1))
}

/// Whether the name can be read in a tool's name,
/// `mcp__<server>__<tool>`: ASCII letters, digits, `-` and `_`,
/// starting with an ASCII letter, and no `__` anywhere in it (the
/// model's API takes ASCII in a name; SPEC-mcp.md, question 69).
fn name_ok(name: &str) -> bool {
    let mut characters = name.chars();
    match characters.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !name.contains("__")
}

impl ServerList {
    /// Reads the servers out of the text of `omatik.toml`. A mistake in
    /// the text is an error, never a server that is skipped.
    ///
    /// # Errors
    /// When the text is not valid TOML, or when a server breaks one of
    /// this module's checks; the error names the server, by its name
    /// where the name can be read and by its number, counting from 1,
    /// where it cannot. A server is refused when it has no `name`, its
    /// `name` is not letters, digits, `-` and `_` starting with a
    /// letter or holds `__`, it carries a key this module does not
    /// know, it has both `command` and `url` or neither, its `command`
    /// or `url` is not text, its `args` is not a list of strings or is
    /// given with a `url`, its `url` is set in a build without the
    /// HTTP transport, or its `name` is already used by another server.
    pub fn parse(text: &str) -> Result<Self, ServerError> {
        let document: Document = toml::from_str(text)?;
        let mcp = match document.mcp {
            // No `mcp` key: there are no servers.
            None => return Ok(Self::default()),
            Some(mcp) => mcp,
        };
        // The `servers` key is taken out of the `mcp` table as it is
        // consumed, and nothing is cloned.
        let servers_value = match mcp {
            toml::Value::Table(mut mcp_table) => match mcp_table.remove("servers") {
                None => return Ok(Self::default()),
                Some(value) => value,
            },
            // A key of the wrong shape says so by its name; the file
            // itself is valid TOML.
            _ => return Err(ServerError::BadServers),
        };
        let tables = match servers_value {
            toml::Value::Array(tables) => tables,
            _ => return Err(ServerError::BadServers),
        };
        let mut servers = Vec::with_capacity(tables.len());
        let mut used: Vec<String> = Vec::with_capacity(tables.len());
        for (position, table) in tables.into_iter().enumerate() {
            // A member of the list that is not a table is the same
            // wrong shape as a key that is no list at all.
            let table = match table {
                toml::Value::Table(table) => table,
                _ => return Err(ServerError::BadServers),
            };
            let server = server_from_table(table, server_number(position))?;
            if used.contains(&server.name) {
                return Err(ServerError::UsedName {
                    server: server.name.clone(),
                });
            }
            used.push(server.name.clone());
            servers.push(server);
        }
        Ok(Self { servers })
    }

    /// The servers, in the order of the file.
    pub fn servers(&self) -> &[Server] {
        &self.servers
    }

    /// Whether there are no servers.
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }
}

/// One server table of the file, with its number for the errors that
/// come before a name can be read.
fn server_from_table(mut table: toml::Table, index: u32) -> Result<Server, ServerError> {
    for key in table.keys() {
        if !SERVER_KEYS.contains(&key.as_str()) {
            return Err(ServerError::UnknownKey {
                server: unnamed(&table, index),
                key: key.clone(),
            });
        }
    }
    let name = match table.remove("name") {
        None => return Err(ServerError::MissingName { index }),
        Some(value) => match value.as_str() {
            Some(name) if name_ok(name) => name.to_owned(),
            Some(name) => {
                return Err(ServerError::BadName {
                    server: name.to_owned(),
                });
            }
            // A name that is not text names no server: the error says
            // so by the value, spelled out, and by the number.
            None => {
                return Err(ServerError::BadName {
                    server: value.to_string(),
                });
            }
        },
    };
    let command = match table.remove("command") {
        None => None,
        Some(value) => match value.as_str() {
            Some(command) => Some(command.to_owned()),
            None => {
                return Err(ServerError::BadCommand { server: name });
            }
        },
    };
    // The `http` feature is the only reader of this flag: in the
    // default build a server with a `url` is refused before it is
    // asked.
    #[cfg_attr(not(feature = "http"), allow(unused_variables))]
    let had_args = table.contains_key("args");
    let args = match table.remove("args") {
        None => Vec::new(),
        Some(value) => match value.as_array() {
            Some(values) => {
                let mut args = Vec::with_capacity(values.len());
                for value in values {
                    match value.as_str() {
                        Some(arg) => args.push(arg.to_owned()),
                        None => return Err(ServerError::BadArgs { server: name }),
                    }
                }
                args
            }
            None => return Err(ServerError::BadArgs { server: name }),
        },
    };
    let url = match table.remove("url") {
        None => None,
        Some(value) => match value.as_str() {
            Some(url) => Some(url.to_owned()),
            None => return Err(ServerError::BadUrl { server: name }),
        },
    };
    // A server is started, or reached: never both, never neither. The
    // `http` feature is the only thing a `url` is good for, so in the
    // default build it names the build that would read it.
    match (&command, &url) {
        (Some(_), Some(_)) => return Err(ServerError::BothSet { server: name }),
        (None, None) => return Err(ServerError::NeitherSet { server: name }),
        (None, Some(_)) => {
            #[cfg(not(feature = "http"))]
            {
                let _ = url;
                return Err(ServerError::UrlNeedsFullBuild { server: name });
            }
            #[cfg(feature = "http")]
            if had_args {
                return Err(ServerError::ArgsWithUrl { server: name });
            }
        }
        (Some(_), None) => {}
    }
    Ok(Server {
        name,
        command,
        args,
        url,
    })
}

/// The server as the errors name it when its `name` cannot be read:
/// one of its keys may say nothing useful, so the number does.
fn unnamed(table: &toml::Table, index: u32) -> String {
    match table.get("name").and_then(toml::Value::as_str) {
        Some(name) if !name.is_empty() => name.to_owned(),
        _ => index.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{ServerError, ServerList};

    /// A parse error says where and why, and shows no line of the
    /// file: the broken line is an `args` of a server, and a token a
    /// test made up rides on it, and neither is shown. A server is
    /// started with the arguments of its table, so a slip on that line
    /// must not print it, to a terminal, a log or a client.
    #[test]
    fn a_parse_error_says_where_and_why_and_no_line_of_the_file() {
        let error = ServerList::parse(
            "[[mcp.servers]]\nname = \"docs\"\nargs = [\"--token=FAKE-0123456789\"\n",
        )
        .expect_err("a line that does not parse is an error");
        let shown = error.to_string();
        assert!(
            shown.contains("TOML parse error at line 3, column"),
            "the line and the column are named: {shown}"
        );
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the made-up token is not shown: {shown}"
        );
        assert!(
            !shown.contains("args ="),
            "the file's own line is not shown: {shown}"
        );
    }

    /// The cut of the copy: `not_valid_toml_message` takes a TOML
    /// error whose reason echoes a wrong-typed value, and the value is
    /// not in what it gives. A wrong type cannot reach the TOML reader
    /// through `parse` (the document holds its one key in any shape),
    /// so the error is read here into a struct of the test's own, and
    /// the value is an `args` of a server, given as one string.
    #[test]
    fn the_cut_takes_the_value_of_a_wrong_type_out() {
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code, reason = "the field is named so the key is read")]
        struct Typed {
            args: Vec<String>,
        }
        let error = toml::from_str::<Typed>("args = \"--token=FAKE-0123456789\"")
            .expect_err("a string where a list belongs is a type error");
        let shown = super::not_valid_toml_message(&error);
        assert!(
            shown.contains("TOML parse error at line 1, column"),
            "the line and the column are named: {shown}"
        );
        assert!(
            shown.contains("invalid type"),
            "the reason is named: {shown}"
        );
        assert!(
            !shown.contains("FAKE-0123456789"),
            "the token is not shown: {shown}"
        );
    }

    /// An `invalid value` reason is cut of its value too: the kind and
    /// the expectation are named, the digits are not. A wrong type
    /// cannot reach the TOML reader through `parse` (the document
    /// holds its one key in any shape), so the error here is one made
    /// by hand, the way serde's `custom` makes one.
    #[test]
    fn an_invalid_value_reason_is_cut_of_its_value_too() {
        use serde::de::Error as _;
        let error =
            toml::de::Error::custom("invalid value: integer `99999999999999999`, expected u32");
        let shown = super::not_valid_toml_message(&error);
        assert!(
            shown.contains("invalid value") && shown.contains("expected u32"),
            "the kind and the expectation are named: {shown}"
        );
        assert!(
            !shown.contains("99999999999999999"),
            "the value is not shown: {shown}"
        );
    }

    /// A server with a command and its arguments is read, in both
    /// builds; and a server with a url is read with the `http`
    /// feature on, beside the command one.
    #[test]
    fn a_command_server_is_read_in_both_builds_and_a_url_one_with_http() {
        // The second server is written only with the `http` feature
        // on; `cfg!` keeps the push in both builds, so the mut is
        // used in both.
        let mut text = String::from(
            "model = \"qwen3:8b\"\n\n\
             [[mcp.servers]]\n\
             name = \"docs\"\n\
             command = \"npx\"\n\
             args = [\"-y\", \"@modelcontextprotocol/server-docs\"]\n",
        );
        if cfg!(feature = "http") {
            text.push_str(
                "\n[[mcp.servers]]\n\
                 name = \"remote\"\n\
                 url = \"http://127.0.0.1:8000/mcp\"\n",
            );
        }
        let list = ServerList::parse(&text).expect("the servers parse");
        let servers = list.servers();
        #[cfg(not(feature = "http"))]
        assert_eq!(servers.len(), 1, "only the command server is read");
        #[cfg(feature = "http")]
        assert_eq!(servers.len(), 2, "both servers are read");
        let first = servers.first().expect("the first server");
        assert_eq!(first.name(), "docs");
        assert_eq!(first.command(), Some("npx"));
        assert_eq!(first.args(), ["-y", "@modelcontextprotocol/server-docs"]);
        #[cfg(feature = "http")]
        {
            let second = servers.get(1).expect("the second server");
            assert_eq!(second.name(), "remote");
            assert_eq!(second.url(), Some("http://127.0.0.1:8000/mcp"));
            assert_eq!(second.command(), None);
            assert!(second.args().is_empty(), "a url server has no args");
        }
    }

    /// With the `http` feature off, a server with a `url` is refused,
    /// and the message names the build it needs.
    #[cfg(not(feature = "http"))]
    #[test]
    fn a_url_in_the_default_build_names_the_build_it_needs() {
        let text = "\
[[mcp.servers]]
name = \"remote\"
url = \"http://127.0.0.1:8000/mcp\"
";
        let error = ServerList::parse(text).expect_err("a url is refused without the feature");
        let shown = error.to_string();
        assert!(shown.contains("remote"), "the server is named: {shown}");
        assert!(
            shown.contains("full build"),
            "the message says the full build is needed: {shown}"
        );
    }

    /// Each of the four mistakes in the third of three servers is an
    /// error that names the server: `command` and `url` together,
    /// neither of them, a key the server does not know, and a name
    /// that is not letters, digits, `-` and `_` starting with a
    /// letter, or that holds `__`.
    #[test]
    fn each_mistake_in_the_third_server_is_an_error_that_names_it() {
        let good = "\
[[mcp.servers]]
name = \"one\"
command = \"echo\"

[[mcp.servers]]
name = \"two\"
command = \"echo\"

";
        for bad in [
            "name = \"three\"\ncommand = \"echo\"\nurl = \"http://127.0.0.1:8000/mcp\"\n",
            "name = \"three\"\n",
            "name = \"three\"\ncommand = \"echo\"\nfoo = 1\n",
            "name = \"3fast\"\ncommand = \"echo\"\n",
            "name = \"three__x\"\ncommand = \"echo\"\n",
        ] {
            let text = format!("{good}[[mcp.servers]]\n{bad}");
            let error = ServerList::parse(&text).expect_err("the mistake is an error");
            let shown = error.to_string();
            assert!(
                shown.contains("three") || shown.contains("3fast"),
                "the error names the server: {shown}"
            );
        }
    }

    /// A second server with a name already used is refused, naming the
    /// name; and every other name shape is accepted: `-` and `_`
    /// inside, digits after the first letter.
    #[test]
    fn a_used_name_is_refused_and_the_other_name_shapes_are_accepted() {
        let text = "\
[[mcp.servers]]
name = \"docs\"
command = \"echo\"

[[mcp.servers]]
name = \"docs\"
command = \"echo\"
";
        let error = ServerList::parse(text).expect_err("a used name is refused");
        let shown = error.to_string();
        assert!(shown.contains("docs"), "the name is named: {shown}");

        let text = "\
[[mcp.servers]]
name = \"a-b_c2\"
command = \"echo\"
";
        let list = ServerList::parse(text).expect("a-b_c2 is a name");
        assert_eq!(
            list.servers().first().expect("the one server").name(),
            "a-b_c2"
        );
    }

    /// A server with no `name` is refused by its number, counting
    /// from 1.
    #[test]
    fn a_server_without_a_name_is_refused_by_its_number() {
        let text = "\
[[mcp.servers]]
command = \"echo\"
";
        let error = ServerList::parse(text).expect_err("no name is an error");
        let shown = error.to_string();
        assert!(shown.contains("server 1"), "the number names it: {shown}");
    }

    /// The other keys of the file are left alone, and a file with no
    /// table gives no servers.
    #[test]
    fn the_other_keys_are_left_alone_and_no_table_gives_no_servers() {
        let text = "\
model = \"qwen3:8b\"

[[rules]]
tool = \"shell\"
decision = \"allow\"

[[mcp.servers]]
name = \"docs\"
command = \"echo\"
";
        let list = ServerList::parse(text).expect("the file parses");
        assert_eq!(list.servers().len(), 1, "the one server is read");
        let empty = ServerList::parse("model = \"qwen3:8b\"\n").expect("the file parses");
        assert!(empty.is_empty(), "no servers");
        assert!(empty.servers().is_empty());
    }

    /// A `command` or `url` that is not text is refused, naming the
    /// server; and so are `args` that is not a list of strings, and
    /// `args` given to a server with a `url` (that part with the
    /// `http` feature on).
    #[test]
    fn a_command_url_or_args_of_the_wrong_shape_is_refused() {
        let error = ServerList::parse("[[mcp.servers]]\nname = \"docs\"\ncommand = 3\n")
            .expect_err("a number is not a command");
        assert!(matches!(error, ServerError::BadCommand { .. }), "{error}");
        assert!(error.to_string().contains("docs"), "{error}");

        let error = ServerList::parse(
            "[[mcp.servers]]\nname = \"docs\"\ncommand = \"echo\"\nargs = [1, 2]\n",
        )
        .expect_err("numbers are not arguments");
        assert!(matches!(error, ServerError::BadArgs { .. }), "{error}");

        let error = ServerList::parse(
            "[[mcp.servers]]\nname = \"docs\"\ncommand = \"echo\"\nargs = \"later\"\n",
        )
        .expect_err("text is not a list of arguments");
        assert!(matches!(error, ServerError::BadArgs { .. }), "{error}");

        #[cfg(feature = "http")]
        {
            let error = ServerList::parse(
                "[[mcp.servers]]\nname = \"remote\"\nurl = \"http://127.0.0.1:8000/mcp\"\nargs = [\"-y\"]\n",
            )
            .expect_err("arguments go with a command");
            assert!(matches!(error, ServerError::ArgsWithUrl { .. }), "{error}");
        }
    }

    /// A `url` that is not text is refused, naming the server.
    #[test]
    fn a_url_of_the_wrong_shape_is_refused() {
        let error = ServerList::parse("[[mcp.servers]]\nname = \"remote\"\nurl = 3\n")
            .expect_err("a number is not an address");
        assert!(matches!(error, ServerError::BadUrl { .. }), "{error}");
        assert!(error.to_string().contains("remote"), "{error}");
    }

    /// A name with a letter outside ASCII is refused, and the error
    /// names it; an ASCII name with `-`, `_` and digits is taken
    /// (question 69 in `SPEC-mcp.md`: the model's API takes ASCII in
    /// a name).
    #[test]
    fn a_name_outside_ascii_is_refused_and_an_ascii_one_is_taken() {
        let error =
            ServerList::parse("[[mcp.servers]]\nname = \"caf\u{e9}\"\ncommand = \"echo\"\n")
                .expect_err("a name outside ASCII is refused");
        let shown = error.to_string();
        assert!(shown.contains("caf"), "the name is named: {shown}");

        let list = ServerList::parse("[[mcp.servers]]\nname = \"docs_2\"\ncommand = \"echo\"\n")
            .expect("docs_2 is a name");
        assert_eq!(
            list.servers().first().expect("the one server").name(),
            "docs_2"
        );
    }

    /// The `mcp` key of the wrong shape is refused by its name, the
    /// file itself still being valid TOML.
    #[test]
    fn an_mcp_key_of_the_wrong_shape_says_what_is_wrong() {
        let error = ServerList::parse("mcp = 3\n").expect_err("a number is not the mcp table");
        let shown = error.to_string();
        assert!(
            shown.contains("list of tables"),
            "the error says what is wrong: {shown}"
        );
        assert!(
            !shown.contains("not valid TOML"),
            "the file is valid TOML: {shown}"
        );
    }
}
