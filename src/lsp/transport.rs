//! JSON-RPC over stdio: `Content-Length` framing and message classification.

use serde_json::{json, Value};

/// Bodies larger than this are treated as a corrupt header rather than
/// allocated (real messages are a few megabytes at most).
const MAX_CONTENT_LENGTH: usize = 256 * 1024 * 1024;
/// Give up on a header block that has not ended after this many bytes.
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// JSON-RPC error code for a request the receiver does not implement.
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;

/// Why a frame could not be extracted from the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FrameError {
    /// A header block ended without a usable `Content-Length`.
    MissingContentLength,
    /// `Content-Length` was larger than [`MAX_CONTENT_LENGTH`].
    TooLarge(usize),
    /// No header terminator within [`MAX_HEADER_BYTES`].
    HeaderTooLong,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::MissingContentLength => write!(f, "header block without Content-Length"),
            FrameError::TooLarge(n) => write!(f, "Content-Length {n} is too large"),
            FrameError::HeaderTooLong => write!(f, "header block is too long"),
        }
    }
}

/// Incremental parser for `Content-Length` framed messages.
///
/// Feed it whatever the pipe delivers; it copes with headers and bodies split
/// at arbitrary byte boundaries, extra headers, `\n`-only line ends and
/// garbage between messages (reported as an error, then skipped).
#[derive(Default)]
pub(crate) struct FrameParser {
    buf: Vec<u8>,
    /// Length of the body being awaited once its header has been parsed.
    body_len: Option<usize>,
}

impl FrameParser {
    /// Append `bytes` and push every frame completed by them onto `out`.
    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut Vec<Result<Vec<u8>, FrameError>>) {
        self.buf.extend_from_slice(bytes);
        let mut pos = 0;
        loop {
            if let Some(len) = self.body_len {
                if self.buf.len() - pos < len {
                    break;
                }
                out.push(Ok(self.buf[pos..pos + len].to_vec()));
                pos += len;
                self.body_len = None;
                continue;
            }
            // Stray line breaks between messages are harmless.
            while matches!(self.buf.get(pos), Some(b'\r' | b'\n')) {
                pos += 1;
            }
            let rest = &self.buf[pos..];
            match find_header_end(rest) {
                Some((header_len, terminator_len)) => {
                    match content_length(&rest[..header_len]) {
                        Some(len) if len <= MAX_CONTENT_LENGTH => self.body_len = Some(len),
                        Some(len) => out.push(Err(FrameError::TooLarge(len))),
                        None => out.push(Err(FrameError::MissingContentLength)),
                    }
                    pos += header_len + terminator_len;
                }
                None => {
                    if rest.len() > MAX_HEADER_BYTES {
                        out.push(Err(FrameError::HeaderTooLong));
                        // Keep the tail: it may hold the start of a terminator.
                        pos = self.buf.len() - 3;
                    }
                    break;
                }
            }
        }
        self.buf.drain(..pos);
    }
}

/// Find the blank line ending a header block. Returns the header length and
/// the length of the terminator (`\n\n` or `\n\r\n`, the leading `\n` being
/// the end of the last header line).
fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(i) = buf[from..].iter().position(|&b| b == b'\n') {
        let nl = from + i;
        match buf.get(nl + 1..) {
            Some([b'\n', ..]) => return Some((nl, 2)),
            Some([b'\r', b'\n', ..]) => return Some((nl, 3)),
            _ => from = nl + 1,
        }
    }
    None
}

/// Extract `Content-Length` from a header block (the last one wins). Lines
/// that are not `Name: value` pairs are ignored.
fn content_length(header: &[u8]) -> Option<usize> {
    let mut found = None;
    for line in header.split(|&b| b == b'\n') {
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let name = line[..colon].trim_ascii();
        if name.eq_ignore_ascii_case(b"content-length") {
            let value = std::str::from_utf8(line[colon + 1..].trim_ascii()).ok();
            found = value.and_then(|v| v.parse::<usize>().ok()).or(found);
        }
    }
    found
}

/// Write `body` to `out` as one framed message.
pub(crate) fn write_frame(out: &mut impl std::io::Write, body: &[u8]) -> std::io::Result<()> {
    write!(out, "Content-Length: {}\r\n\r\n", body.len())?;
    out.write_all(body)
}

/// `body` as one framed message.
#[cfg(test)]
pub(crate) fn encode_frame(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    write_frame(&mut out, body).expect("writing to a Vec cannot fail");
    out
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
}

/// A message received from the server.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Incoming {
    /// The server asks us something; `id` is echoed back verbatim.
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// Answer to one of our requests (our ids are always integers).
    Response {
        id: i64,
        result: Result<Value, RpcError>,
    },
}

impl Incoming {
    /// Classify a decoded JSON-RPC message. `None` for anything that is not a
    /// request, a notification or a response to an integer id.
    pub(crate) fn from_value(value: Value) -> Option<Incoming> {
        let Value::Object(mut map) = value else {
            return None;
        };
        let id = map.remove("id").filter(|id| !id.is_null());
        if let Some(Value::String(method)) = map.remove("method") {
            let params = map.remove("params").unwrap_or(Value::Null);
            return Some(match id {
                Some(id) => Incoming::Request { id, method, params },
                None => Incoming::Notification { method, params },
            });
        }
        let id = id?.as_i64()?;
        let result = match map.remove("error").filter(|e| !e.is_null()) {
            Some(error) => Err(RpcError {
                code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                message: error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string(),
            }),
            None => Ok(map.remove("result").unwrap_or(Value::Null)),
        };
        Some(Incoming::Response { id, result })
    }
}

/// Build a request. `Value::Null` params are omitted, as JSON-RPC only allows
/// structured values there.
pub(crate) fn request(id: i64, method: &str, params: Value) -> Value {
    let mut message = json!({ "jsonrpc": "2.0", "id": id, "method": method });
    set_params(&mut message, params);
    message
}

/// Build a notification. `Value::Null` params are omitted.
pub(crate) fn notification(method: &str, params: Value) -> Value {
    let mut message = json!({ "jsonrpc": "2.0", "method": method });
    set_params(&mut message, params);
    message
}

fn set_params(message: &mut Value, params: Value) {
    if let (Value::Object(map), false) = (message, params.is_null()) {
        map.insert("params".into(), params);
    }
}

/// Build the answer to a server request.
pub(crate) fn response(id: Value, result: Result<Value, RpcError>) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(e) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": e.code, "message": e.message },
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(parser: &mut FrameParser, bytes: &[u8]) -> Vec<Result<Vec<u8>, FrameError>> {
        let mut out = Vec::new();
        parser.push(bytes, &mut out);
        out
    }

    /// Tiny deterministic PRNG (xorshift) so chunking tests need no extra crate.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn sample_stream() -> (Vec<u8>, Vec<Vec<u8>>) {
        let bodies: Vec<Vec<u8>> = vec![
            br#"{"jsonrpc":"2.0","id":1,"result":null}"#.to_vec(),
            "{\"method\":\"x\",\"params\":\"héllo 😀 \\r\\n\\r\\n\"}"
                .as_bytes()
                .to_vec(),
            Vec::new(),
            b"Content-Length: 5\r\n\r\nabcde".to_vec(),
            vec![b'x'; 70_000],
        ];
        let mut stream = Vec::new();
        for (i, body) in bodies.iter().enumerate() {
            match i % 3 {
                0 => stream.extend(encode_frame(body)),
                1 => stream.extend(
                    format!(
                        "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length:{}\r\n\r\n",
                        body.len()
                    )
                    .into_bytes(),
                ),
                _ => stream.extend(format!("CONTENT-LENGTH:   {}  \n\n", body.len()).into_bytes()),
            }
            if i % 3 != 0 {
                stream.extend_from_slice(body);
            }
        }
        (stream, bodies)
    }

    #[test]
    fn parses_whole_stream_at_once() {
        let (stream, bodies) = sample_stream();
        let got = frames(&mut FrameParser::default(), &stream);
        assert_eq!(got, bodies.into_iter().map(Ok).collect::<Vec<_>>());
    }

    #[test]
    fn parses_byte_by_byte() {
        let (stream, bodies) = sample_stream();
        let mut parser = FrameParser::default();
        let mut got = Vec::new();
        for b in &stream {
            parser.push(std::slice::from_ref(b), &mut got);
        }
        assert_eq!(got, bodies.into_iter().map(Ok).collect::<Vec<_>>());
        assert!(parser.buf.is_empty());
    }

    #[test]
    fn parses_random_chunks() {
        let (stream, bodies) = sample_stream();
        let expected: Vec<_> = bodies.into_iter().map(Ok).collect();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for round in 0..200 {
            let max = [3, 17, 300, 9000][round % 4];
            let mut parser = FrameParser::default();
            let mut got = Vec::new();
            let mut rest = &stream[..];
            while !rest.is_empty() {
                let n = (rng.next() as usize % max + 1).min(rest.len());
                parser.push(&rest[..n], &mut got);
                rest = &rest[n..];
            }
            assert_eq!(got, expected, "round {round}");
        }
    }

    #[test]
    fn recovers_from_garbage_and_bad_headers() {
        let mut parser = FrameParser::default();
        let mut stream = b"\r\n\r\nContent-Type: x\r\n\r\n".to_vec();
        stream.extend(b"Content-Length: nope\r\n\r\n");
        stream.extend(b"Content-Length: 99999999999\r\n\r\n");
        // A stray log line directly before a header is tolerated.
        stream.extend(b"server starting...\nContent-Length: 2\r\n\r\n{}");
        stream.extend(encode_frame(b"[1]"));
        assert_eq!(
            frames(&mut parser, &stream),
            vec![
                Err(FrameError::MissingContentLength),
                Err(FrameError::MissingContentLength),
                Err(FrameError::TooLarge(99_999_999_999)),
                Ok(b"{}".to_vec()),
                Ok(b"[1]".to_vec()),
            ]
        );
    }

    #[test]
    fn endless_header_is_bounded() {
        let mut parser = FrameParser::default();
        let mut got = Vec::new();
        for _ in 0..10 {
            parser.push(&[b'a'; 4096], &mut got);
            assert!(parser.buf.len() <= MAX_HEADER_BYTES + 4096);
        }
        assert!(got.contains(&Err(FrameError::HeaderTooLong)));
        got.clear();
        // The stream recovers once a well-formed frame shows up.
        parser.push(b"\r\n\r\n", &mut got);
        parser.push(&encode_frame(b"ok"), &mut got);
        assert_eq!(got.last(), Some(&Ok(b"ok".to_vec())));
    }

    #[test]
    fn last_content_length_wins_and_names_are_case_insensitive() {
        assert_eq!(
            content_length(b"Content-Length: 1\r\ncontent-LENGTH: 7\r"),
            Some(7)
        );
        assert_eq!(
            content_length(b"Content-Length: 4\r\nContent-Length: x"),
            Some(4)
        );
        assert_eq!(content_length(b"X-Content-Length: 4"), None);
        assert_eq!(content_length(b"Content-Length: -4"), None);
        assert_eq!(content_length(b""), None);
    }

    #[test]
    fn classifies_messages() {
        let v = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        assert_eq!(
            Incoming::from_value(v(r#"{"jsonrpc":"2.0","id":"a","method":"m","params":[1]}"#)),
            Some(Incoming::Request {
                id: json!("a"),
                method: "m".into(),
                params: json!([1])
            })
        );
        assert_eq!(
            Incoming::from_value(v(r#"{"jsonrpc":"2.0","method":"m"}"#)),
            Some(Incoming::Notification {
                method: "m".into(),
                params: Value::Null
            })
        );
        assert_eq!(
            Incoming::from_value(v(r#"{"id":null,"method":"m","params":{}}"#)),
            Some(Incoming::Notification {
                method: "m".into(),
                params: json!({})
            })
        );
        assert_eq!(
            Incoming::from_value(v(r#"{"jsonrpc":"2.0","id":3,"result":{"a":1}}"#)),
            Some(Incoming::Response {
                id: 3,
                result: Ok(json!({"a": 1}))
            })
        );
        assert_eq!(
            Incoming::from_value(v(r#"{"jsonrpc":"2.0","id":3,"result":null,"error":null}"#)),
            Some(Incoming::Response {
                id: 3,
                result: Ok(Value::Null)
            })
        );
        assert_eq!(
            Incoming::from_value(v(r#"{"id":4,"error":{"code":-32601,"message":"nope"}}"#)),
            Some(Incoming::Response {
                id: 4,
                result: Err(RpcError {
                    code: -32601,
                    message: "nope".into()
                })
            })
        );
        assert_eq!(Incoming::from_value(v(r#"{"id":"str","result":1}"#)), None);
        assert_eq!(Incoming::from_value(v(r#"{"result":1}"#)), None);
        assert_eq!(Incoming::from_value(v("[1,2]")), None);
        assert_eq!(Incoming::from_value(v("null")), None);
    }

    #[test]
    fn builds_messages() {
        assert_eq!(
            request(7, "a/b", json!({"x": 1})),
            json!({"jsonrpc": "2.0", "id": 7, "method": "a/b", "params": {"x": 1}})
        );
        assert_eq!(
            notification("exit", Value::Null),
            json!({"jsonrpc": "2.0", "method": "exit"})
        );
        assert_eq!(
            request(1, "shutdown", Value::Null),
            json!({"jsonrpc": "2.0", "id": 1, "method": "shutdown"})
        );
        assert_eq!(
            response(json!("id"), Ok(Value::Null)),
            json!({"jsonrpc": "2.0", "id": "id", "result": null})
        );
        assert_eq!(
            response(
                json!(1),
                Err(RpcError {
                    code: METHOD_NOT_FOUND,
                    message: "m".into()
                })
            ),
            json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32601, "message": "m"}})
        );
    }
}
