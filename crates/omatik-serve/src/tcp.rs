//! A client of the tests: plain TCP to the server, HTTP/1.1 by hand.
//!
//! Built only with the `testing` feature, off by default. There is no
//! HTTP client crate and no network: a test connects to 127.0.0.1 on a
//! port the server took, writes one request, and reads the answer —
//! the status and the headers, then the body line by line for a stream
//! or whole for a body. The answers come from the server under test,
//! so every bound a test needs is given at [`Client::connect`]: a read
//! that waits longer ends with an error, and a wrong design fails
//! instead of hanging.
//!
//! The framing of a body is taken from the answer's own headers:
//! `content-length` for a fixed body, `transfer-encoding: chunked` for
//! a stream, and the end of the connection when the answer names
//! neither.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// How many bytes one read of the socket takes at a time.
const PIECE: usize = 4 * 1024;

/// One connected client. Dropping it closes the connection: a test
/// that wants the server to see a client gone drops the value.
pub struct Client {
    wire: Wire,
    /// How the body of the answer is framed, as its headers said.
    framing: Framing,
    /// Whether a body has been begun and not walked to its end: the
    /// head was read, and its body is still to come on the socket.
    pending: bool,
    /// The `Host` a request names when the test hands in no other:
    /// the address the client connected to.
    host: String,
}

/// How a body is framed, and where the reading stands in it.
enum Framing {
    /// `content-length` named it; this many bytes are still to come.
    Length(u64),
    /// `transfer-encoding: chunked` framed it. `remaining` is how many
    /// bytes the chunk being read still holds; `None` when the next
    /// size line is due. `done` is passed when the last size line was
    /// read and the trailers were walked past.
    Chunked { remaining: Option<u64>, done: bool },
    /// Neither header came: the body ends with the connection.
    UntilClose,
}

/// The head of one answer: the status, and the headers as they came,
/// in order.
#[derive(Debug)]
pub struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Head {
    /// The status code of the answer's first line.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The one value of a header, by its name in lower case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header_name, _)| header_name == name)
            .map(|(_, value)| value.as_str())
    }
}

impl Client {
    /// Connects to the server at `address`. `timeout` is the bound on
    /// one read and one write of the socket: a test that expects a
    /// line within it gets one, and a test whose design never brings
    /// one fails with an error instead of hanging.
    ///
    /// # Errors
    /// When the connection cannot be made, or the timeouts cannot be
    /// set.
    pub fn connect(address: SocketAddr, timeout: Duration) -> io::Result<Self> {
        let stream = TcpStream::connect(address)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self {
            wire: Wire {
                stream,
                bytes: Vec::new(),
            },
            framing: Framing::UntilClose,
            pending: false,
            host: address.to_string(),
        })
    }

    /// Sends one request and reads the answer's head back. The body is
    /// not read: a stream is read line by line with [`Client::body_line`],
    /// and a whole body with [`Client::body_bytes`]. An earlier answer
    /// whose body no test ever read is walked past first, so this head
    /// is read from where it starts. After an answer that names
    /// `connection: close` there is nothing to walk past: the
    /// connection ended, and the test makes a new client. The `Host`
    /// header names the
    /// address the client connected to, unless `host` hands in
    /// another; the head is read even when the write ended early — a
    /// server that answers and closes while a body is still being
    /// written (a body over its limit, say) is answered, not lost.
    ///
    /// # Errors
    /// When no whole head came back inside the timeout, or the head's
    /// first line is no answer line.
    pub fn request(
        &mut self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&str>,
        host: Option<&str>,
    ) -> io::Result<Head> {
        if self.pending {
            while self.next_byte()?.is_some() {}
            self.pending = false;
        }
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nhost: {}\r\n",
            host.unwrap_or(&self.host)
        );
        if let Some(token) = token {
            head.push_str(&format!("authorization: Bearer {token}\r\n"));
        }
        if let Some(body) = body {
            head.push_str("content-type: application/json\r\n");
            head.push_str(&format!("content-length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        // The body goes with the head. A write that the server cut
        // short is left as it is: a server that answers and closes
        // while a body is still being written (a body over its limit,
        // say) has its answer read, and the read's own error says
        // what happened when no answer came.
        self.wire.stream.write_all(head.as_bytes()).ok();
        if let Some(body) = body {
            self.wire.stream.write_all(body.as_bytes()).ok();
        }
        self.read_head()
    }

    /// Sends one request the test wrote itself, and reads the answer's
    /// head back: a header a test wants spelled its own way (a
    /// content type that is not JSON, say), spelled here.
    ///
    /// # Errors
    /// The same as [`Client::request`].
    pub fn send_raw(&mut self, request: &str) -> io::Result<Head> {
        if self.pending {
            while self.next_byte()?.is_some() {}
            self.pending = false;
        }
        self.wire.stream.write_all(request.as_bytes()).ok();
        self.read_head()
    }

    /// Whether the server ended the connection: the next read on the
    /// same socket ends at once, with an end of the connection or a
    /// reset. A read that waits for its bound is a server that kept
    /// the connection open. A test that read an answer naming
    /// `connection: close` asserts this.
    pub fn server_ended(&mut self) -> bool {
        match self.send_raw("GET /v1/runs HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n") {
            Err(error) => matches!(
                error.kind(),
                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
            ),
            Ok(_) => false,
        }
    }

    /// Reads the head: the status line, then the headers up to the
    /// empty line, and takes the body's framing from them.
    fn read_head(&mut self) -> io::Result<Head> {
        let mut status = None;
        let mut headers = Vec::new();
        loop {
            let Some(line) = self.wire.take_line()? else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the answer ended before its head was whole",
                ));
            };
            let line = String::from_utf8_lossy(&line);
            let Some((name, value)) = line.split_once(':') else {
                if status.is_some() && line.is_empty() {
                    // The empty line ends the head.
                    break;
                }
                if status.is_none() {
                    // The first line: `HTTP/1.1 200 OK`.
                    let mut parts = line.split(' ');
                    let word = parts.next().unwrap_or_default();
                    if !word.starts_with("HTTP/") {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("the first line is no answer line: {line}"),
                        ));
                    }
                    status = parts.next().and_then(|code| code.parse().ok());
                    continue;
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a header line with no colon: {line}"),
                ));
            };
            if status.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a header came before the status line",
                ));
            }
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
        let status = status.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "the answer had no status line")
        })?;
        self.framing = if headers
            .iter()
            .any(|(name, value)| name == "transfer-encoding" && value.contains("chunked"))
        {
            Framing::Chunked {
                remaining: None,
                done: false,
            }
        } else if let Some((_, length)) = headers.iter().find(|(name, _)| name == "content-length")
            && let Ok(length) = length.parse()
        {
            Framing::Length(length)
        } else {
            Framing::UntilClose
        };
        self.pending = true;
        Ok(Head { status, headers })
    }

    /// The next line of the body, decoded, without its line break.
    /// `None` when the body ended before the line.
    ///
    /// # Errors
    /// When the read passes the timeout, or the framing lies: a body
    /// that ends behind a half line, a chunk that names more than the
    /// connection holds.
    pub fn body_line(&mut self) -> io::Result<Option<String>> {
        let mut line = Vec::new();
        while let Some(byte) = self.next_byte()? {
            if byte == b'\n' {
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
            }
            line.push(byte);
        }
        if line.is_empty() {
            return Ok(None);
        }
        // The body ended behind a half line. That is the server's
        // doing, not the end of a line, and a test is not told it
        // whole: the bytes are an error, never a line.
        Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the body ended behind a half line",
        ))
    }

    /// The whole body, decoded, byte for byte as it was framed.
    ///
    /// # Errors
    /// The same as [`Client::body_line`].
    pub fn body_bytes(&mut self) -> io::Result<Vec<u8>> {
        let mut body = Vec::new();
        while let Some(byte) = self.next_byte()? {
            body.push(byte);
        }
        Ok(body)
    }

    /// One decoded byte of the body, or none at its end.
    fn next_byte(&mut self) -> io::Result<Option<u8>> {
        loop {
            match self.framing {
                Framing::Length(remaining) => {
                    if remaining == 0 {
                        return Ok(None);
                    }
                    let Some(byte) = self.wire.take_byte()? else {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the body ended before its content-length",
                        ));
                    };
                    self.framing = Framing::Length(remaining.saturating_sub(1));
                    return Ok(Some(byte));
                }
                Framing::Chunked { remaining, done } => {
                    if done {
                        return Ok(None);
                    }
                    if remaining == Some(0) {
                        // The chunk is whole: its trailing empty line,
                        // then the next size line.
                        self.wire.take_line()?; // "\r\n" behind the chunk
                        self.framing = Framing::Chunked {
                            remaining: None,
                            done,
                        };
                        continue;
                    }
                    let Some(remaining) = remaining else {
                        // A size line is due.
                        let Some(size_line) = self.wire.take_line()? else {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "the body ended where a chunk size was due",
                            ));
                        };
                        let size_line = String::from_utf8_lossy(&size_line);
                        let size_text = size_line.split(';').next().unwrap_or_default();
                        let size = u64::from_str_radix(size_text.trim(), 16).map_err(|_| {
                            io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("a chunk size that is not hex: {size_line}"),
                            )
                        })?;
                        if size == 0 {
                            // The last chunk: walk past the trailers to
                            // the empty line that ends them.
                            loop {
                                match self.wire.take_line()? {
                                    None => break,
                                    Some(line) if line.is_empty() => break,
                                    Some(_) => {}
                                }
                            }
                            self.framing = Framing::Chunked {
                                remaining: None,
                                done: true,
                            };
                            return self.next_byte();
                        }
                        self.framing = Framing::Chunked {
                            remaining: Some(size),
                            done,
                        };
                        continue;
                    };
                    let Some(byte) = self.wire.take_byte()? else {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the body ended in the middle of a chunk",
                        ));
                    };
                    self.framing = Framing::Chunked {
                        remaining: Some(remaining.saturating_sub(1)),
                        done,
                    };
                    return Ok(Some(byte));
                }
                Framing::UntilClose => return self.wire.take_byte(),
            }
        }
    }
}

/// The socket, and the bytes read from it that no line or count has
/// taken yet.
struct Wire {
    stream: TcpStream,
    bytes: Vec<u8>,
}

impl Wire {
    /// One read of the socket, appended to what is not taken yet.
    fn fill(&mut self) -> io::Result<usize> {
        let mut piece = [0u8; PIECE];
        let read = self.stream.read(&mut piece)?;
        self.bytes.extend_from_slice(&piece[..read]);
        Ok(read)
    }

    /// One byte, or none when the connection ended with nothing left.
    fn take_byte(&mut self) -> io::Result<Option<u8>> {
        if self.bytes.is_empty() && self.fill()? == 0 {
            return Ok(None);
        }
        Ok(Some(self.bytes.remove(0)))
    }

    /// The bytes up to the next line break, without it, or none when
    /// the connection ended with nothing left. A connection that ends
    /// behind a half line is an error: whatever was gathered is not a
    /// line.
    fn take_line(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(at) = self.bytes.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.bytes.drain(..at).collect();
                self.bytes.remove(0); // the line break itself
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(line));
            }
            if self.fill()? == 0 {
                if self.bytes.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the connection ended behind a half line",
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    use super::Client;

    /// One answer on a socket the test holds, then the socket closes.
    fn an_answer_server(
        answer: &'static str,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("the listener binds");
        let address = listener.local_addr().expect("the address is read");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("one connection comes");
            // The request is read until the empty line; the body is not
            // wanted here.
            let mut buf = [0u8; 4096];
            let mut got = Vec::new();
            loop {
                let read = stream.read(&mut buf).expect("the read holds");
                got.extend_from_slice(&buf[..read]);
                if got.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            stream
                .write_all(answer.as_bytes())
                .expect("the answer goes out");
            // The socket closes when the value drops.
        });
        (address, handle)
    }

    /// A content-length body comes back whole.
    #[test]
    fn a_content_length_body_is_read_byte_for_byte() {
        let (address, server) = an_answer_server(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 9\r\n\r\n{\"a\":42}\n",
        );
        let mut client = Client::connect(address, Duration::from_secs(5)).expect("it connects");
        let head = client
            .request("GET", "/v1/runs", None, None, None)
            .expect("the head is read");
        assert_eq!(head.status(), 200);
        assert_eq!(head.header("content-type"), Some("application/json"));
        let body = client.body_bytes().expect("the body is read");
        assert_eq!(body, b"{\"a\":42}\n");
        server.join().expect("the server thread ends");
    }

    /// A chunked body is decoded: the chunk framing never shows in
    /// what the client hands over, line by line or whole.
    #[test]
    fn a_chunked_body_is_decoded_line_by_line_and_whole() {
        let (address, server) = an_answer_server(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
             transfer-encoding: chunked\r\n\r\n\
             11\r\nid: 1\r\nevent: a\r\n\r\n\
             9\r\ndata: x\r\n\r\n\
             0\r\n\r\n",
        );
        let mut client = Client::connect(address, Duration::from_secs(5)).expect("it connects");
        client
            .request("POST", "/v1/runs", None, None, None)
            .expect("the head is read");
        let first = client.body_line().expect("the line is read");
        assert_eq!(first.as_deref(), Some("id: 1"));
        let second = client.body_line().expect("the line is read");
        assert_eq!(second.as_deref(), Some("event: a"));
        let third = client.body_line().expect("the line is read");
        assert_eq!(third.as_deref(), Some("data: x"));
        assert_eq!(
            client.body_line().expect("the end is seen"),
            None,
            "the body is over"
        );
        server.join().expect("the server thread ends");
    }

    /// A body with neither header ends with the connection.
    #[test]
    fn a_body_with_no_framing_ends_with_the_connection() {
        let (address, server) =
            an_answer_server("HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\r\none\ntwo\n");
        let mut client = Client::connect(address, Duration::from_secs(5)).expect("it connects");
        client
            .request("GET", "/", None, None, None)
            .expect("the head");
        assert_eq!(
            client.body_line().expect("the line"),
            Some("one".to_owned())
        );
        assert_eq!(
            client.body_line().expect("the line"),
            Some("two".to_owned())
        );
        assert_eq!(client.body_line().expect("the end"), None);
        server.join().expect("the server thread ends");
    }

    /// A read that waits past its bound ends with an error, not a
    /// hang: a server that answers nothing loses the test, not the
    /// run.
    #[test]
    fn a_read_past_its_bound_ends_with_an_error() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("the listener binds");
        let address = listener.local_addr().expect("the address is read");
        let server = std::thread::spawn(move || {
            // The connection is taken and nothing is ever written.
            let (_stream, _) = listener.accept().expect("one connection comes");
            std::thread::sleep(Duration::from_secs(2));
        });
        let mut client = Client::connect(address, Duration::from_millis(200)).expect("it connects");
        let error = client
            .request("GET", "/", None, None, None)
            .expect_err("nothing comes in time");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");
        server.join().expect("the server thread ends");
    }
}
