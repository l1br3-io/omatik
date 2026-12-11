//! Text mode and JSON mode: the two sinks a run's events go to, besides
//! the store.
//!
//! Text mode is for a person. Standard output gets one thing: the
//! model's text, as it arrives. Standard error gets one line per
//! happening: a tool call, a question that nobody answers, an error,
//! and the last line with the token counts and the cost when prices
//! are set.
//!
//! JSON mode is for a script: every event line, unchanged, and nothing
//! else.
//!
//! Each sink of text mode is told whether its stream is a terminal,
//! which `main` finds out once, at the edge (`std::io::IsTerminal`).
//! To a terminal, a control character other than a line break and a
//! tab, and a control of direction, are written as `\u` and four hex
//! digits, so none of them can hide text, move the cursor, overwrite a
//! line or read it reversed. To anything else the bytes go out as they
//! came, so `omatik run > answer.txt` is the exact answer. The
//! arguments of a tool call are printed as JSON, and JSON writes only
//! the characters of U+0000 to U+001F as escapes: a control of
//! U+007F to U+009F, and one of direction, would go through as itself.
//! The line is safe to a terminal all the same, because
//! `write_err_line` escapes the whole line. Nothing of this care
//! touches JSON mode.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::io::Write;
use std::sync::Mutex;

use omatik_core::adapter::{AdapterError, EventSink};
use omatik_core::event::{Event, Kind};
use omatik_core::prelude::BoxFut;

/// What the run writes where: the output mode, and for text mode
/// whether each stream is a terminal, which `main` finds out once, at
/// the edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Text mode, told whether the stream the model's text goes to is a
    /// terminal. Whether standard error is one travels once, on
    /// [`crate::run::RunRequest`], so the fact is in one place: the
    /// activity lines and the warnings on standard error get the same
    /// care, from that flag.
    Text {
        /// Whether the stream the model's text goes to is a terminal.
        out_is_terminal: bool,
    },
    /// JSON mode: every event line, and nothing else.
    Json,
}

/// The text mode sink: the model's text on `out`, one line per
/// happening on `err`.
pub struct TextSink<Out, Err> {
    /// Where the model's text goes.
    out: Mutex<Out>,
    /// Where the activity lines go.
    err: Mutex<Err>,
    /// Whether the stream the model's text goes to is a terminal.
    out_is_terminal: bool,
    /// Whether the stream the activity lines go to is a terminal.
    err_is_terminal: bool,
    /// The two prices, whole millionths of a dollar per million tokens:
    /// the input tokens' price and the output tokens'. None when no
    /// price is set, and then no cost is shown.
    prices: Option<(u64, u64)>,
    /// The cost of the run so far, in millionths of a dollar, summed
    /// from the turns' tokens at the prices.
    cost: Mutex<u64>,
}

impl<Out, Err> TextSink<Out, Err>
where
    Out: Write,
    Err: Write,
{
    /// A text sink on the two writers, told whether each stream is a
    /// terminal, with the prices when they are set.
    pub fn new(
        out: Out,
        err: Err,
        out_is_terminal: bool,
        err_is_terminal: bool,
        prices: Option<(u64, u64)>,
    ) -> Self {
        Self {
            out: Mutex::new(out),
            err: Mutex::new(err),
            out_is_terminal,
            err_is_terminal,
            prices,
            cost: Mutex::new(0),
        }
    }
}

impl<Out, Err> EventSink for TextSink<Out, Err>
where
    Out: Write + Send + 'static,
    Err: Write + Send + 'static,
{
    fn sink(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        Box::pin(std::future::ready(self.take(event)))
    }
}

impl<Out, Err> TextSink<Out, Err>
where
    Out: Write,
    Err: Write,
{
    /// Takes one event: the model's text to `out`, the activity lines to
    /// `err`.
    ///
    /// # Errors
    /// When a writer cannot take what it is given: the run stops, the
    /// same as a store that cannot write.
    fn take(&self, event: &Event) -> Result<(), AdapterError> {
        match event.kind() {
            Kind::MessageDelta(fields) => {
                let text = for_stream(&fields.text, self.out_is_terminal);
                self.write_out(text.as_bytes())
            }
            Kind::ToolCall(fields) => {
                let line = format!("> {}", call_shape(&fields.tool, &fields.arguments));
                self.write_err_line(&line)
            }
            Kind::PermissionAsked(fields) => {
                let line = format!(
                    "? {} needs an answer, and nobody is here to give one",
                    call_shape(&fields.tool, &fields.arguments)
                );
                self.write_err_line(&line)
            }
            Kind::Error(fields) => {
                let line = format!("error: {}", fields.message);
                self.write_err_line(&line)
            }
            Kind::Usage(fields) => {
                if let Some((input_price, output_price)) = self.prices {
                    let turn_cost = crate::settings::cost_micros(fields.input, input_price)
                        .saturating_add(crate::settings::cost_micros(fields.output, output_price));
                    let mut cost = self.cost.lock().expect("the cost lock holds");
                    *cost = cost.saturating_add(turn_cost);
                }
                Ok(())
            }
            Kind::RunCompleted(fields) => {
                let mut line = format!("tokens: in {}, out {}", fields.input, fields.output);
                if self.prices.is_some() {
                    let cost = *self.cost.lock().expect("the cost lock holds");
                    let _ = write!(line, ", cost ${}", dollars(cost));
                }
                self.write_err_line(&line)
            }
            _ => Ok(()),
        }
    }

    /// Writes the bytes of the model's text.
    ///
    /// # Errors
    /// When the writer cannot take them.
    fn write_out(&self, bytes: &[u8]) -> Result<(), AdapterError> {
        let mut out = self.out.lock().expect("the out lock holds");
        out.write_all(bytes)
            .and_then(|()| out.flush())
            .map_err(|error| AdapterError::new(format!("standard output: {error}")))
    }

    /// Writes one activity line, with its line break.
    ///
    /// # Errors
    /// When the writer cannot take it.
    fn write_err_line(&self, line: &str) -> Result<(), AdapterError> {
        let line = for_stream(line, self.err_is_terminal);
        let mut err = self.err.lock().expect("the err lock holds");
        err.write_all(line.as_bytes())
            .and_then(|()| err.write_all(b"\n"))
            .and_then(|()| err.flush())
            .map_err(|error| AdapterError::new(format!("standard error: {error}")))
    }
}

/// The JSON mode sink: every event line, unchanged, on its writer.
pub struct JsonSink<Out> {
    /// Where the event lines go.
    out: Mutex<Out>,
}

impl<Out> JsonSink<Out>
where
    Out: Write,
{
    /// A JSON sink on the writer.
    pub fn new(out: Out) -> Self {
        Self {
            out: Mutex::new(out),
        }
    }
}

impl<Out> EventSink for JsonSink<Out>
where
    Out: Write + Send + 'static,
{
    fn sink(&self, event: &Event) -> BoxFut<'static, Result<(), AdapterError>> {
        Box::pin(std::future::ready(self.take(event)))
    }
}

impl<Out> JsonSink<Out>
where
    Out: Write,
{
    /// Writes the event's line, unchanged.
    ///
    /// # Errors
    /// When the writer cannot take it: the run stops, the same as a
    /// store that cannot write.
    fn take(&self, event: &Event) -> Result<(), AdapterError> {
        let line = event
            .to_line()
            .map_err(|error| AdapterError::new(error.to_string()))?;
        let mut out = self.out.lock().expect("the out lock holds");
        out.write_all(line.as_bytes())
            .and_then(|()| out.write_all(b"\n"))
            .and_then(|()| out.flush())
            .map_err(|error| AdapterError::new(format!("standard output: {error}")))
    }
}

/// The shape of a call as the activity lines spell it: `shell: <command>`
/// for a shell call, the tool's name and its arguments as JSON for
/// every other tool.
pub(crate) fn call_shape(
    tool: &str,
    arguments: &serde_json::Map<String, serde_json::Value>,
) -> String {
    if tool == "shell"
        && let Some(command) = arguments.get("command").and_then(serde_json::Value::as_str)
    {
        // The call is named whole: two calls that print the same line
        // are the same call, and a person who answers judges by the
        // line. The command, and the directory and the time limit when
        // the call sets them.
        let mut qualifiers: Vec<String> = Vec::new();
        if let Some(cwd) = arguments.get("cwd").and_then(serde_json::Value::as_str) {
            qualifiers.push(format!("in {cwd}"));
        }
        if let Some(timeout) = arguments.get("timeout").and_then(serde_json::Value::as_u64) {
            qualifiers.push(format!("at most {timeout}s"));
        }
        if qualifiers.is_empty() {
            return format!("shell: {command}");
        }
        return format!("shell: {command} ({})", qualifiers.join(", "));
    }
    let arguments = serde_json::Value::Object(arguments.clone()).to_string();
    format!("{tool} {arguments}")
}

/// The twelve characters of the Unicode `Bidi_Control` set: they
/// change how a line reads in a terminal from where they stand - U+202E
/// reads the rest of it reversed - and none of them is in the control
/// class the escape already covers.
const BIDI_CONTROLS: [char; 12] = [
    '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}',
    '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
];

/// The text with every character a terminal would act on written as
/// `\u` and four hex digits: the Unicode control class, U+0000 to
/// U+001F and U+007F to U+009F, except a line break and a tab, which
/// pass as they are, and the twelve characters of `Bidi_Control`. A
/// zero-width character and a combining mark pass as they came: they
/// are part of honest text in some scripts, and they cannot reverse a
/// line.
fn escape_for_terminal(text: &str) -> Cow<'_, str> {
    let escapes = |character: char| {
        (character.is_control() && character != '\n' && character != '\t')
            || BIDI_CONTROLS.contains(&character)
    };
    if !text.chars().any(escapes) {
        return Cow::Borrowed(text);
    }
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if escapes(character) {
            let _ = write!(escaped, "\\u{:04x}", character as u32);
        } else {
            escaped.push(character);
        }
    }
    Cow::Owned(escaped)
}

/// The line a stream gets: escaped when the stream is a terminal, and
/// the bytes as they came to anything else. Every line omatik writes in
/// text mode gets its care here: the model's text and the activity
/// lines in the sink, the warnings of the run, and the usage error of
/// `main`.
pub fn for_stream(text: &str, is_terminal: bool) -> Cow<'_, str> {
    if is_terminal {
        escape_for_terminal(text)
    } else {
        Cow::Borrowed(text)
    }
}

/// A cost in millionths of a dollar, as dollars with the six decimals
/// the millionths name exactly: 286 is `$0.000286`.
pub(crate) fn dollars(cost: u64) -> String {
    format!("{}.{:06}", cost / 1_000_000, cost % 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::{JsonSink, TextSink, call_shape, dollars, escape_for_terminal, for_stream};
    use omatik_core::event::EXAMPLE_RUN;
    use omatik_core::event::{Event, EventError, Kind, MessageDelta};
    use omatik_core::prelude::EventSink;
    use std::future::Future;
    use std::sync::{Arc, Mutex};

    /// Runs one future of a test that brings no runtime of its own.
    fn wait<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the test runtime builds")
            .block_on(future)
    }

    /// The events of the golden run of the core, read back from their
    /// lines.
    fn the_golden_run() -> Vec<Event> {
        EXAMPLE_RUN
            .lines()
            .map(Event::read)
            .collect::<Result<Vec<_>, EventError>>()
            .expect("the golden run is readable")
    }

    /// A shared writer a test reads after the run.
    type Buffer = Arc<Mutex<Vec<u8>>>;

    /// Shared writers a test reads after the run.
    fn buffers() -> (Buffer, Buffer) {
        (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    /// Takes the bytes of a shared writer.
    fn taken(buffer: &Buffer) -> String {
        String::from_utf8(buffer.lock().expect("the lock holds").clone())
            .expect("the test wrote text")
    }

    /// A text sink on two shared buffers.
    fn text_sink(
        out: &Buffer,
        err: &Buffer,
        out_is_terminal: bool,
        err_is_terminal: bool,
        prices: Option<(u64, u64)>,
    ) -> TextSink<SinkOut, SinkErr> {
        TextSink::new(
            SinkOut(Arc::clone(out)),
            SinkErr(Arc::clone(err)),
            out_is_terminal,
            err_is_terminal,
            prices,
        )
    }

    /// A writer that appends to a shared buffer.
    struct SinkOut(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for SinkOut {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .expect("the lock holds")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A writer that appends to a shared buffer.
    struct SinkErr(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for SinkErr {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .expect("the lock holds")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A JSON sink on a shared buffer.
    fn json_sink(out: &Buffer) -> JsonSink<SinkOut> {
        JsonSink::new(SinkOut(Arc::clone(out)))
    }

    /// Driven by the stored events of the golden run, text mode writes
    /// the activity lines to the other writer and nothing to the one
    /// the model's text goes to, and the last line gives the counts.
    #[test]
    fn the_golden_run_writes_the_activity_lines_and_the_counts() {
        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, None);
        for event in the_golden_run() {
            wait(sink.sink(&event)).expect("the sink takes the event");
        }
        assert_eq!(taken(&out), "", "no model text is in the golden run");
        let lines = taken(&err);
        assert!(
            lines.contains("> shell: cargo test\n"),
            "the shell call is a line: {lines:?}"
        );
        assert!(
            lines.contains("? shell: cargo test needs an answer, and nobody is here to give one\n"),
            "the denied ask is a line: {lines:?}"
        );
        assert!(
            lines.ends_with("tokens: in 1304, out 150\n"),
            "the last line gives the counts: {lines:?}"
        );
    }

    /// With prices set, the last line carries the cost of the turns at
    /// them: 812 input and 96 output tokens at "0.15" and "0.60" cost
    /// 180 millionths of a dollar.
    #[test]
    fn with_prices_set_the_last_line_carries_the_cost() {
        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, Some((150_000, 600_000)));
        for event in the_golden_run() {
            wait(sink.sink(&event)).expect("the sink takes the event");
        }
        let lines = taken(&err);
        assert!(
            lines.ends_with("tokens: in 1304, out 150, cost $0.000180\n"),
            "the cost is on the last line: {lines:?}"
        );
    }

    /// The model's text goes to the one writer as it arrives, piece by
    /// piece, and nothing to the other.
    #[test]
    fn the_model_text_goes_to_the_one_writer_as_it_arrives() {
        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, None);
        for piece in ["Hel", "lo"] {
            let event = Event::new(
                "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
                1,
                1_765_300_000_123,
                Kind::MessageDelta(MessageDelta {
                    text: piece.to_owned(),
                }),
            );
            wait(sink.sink(&event)).expect("the sink takes the event");
        }
        assert_eq!(taken(&out), "Hello", "the pieces arrive in order");
        assert_eq!(taken(&err), "", "the activity says nothing here");
    }

    /// To a terminal, an escape character and a carriage return in the
    /// model's text come out as `\u001b` and `\u000d`, and a line break
    /// and a tab as they are. To anything else the bytes come out as
    /// they came (question 47).
    #[test]
    fn a_control_character_in_the_text_is_escaped_only_to_a_terminal() {
        let text = "a\u{1b}b\rc\nd\te\u{7f}f";
        let (out, err) = buffers();
        let sink = text_sink(&out, &err, true, false, None);
        let event = Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            1,
            1_765_300_000_123,
            Kind::MessageDelta(MessageDelta {
                text: text.to_owned(),
            }),
        );
        wait(sink.sink(&event)).expect("the sink takes the event");
        assert_eq!(
            taken(&out),
            "a\\u001bb\\u000dc\nd\te\\u007ff",
            "the escape and the return are written as JSON writes them, \
             the line break and the tab as they are"
        );

        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, None);
        wait(sink.sink(&event)).expect("the sink takes the event");
        assert_eq!(
            taken(&out),
            text,
            "to a file the bytes come out as they came"
        );
    }

    /// The same care for a command printed after `shell:`, on the
    /// writer the activity lines go to.
    #[test]
    fn a_control_character_in_a_command_is_escaped_only_to_a_terminal() {
        let call = |tool: &str, command: &str| {
            let mut arguments = serde_json::Map::new();
            arguments.insert(
                "command".to_owned(),
                serde_json::Value::String(command.to_owned()),
            );
            Event::new(
                "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
                1,
                1_765_300_000_123,
                Kind::ToolCall(omatik_core::event::ToolCall {
                    call: "call_1".to_owned(),
                    tool: tool.to_owned(),
                    arguments,
                }),
            )
        };
        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, true, None);
        wait(sink.sink(&call("shell", "echo \u{1b}m\r"))).expect("the sink takes the event");
        assert_eq!(
            taken(&err),
            "> shell: echo \\u001bm\\u000d\n",
            "the command is written as JSON writes its control characters"
        );

        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, None);
        wait(sink.sink(&call("shell", "echo \u{1b}m\r"))).expect("the sink takes the event");
        assert_eq!(
            taken(&err),
            "> shell: echo \u{1b}m\r\n",
            "to a file the bytes come out as they came"
        );
    }

    /// A shell call that sets its directory and its time limit names
    /// them: two calls that print the same line are the same call, and
    /// a person who answers judges by the line.
    #[test]
    fn a_shell_call_names_its_directory_and_its_time_limit() {
        let shape = |command: &str, cwd: Option<&str>, timeout: Option<u64>| {
            let mut arguments = serde_json::Map::new();
            arguments.insert(
                "command".to_owned(),
                serde_json::Value::String(command.to_owned()),
            );
            if let Some(cwd) = cwd {
                arguments.insert("cwd".to_owned(), serde_json::Value::String(cwd.to_owned()));
            }
            if let Some(timeout) = timeout {
                arguments.insert("timeout".to_owned(), serde_json::Value::from(timeout));
            }
            call_shape("shell", &arguments)
        };
        assert_eq!(shape("cargo test", None, None), "shell: cargo test");
        assert_eq!(
            shape("cargo test", Some("deploy"), None),
            "shell: cargo test (in deploy)"
        );
        assert_eq!(
            shape("cargo test", None, Some(45)),
            "shell: cargo test (at most 45s)"
        );
        assert_eq!(
            shape("cargo test", Some("deploy"), Some(45)),
            "shell: cargo test (in deploy, at most 45s)"
        );
    }

    /// A tool call of another tool is one line with the tool's name and
    /// its arguments as JSON, which already writes control characters
    /// as escapes.
    #[test]
    fn a_call_of_another_tool_is_one_line_with_its_arguments_as_json() {
        let mut arguments = serde_json::Map::new();
        arguments.insert(
            "path".to_owned(),
            serde_json::Value::String("notes.txt".to_owned()),
        );
        let event = Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            1,
            1_765_300_000_123,
            Kind::ToolCall(omatik_core::event::ToolCall {
                call: "call_1".to_owned(),
                tool: "read_file".to_owned(),
                arguments,
            }),
        );
        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, None);
        wait(sink.sink(&event)).expect("the sink takes the event");
        assert_eq!(taken(&err), "> read_file {\"path\":\"notes.txt\"}\n");
    }

    /// JSON mode writes the event lines unchanged: what comes out is
    /// what went in, byte for byte the golden run's own lines.
    #[test]
    fn json_mode_writes_the_event_lines_unchanged() {
        let (out, err) = buffers();
        let sink = json_sink(&out);
        for event in the_golden_run() {
            wait(sink.sink(&event)).expect("the sink takes the event");
        }
        let written = taken(&out);
        let expected = format!("{}\n", EXAMPLE_RUN.lines().collect::<Vec<_>>().join("\n"));
        assert_eq!(written, expected, "the lines are unchanged");
        assert_eq!(taken(&err), "", "nothing goes to standard error");
    }

    /// A sink that cannot write stops the run: the error comes back.
    #[test]
    fn a_sink_that_cannot_write_hands_back_an_error() {
        struct Broken;
        impl std::io::Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("the pipe is closed"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let event = Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            1,
            1_765_300_000_123,
            Kind::MessageDelta(MessageDelta {
                text: "hello".to_owned(),
            }),
        );
        let sink = TextSink::new(Broken, Vec::new(), false, false, None);
        let error = wait(sink.sink(&event)).expect_err("a broken writer is an error");
        assert!(
            error.to_string().contains("standard output"),
            "the error says which stream: {error}"
        );

        let sink = JsonSink::new(Broken);
        let error = wait(sink.sink(&event)).expect_err("a broken writer is an error");
        assert!(
            error.to_string().contains("standard output"),
            "the error says which stream: {error}"
        );
    }

    /// The care a stream takes, in one function: to a terminal a
    /// control of direction comes out as `\u202e`, to a file the bytes
    /// are the ones that went in.
    #[test]
    fn for_stream_escapes_to_a_terminal_and_is_raw_to_a_file() {
        let text = "the line: \u{202e}reversed \u{1b}[31m";
        assert_eq!(
            for_stream(text, true),
            "the line: \\u202ereversed \\u001b[31m",
            "to a terminal the controls are written as \\u and four digits"
        );
        assert_eq!(
            for_stream(text, false),
            text,
            "to a file the bytes are the ones that went in"
        );
    }

    /// The escape covers the control class and the characters of
    /// direction: U+202E, U+2066 and U+061C are escaped, U+200B, a
    /// zero-width character, passes, and a carriage return is
    /// `\u000d`.
    #[test]
    fn the_escape_covers_the_control_class_and_the_controls_of_direction() {
        assert_eq!(escape_for_terminal("\u{202e}"), "\\u202e");
        assert_eq!(escape_for_terminal("\u{2066}"), "\\u2066");
        assert_eq!(escape_for_terminal("\u{061c}"), "\\u061c");
        assert_eq!(
            escape_for_terminal("a\u{200b}b"),
            "a\u{200b}b",
            "a zero-width character passes"
        );
        assert_eq!(escape_for_terminal("\r"), "\\u000d");
        // The twelve characters of direction, written out as the Unicode
        // class names them, and not read back from the constant: a
        // character taken out of the constant turns this loop red.
        let named: [char; 12] = [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ];
        assert_eq!(
            super::BIDI_CONTROLS.as_slice(),
            named.as_slice(),
            "the constant is exactly the class, nothing less and nothing more"
        );
        for character in named {
            let text = character.to_string();
            let escaped = escape_for_terminal(&text);
            assert_eq!(
                escaped,
                format!("\\u{:04x}", character as u32),
                "every character of direction is escaped: U+{:04X}",
                character as u32
            );
        }
    }

    /// A delta that holds a control of direction: to a terminal it is
    /// escaped, to a file it goes out as it came.
    #[test]
    fn a_control_of_direction_is_escaped_only_to_a_terminal() {
        let text = "read \u{202e}this";
        let event = Event::new(
            "3f9c1b7d2e5a4c6f8a0b1c2d3e4f5a6b",
            1,
            1_765_300_000_123,
            Kind::MessageDelta(MessageDelta {
                text: text.to_owned(),
            }),
        );

        let (out, err) = buffers();
        let sink = text_sink(&out, &err, true, false, None);
        wait(sink.sink(&event)).expect("the sink takes the event");
        assert_eq!(
            taken(&out),
            "read \\u202ethis",
            "the control of direction is written as \\u and four digits"
        );

        let (out, err) = buffers();
        let sink = text_sink(&out, &err, false, false, None);
        wait(sink.sink(&event)).expect("the sink takes the event");
        assert_eq!(
            taken(&out),
            text,
            "to a file the bytes come out as they came"
        );
    }

    /// The escape covers the Unicode control class and nothing else: a
    /// character outside it passes, and the two exceptions pass.
    #[test]
    fn the_escape_covers_exactly_the_control_class() {
        assert_eq!(escape_for_terminal("plain"), "plain");
        assert_eq!(escape_for_terminal("a\nb\tc"), "a\nb\tc");
        assert_eq!(escape_for_terminal("\u{9f}"), "\\u009f");
        assert_eq!(
            escape_for_terminal("\u{a0}"),
            "\u{a0}",
            "U+00A0 is no control"
        );
        assert_eq!(escape_for_terminal(""), "");
    }

    /// A cost in millionths reads as dollars with six decimals.
    #[test]
    fn a_cost_reads_as_dollars_with_six_decimals() {
        assert_eq!(dollars(286), "0.000286");
        assert_eq!(dollars(1_320_000), "1.320000");
        assert_eq!(dollars(0), "0.000000");
    }
}
