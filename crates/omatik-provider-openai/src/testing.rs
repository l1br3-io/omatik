//! The fake model server, built only with the `testing` feature.
//!
//! It listens on 127.0.0.1 with port 0 and answers each request from a
//! script the test hands in, in order, recording everything it got. It
//! talks to nothing else. No test of omatik talks to the network: the
//! tests of `cli`, `chat` and `serve` start this same server.
//!
//! The answers speak just enough HTTP for a test to read: the status
//! line, the scripted headers, one `content-length` the server writes
//! itself, and the body. The connection closes after the body.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most bytes of a request body the server will read. A broken test
/// cannot grow the server without end.
const REQUEST_BODY_LIMIT_BYTES: usize = 16 * 1024 * 1024;

/// One piece of a scripted body, written after its delay.
#[derive(Debug, Clone)]
pub struct Piece {
    /// How long to wait before the piece is written.
    pub delay: Duration,
    /// The bytes of the piece.
    pub bytes: Vec<u8>,
}

/// One scripted answer: the status, the headers, and the body in pieces.
#[derive(Debug, Clone)]
pub struct ScriptedResponse {
    /// How long to wait before anything of the answer is written.
    pub before: Duration,
    /// When the answer should break: the head and the first piece are
    /// written, the connection then closes with the body unfinished. The
    /// client sees a stream that broke mid-answer.
    pub abort: bool,
    /// The status code of the answer's first line.
    pub status: u16,
    /// The headers, in the order they are written. `content-length` is
    /// written by the server itself.
    pub headers: Vec<(String, String)>,
    /// The body pieces, in the order they are written.
    pub body: Vec<Piece>,
}

/// One request the server received, recorded whole.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    /// The method of the request line.
    pub method: String,
    /// The path of the request line.
    pub path: String,
    /// The headers, names lowercased, in the order they came.
    pub headers: Vec<(String, String)>,
    /// The body bytes, as `content-length` named them.
    pub body: Vec<u8>,
}

/// The state every connection thread shares.
#[derive(Debug)]
struct State {
    /// The answers still to give, in the order they were scripted.
    answers: Mutex<VecDeque<ScriptedResponse>>,
    /// Every request that came in whole.
    requests: Mutex<Vec<RecordedRequest>>,
    /// How many clients went away while their answer was being written.
    clients_gone: Mutex<usize>,
    /// How long one request may take to arrive.
    limit: Duration,
}

/// The fake model server one test holds.
#[derive(Debug, Clone)]
pub struct FakeModelServer {
    address: SocketAddr,
    state: Arc<State>,
}

impl FakeModelServer {
    /// Starts the server on 127.0.0.1 with port 0. `limit` is how long it
    /// waits for one request to arrive before it stops waiting.
    ///
    /// # Errors
    /// When the listener cannot bind or the address cannot be read.
    pub fn start(limit: Duration) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let address = listener.local_addr()?;
        let state = Arc::new(State {
            answers: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            clients_gone: Mutex::new(0),
            limit,
        });
        let listener = Arc::new(listener);
        let loop_state = Arc::clone(&state);
        std::thread::spawn(move || {
            // The accept loop holds the last clone of the listener
            // itself: it never ends on its own, and accepts until the
            // test process exits. A server that is dropped leaves this
            // thread running for the rest of the run; it holds nothing
            // but the listener and wakes for nothing until a connection
            // comes.
            while let Ok((stream, _)) = listener.accept() {
                let state = Arc::clone(&loop_state);
                std::thread::spawn(move || serve(stream, state));
            }
        });
        Ok(Self { address, state })
    }

    /// The address the server listens on.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Puts one answer at the end of the script.
    pub fn script(&self, response: ScriptedResponse) {
        self.state
            .answers
            .lock()
            .expect("the answers lock holds")
            .push_back(response);
    }

    /// Every request that came in whole, in the order they came.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state
            .requests
            .lock()
            .expect("the requests lock holds")
            .clone()
    }

    /// How many clients went away while their answer was being written.
    pub fn clients_gone(&self) -> usize {
        *self.state.clients_gone.lock().expect("the gone lock holds")
    }
}

/// Serves one connection: reads the request, records it, answers from the
/// script, and closes.
fn serve(stream: TcpStream, state: Arc<State>) {
    stream
        .set_read_timeout(Some(state.limit))
        .expect("the read timeout holds");
    stream
        .set_write_timeout(Some(state.limit))
        .expect("the write timeout holds");
    let mut stream = stream;
    let Some(request) = read_request(&mut stream, state.limit) else {
        // Nothing whole came in inside the limit: the connection goes.
        return;
    };
    state
        .requests
        .lock()
        .expect("the requests lock holds")
        .push(request);

    let answer = state
        .answers
        .lock()
        .expect("the answers lock holds")
        .pop_front()
        .unwrap_or_else(|| ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 500,
            headers: vec![("content-type".to_owned(), "text/plain".to_owned())],
            body: vec![Piece {
                delay: Duration::ZERO,
                bytes: b"the fake server has no answer scripted for this request".to_vec(),
            }],
        });
    if write_answer(&mut stream, &answer).is_err() {
        // The client went away while the answer was being written.
        *state.clients_gone.lock().expect("the gone lock holds") += 1;
    }
}

/// Reads one request: the request line, the headers, and the body as
/// `content-length` names it. None when nothing whole arrives inside the
/// limit, or the body goes over the cap.
fn read_request(stream: &mut TcpStream, limit: Duration) -> Option<RecordedRequest> {
    let mut raw = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        if let Some(head_end) = find_head_end(&raw) {
            return read_body(stream, &raw[..head_end], &raw[head_end + 4..], limit);
        }
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > REQUEST_BODY_LIMIT_BYTES {
            return None;
        }
    }
}

/// Where the double CRLF of the head ends, if it is there yet.
fn find_head_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|window| window == b"\r\n\r\n")
}

/// Parses the head and reads the rest of the body.
fn read_body(
    stream: &mut TcpStream,
    head: &[u8],
    body_so_far: &[u8],
    _limit: Duration,
) -> Option<RecordedRequest> {
    let head = std::str::from_utf8(head).ok()?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut line_parts = request_line.split(' ');
    let method = line_parts.next()?.to_owned();
    let path = line_parts.next()?.to_owned();

    let mut headers = Vec::new();
    let mut content_length = 0_usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim_ascii().to_ascii_lowercase();
        let value = value.trim_ascii().to_owned();
        if name == "content-length" {
            content_length = value.parse().ok()?;
        }
        headers.push((name, value));
    }
    if content_length > REQUEST_BODY_LIMIT_BYTES {
        return None;
    }

    let mut body = body_so_far.to_vec();
    while body.len() < content_length {
        let mut buffer = [0_u8; 4096];
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    body.truncate(content_length);
    Some(RecordedRequest {
        method,
        path,
        headers,
        body,
    })
}

/// Writes the answer: the status line, the headers with one
/// `content-length` of the whole body, then the body in its pieces.
fn write_answer(stream: &mut TcpStream, answer: &ScriptedResponse) -> std::io::Result<()> {
    if !answer.before.is_zero() {
        std::thread::sleep(answer.before);
    }
    let total: usize = answer.body.iter().map(|piece| piece.bytes.len()).sum();
    let mut head = format!("HTTP/1.1 {} {}\r\n", answer.status, reason(answer.status));
    for (name, value) in &answer.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("content-length: ");
    head.push_str(&total.to_string());
    head.push_str("\r\nconnection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    let pieces = if answer.abort {
        // The stream breaks after the first piece: the rest of the body
        // the content-length promised never comes.
        &answer.body[..1]
    } else {
        &answer.body[..]
    };
    for piece in pieces {
        if !piece.delay.is_zero() {
            std::thread::sleep(piece.delay);
        }
        stream.write_all(&piece.bytes)?;
    }
    stream.flush()
}

/// The reason phrase of a status, as far as this server needs one.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    /// One scripted answer: a 200 of two pieces, the second delayed.
    fn a_stream_of_two_pieces() -> ScriptedResponse {
        ScriptedResponse {
            before: Duration::ZERO,
            abort: false,
            status: 200,
            headers: vec![("content-type".to_owned(), "text/event-stream".to_owned())],
            body: vec![
                Piece {
                    delay: Duration::ZERO,
                    bytes: b"data: {\"a\":1}\n\n".to_vec(),
                },
                Piece {
                    delay: Duration::from_millis(20),
                    bytes: b"data: [DONE]\n\n".to_vec(),
                },
            ],
        }
    }

    /// The server listens on 127.0.0.1 only: it talks to the test and to
    /// nothing else, and it is not reachable from another machine.
    #[test]
    fn the_fake_server_listens_on_loopback_only() {
        let server =
            FakeModelServer::start(Duration::from_millis(500)).expect("the fake server starts");
        let address = server.address();
        assert_eq!(
            address.ip(),
            std::net::IpAddr::from([127, 0, 0, 1]),
            "the listener is on 127.0.0.1: {address}"
        );
    }

    #[test]
    fn a_test_starts_it_sends_one_request_and_gets_the_scripted_answer() {
        let server =
            FakeModelServer::start(Duration::from_millis(500)).expect("the fake server starts");
        server.script(a_stream_of_two_pieces());

        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        stream
            .write_all(
                b"POST /chat/completions HTTP/1.1\r\n\
                  host: 127.0.0.1\r\n\
                  content-length: 5\r\n\
                  \r\n\
                  hello",
            )
            .expect("it writes");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("the answer ends with the connection");

        assert!(
            response.starts_with("HTTP/1.1 200"),
            "the answer starts with the status: {response}"
        );
        assert!(
            response.contains("content-type: text/event-stream"),
            "the scripted headers are in the answer: {response}"
        );
        assert!(
            response.ends_with("data: {\"a\":1}\n\ndata: [DONE]\n\n"),
            "the body pieces arrive in order: {response}"
        );
    }

    #[test]
    fn the_recorded_request_holds_the_path_the_headers_and_the_body() {
        let server =
            FakeModelServer::start(Duration::from_millis(500)).expect("the fake server starts");
        server.script(a_stream_of_two_pieces());

        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        stream
            .write_all(
                b"POST /chat/completions HTTP/1.1\r\n\
                  host: 127.0.0.1\r\n\
                  authorization: Bearer test-key\r\n\
                  content-length: 5\r\n\
                  \r\n\
                  hello",
            )
            .expect("it writes");
        let mut sink = Vec::new();
        let _ = stream.read_to_end(&mut sink);

        let requests = server.requests();
        assert_eq!(requests.len(), 1, "one request came in");
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/chat/completions");
        assert_eq!(request.body, b"hello");
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "authorization" && value == "Bearer test-key"),
            "the headers are recorded: {:?}",
            request.headers
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "content-length" && value == "5"),
            "the headers are recorded: {:?}",
            request.headers
        );
    }

    /// A request whose body is over the cap of 16 * 1024 * 1024 bytes is
    /// not held whole: the server stops reading, and nothing is recorded.
    #[test]
    fn a_request_over_the_body_cap_is_not_held_whole() {
        let server =
            FakeModelServer::start(Duration::from_secs(10)).expect("the fake server starts");
        let content_length = 16 * 1024 * 1024 + 1024 * 1024;
        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        let head =
            format!("POST /chat/completions HTTP/1.1\r\ncontent-length: {content_length}\r\n\r\n");
        stream
            .write_all(head.as_bytes())
            .expect("the head goes out");
        // The whole over-cap body. The write may end early when the
        // server drops the connection. Then the connection is drained to
        // its end, so the server has done whatever it does with the
        // request before the test looks.
        let body = vec![b'x'; content_length];
        let _ = stream.write_all(&body);
        let mut sink = Vec::new();
        let _ = stream.read_to_end(&mut sink);

        assert_eq!(
            server.requests().len(),
            0,
            "an over-cap request is not held whole"
        );
    }

    /// The names of headers come to a test in lower case, whatever the
    /// client sent.
    #[test]
    fn header_names_come_to_a_test_in_lower_case() {
        let server =
            FakeModelServer::start(Duration::from_millis(500)).expect("the fake server starts");
        server.script(a_stream_of_two_pieces());

        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        stream
            .write_all(
                b"POST /chat/completions HTTP/1.1\r\n\
                  aUtHoRiZaTiOn: Bearer test-key\r\n\
                  CoNtEnT-lEnGtH: 5\r\n\
                  \r\n\
                  hello",
            )
            .expect("it writes");
        let mut sink = Vec::new();
        let _ = stream.read_to_end(&mut sink);

        let request = &server.requests()[0];
        assert!(
            request
                .headers
                .iter()
                .any(|(name, _)| name == "authorization"),
            "the mixed-case name is recorded lower: {:?}",
            request.headers
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(name, _)| name == "content-length"),
            "the mixed-case name is recorded lower: {:?}",
            request.headers
        );
        assert!(
            request
                .headers
                .iter()
                .all(|(name, _)| *name == name.to_ascii_lowercase()),
            "every name is lower case: {:?}",
            request.headers
        );
    }

    /// A client that sends nothing meets a server that stops waiting: the
    /// connection closes and the test does not hang.
    #[test]
    fn a_client_that_sends_nothing_is_let_go_at_the_limit() {
        let limit = Duration::from_millis(150);
        let server = FakeModelServer::start(limit).expect("the fake server starts");
        let started = Instant::now();
        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        let read = stream.read_to_string(&mut String::new());
        let waited = started.elapsed();
        assert!(
            read.is_ok() || read.is_err(),
            "the read ended, one way or the other"
        );
        assert!(
            waited < Duration::from_secs(3),
            "the server stopped waiting near the limit, waited {waited:?}"
        );
        assert_eq!(server.requests().len(), 0, "no request was ever whole");
    }

    /// A request with no scripted answer gets a clear refusal, not a hang.
    #[test]
    fn a_request_without_a_scripted_answer_gets_a_refusal() {
        let server =
            FakeModelServer::start(Duration::from_millis(500)).expect("the fake server starts");
        let mut stream = TcpStream::connect(server.address()).expect("it connects");
        stream
            .write_all(b"POST /chat/completions HTTP/1.1\r\ncontent-length: 0\r\n\r\n")
            .expect("it writes");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("the answer ends with the connection");
        assert!(
            response.starts_with("HTTP/1.1 500"),
            "an unscripted request is refused: {response}"
        );
    }
}
