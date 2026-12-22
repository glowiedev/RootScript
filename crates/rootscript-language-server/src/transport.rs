//! Reads and writes LSP messages (`Content-Length` framed JSON-RPC).
//!
//! `lsp_server::Connection::stdio` is not used: its reader thread stops for
//! good on the first payload that does not deserialize as a message, which
//! would take the whole server down. Reading here keeps the framing and the
//! payload separate, so a malformed payload is skipped and the next message
//! is read normally. Messages are still `lsp_server::Message`s and are
//! written with `Message::write`.

use std::io::{self, BufRead, Read, Write};

use lsp_server::Message;

/// Messages larger than this are refused (and skipped).
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum ReadError {
    /// The stream itself failed; nothing more can be read.
    Io(io::Error),
    /// One message was unusable. The stream is positioned after it.
    Malformed(String),
}

/// Reads the next message. `Ok(None)` means the input is closed.
pub fn read_message(input: &mut impl BufRead) -> Result<Option<Message>, ReadError> {
    let Some(body) = read_frame(input)? else { return Ok(None) };
    let text = String::from_utf8(body).map_err(|error| ReadError::Malformed(format!("message is not UTF-8: {error}")))?;
    match serde_json::from_str::<Message>(&text) {
        Ok(message) => Ok(Some(message)),
        Err(error) => Err(ReadError::Malformed(format!("not a JSON-RPC message ({error}): {}", preview(&text)))),
    }
}

/// Reads one frame's body.
fn read_frame(input: &mut impl BufRead) -> Result<Option<Vec<u8>>, ReadError> {
    let mut length: Option<usize> = None;
    let mut bad_header = None;
    let mut line = String::new();
    let mut saw_header = false;
    loop {
        line.clear();
        if input.read_line(&mut line).map_err(ReadError::Io)? == 0 {
            // End of input. A partial header block is dropped silently.
            return Ok(None);
        }
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            if saw_header {
                break;
            }
            // Stray blank lines between messages are harmless.
            continue;
        }
        saw_header = true;
        match header.split_once(':') {
            Some((name, value)) if name.trim().eq_ignore_ascii_case("content-length") => match value.trim().parse::<usize>() {
                Ok(n) => length = Some(n),
                Err(_) => bad_header = Some(format!("invalid Content-Length `{}`", value.trim())),
            },
            Some(_) => {} // Content-Type and anything else.
            None => bad_header = Some(format!("malformed header line {}", preview(header))),
        }
    }
    let Some(length) = length else {
        return Err(ReadError::Malformed(bad_header.unwrap_or_else(|| "message has no Content-Length header".into())));
    };
    if length > MAX_MESSAGE {
        // Skip the body so the next message can still be read.
        io::copy(&mut input.take(length as u64), &mut io::sink()).map_err(ReadError::Io)?;
        return Err(ReadError::Malformed(format!("message of {length} bytes is too large")));
    }
    let mut body = Vec::with_capacity(length);
    input.take(length as u64).read_to_end(&mut body).map_err(ReadError::Io)?;
    if body.len() < length {
        return Ok(None);
    }
    Ok(Some(body))
}

/// Writes one message and flushes it.
pub fn write_message(output: &mut impl Write, message: Message) -> io::Result<()> {
    message.write(output)
}

fn preview(text: &str) -> String {
    const LIMIT: usize = 200;
    if text.len() <= LIMIT {
        return format!("{text:?}");
    }
    let mut end = LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{:?}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(body: &str) -> String {
        format!("Content-Length: {}\r\n\r\n{body}", body.len())
    }

    fn read_all(input: &str) -> Vec<Result<String, String>> {
        let mut reader = io::BufReader::new(input.as_bytes());
        let mut out = Vec::new();
        loop {
            match read_message(&mut reader) {
                Ok(Some(Message::Request(request))) => out.push(Ok(request.method)),
                Ok(Some(Message::Notification(notification))) => out.push(Ok(notification.method)),
                Ok(Some(Message::Response(response))) => out.push(Ok(format!("response {}", response.id))),
                Ok(None) => return out,
                Err(ReadError::Malformed(message)) => out.push(Err(message)),
                Err(ReadError::Io(error)) => panic!("{error}"),
            }
        }
    }

    #[test]
    fn reads_framed_messages() {
        let input = frame(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#)
            + &format!("Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n{}", frame(r#"{"jsonrpc":"2.0","method":"initialized"}"#))
            + &frame(r#"{"jsonrpc":"2.0","id":7,"result":null}"#);
        let methods: Vec<String> = read_all(&input).into_iter().map(Result::unwrap).collect();
        assert_eq!(methods, ["initialize", "initialized", "response 7"]);
    }

    #[test]
    fn skips_malformed_payloads_and_keeps_reading() {
        let input = frame("{ not json") + &frame(r#"{"jsonrpc":"2.0","id":null}"#) + &frame("\"just a string\"") + &frame(r#"{"jsonrpc":"2.0","method":"exit"}"#);
        let results = read_all(&input);
        assert_eq!(results.len(), 4);
        assert!(results[..3].iter().all(Result::is_err), "{results:?}");
        assert_eq!(results[3], Ok("exit".to_string()));
    }

    #[test]
    fn tolerates_bad_headers_and_bare_newlines() {
        let body = r#"{"jsonrpc":"2.0","method":"exit"}"#;
        let input = format!("Content-Length: abc\r\n\r\n\nContent-Length: {}\n\n{body}", body.len());
        let results = read_all(&input);
        assert_eq!(results.len(), 2);
        assert!(results[0].as_ref().unwrap_err().contains("invalid Content-Length"));
        assert_eq!(results[1], Ok("exit".to_string()));
    }

    #[test]
    fn stops_cleanly_at_end_of_input() {
        assert!(read_all("").is_empty());
        assert!(read_all("Content-Length: 10\r\n\r\n{\"a\"").is_empty());
    }

    #[test]
    fn writes_what_it_reads() {
        let mut out = Vec::new();
        let message = Message::Notification(lsp_server::Notification::new("exit".into(), serde_json::Value::Null));
        write_message(&mut out, message).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(read_all(&text), [Ok("exit".to_string())]);
    }
}
