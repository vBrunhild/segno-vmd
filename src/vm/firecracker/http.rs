use std::fmt;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::wait::{Interruption, Vigil};

const MAX_RESPONSE: usize = 64 * 1024;

pub struct HttpConnection {
    stream: UnixStream,
}

#[derive(Debug)]
pub enum ApiError {
    Refused(String),
    Interrupted(Interruption),
    Io(io::Error),
}

impl fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(message) => formatter.write_str(message),
            Self::Interrupted(interruption) => interruption.fmt(formatter),
            Self::Io(error) => write!(formatter, "API socket: {error}"),
        }
    }
}

impl From<io::Error> for ApiError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Interruption> for ApiError {
    fn from(interruption: Interruption) -> Self {
        Self::Interrupted(interruption)
    }
}

impl HttpConnection {
    pub fn open_when_listening(socket: &Path, vigil: &Vigil<'_>) -> Result<Self, ApiError> {
        loop {
            match UnixStream::connect(socket) {
                Ok(stream) => return Ok(Self { stream }),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) => {}
                Err(error) => return Err(error.into()),
            }

            vigil.pause(Duration::from_millis(10))?;
        }
    }

    pub fn request(
        &mut self,
        vigil: &Vigil<'_>,
        endpoint: &str,
        body: &serde_json::Value,
    ) -> Result<(), ApiError> {
        let body = body.to_string();
        let request = format!(
            "{endpoint} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        self.stream.write_all(request.as_bytes())?;

        let mut response = Vec::new();
        let (status, body) = loop {
            match parse_response(&response)? {
                ParsedResponse::Complete { status, body } => break (status, body),
                ParsedResponse::Incomplete => {}
            }

            vigil.until_readable(self.stream.as_fd())?;

            let mut chunk = [0; 4096];
            let count = self.stream.read(&mut chunk)?;

            if count == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
            }
            response.extend_from_slice(&chunk[..count]);
        };

        if (200..300).contains(&status) {
            return Ok(());
        }

        // A body of another form is reported as it is.
        let fault = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|body| Some(body.get("fault_message")?.as_str()?.to_owned()));
        Err(ApiError::Refused(fault.unwrap_or_else(|| {
            format!("status {status}: {}", String::from_utf8_lossy(&body))
        })))
    }
}

#[derive(PartialEq, Eq, Debug)]
enum ParsedResponse {
    Incomplete,
    Complete { status: u16, body: Vec<u8> },
}

fn parse_response(buffer: &[u8]) -> io::Result<ParsedResponse> {
    let invalid = |reason| io::Error::new(io::ErrorKind::InvalidData, reason);

    if buffer.len() > MAX_RESPONSE {
        return Err(invalid("the response is too large"));
    }

    let Some(head_length) = buffer.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
        return Ok(ParsedResponse::Incomplete);
    };
    let head = std::str::from_utf8(&buffer[..head_length])
        .map_err(|_| invalid("the response head is not text"))?;

    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|rest| rest.split(' ').next())
        .and_then(|code| code.parse().ok())
        .ok_or_else(|| invalid("no status line"))?;

    let length = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("Content-Length"))
        .map_or(Ok(0), |(_, value)| value.trim().parse::<usize>())
        .map_err(|_| invalid("bad Content-Length"))?;
    if length > MAX_RESPONSE {
        return Err(invalid("the response is too large"));
    }

    let received = &buffer[head_length + 4..];

    Ok(received
        .get(..length)
        .map_or(ParsedResponse::Incomplete, |body| {
            ParsedResponse::Complete {
                status,
                body: body.to_vec(),
            }
        }))
}

#[cfg(test)]
mod tests {
    use std::net::Shutdown;
    use std::thread;
    use std::time::Instant;

    use serde_json::json;

    use super::*;

    fn request_answered_with(chunks: &'static [&[u8]]) -> Result<(), ApiError> {
        let (stream, mut peer) = UnixStream::pair().unwrap();
        // Nothing is ever written to these, so they never wake the wait.
        let (child, _child_peer) = UnixStream::pair().unwrap();
        let (client, _client_peer) = UnixStream::pair().unwrap();
        let server = thread::spawn(move || {
            let mut request = [0; 4096];
            let count = peer.read(&mut request).unwrap();
            assert!(request[..count].starts_with(b"PUT /vsock HTTP/1.1\r\n"));
            assert!(request[..count].ends_with(b"Content-Length: 7\r\n\r\n{\"a\":1}"));
            for chunk in chunks {
                // The other side may be gone already.
                let _ = peer.write_all(chunk);
                thread::sleep(Duration::from_millis(5));
            }
            peer
        });
        let vigil = Vigil {
            process: child.as_fd(),
            client: client.as_fd(),
            deadline: Instant::now() + Duration::from_millis(500),
        };
        let mut connection = HttpConnection { stream };
        let result = connection.request(&vigil, "PUT /vsock", &json!({"a": 1}));
        drop(connection);
        drop(server.join().unwrap());
        result
    }

    #[test]
    fn success_statuses_are_accepted() {
        request_answered_with(&[b"HTTP/1.1 204 \r\nServer: Firecracker API\r\n\r\n"]).unwrap();
        request_answered_with(&[b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}"]).unwrap();
    }

    #[test]
    fn a_split_response_is_joined() {
        request_answered_with(&[b"HTTP/1.1 2", b"04 \r\n", b"\r\n"]).unwrap();
        request_answered_with(&[b"HTTP/1.1 200 \r\nContent-Length: 4\r\n\r\n{", b"  }"]).unwrap();
    }

    #[test]
    fn the_fault_message_is_the_error() {
        let result = request_answered_with(&[
            b"HTTP/1.1 400 \r\nContent-Length: 22\r\n\r\n{\"fault_message\":\"no\"}",
        ]);
        assert!(matches!(result, Err(ApiError::Refused(message)) if message == "no"));
    }

    #[test]
    fn a_large_response_is_refused() {
        let declared = request_answered_with(&[b"HTTP/1.1 200 \r\nContent-Length: 65537\r\n\r\n"]);
        assert!(matches!(declared, Err(ApiError::Io(_))));
        assert!(parse_response(&vec![b'a'; MAX_RESPONSE + 1]).is_err());
        assert_eq!(
            parse_response(b"HTTP/1.1 204 \r\n").unwrap(),
            ParsedResponse::Incomplete
        );
    }

    #[test]
    fn a_silent_server_times_out() {
        let result = request_answered_with(&[]);
        assert!(matches!(
            result,
            Err(ApiError::Interrupted(Interruption::TimedOut))
        ));
    }

    #[test]
    fn a_closed_client_aborts() {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let (child, _child_peer) = UnixStream::pair().unwrap();
        let (client, client_peer) = UnixStream::pair().unwrap();
        client_peer.shutdown(Shutdown::Write).unwrap();
        let vigil = Vigil {
            process: child.as_fd(),
            client: client.as_fd(),
            deadline: Instant::now() + Duration::from_secs(10),
        };
        let result = HttpConnection { stream }.request(&vigil, "PUT /vsock", &json!({}));
        assert!(matches!(
            result,
            Err(ApiError::Interrupted(Interruption::ClientClosed))
        ));
    }

    #[test]
    fn connect_gives_up_at_the_deadline() {
        let (child, _child_peer) = UnixStream::pair().unwrap();
        let (client, _client_peer) = UnixStream::pair().unwrap();
        let vigil = Vigil {
            process: child.as_fd(),
            client: client.as_fd(),
            deadline: Instant::now() + Duration::from_millis(30),
        };
        let result = HttpConnection::open_when_listening(Path::new("/nonexistent/socket"), &vigil);
        assert!(matches!(
            result,
            Err(ApiError::Interrupted(Interruption::TimedOut))
        ));
    }
}
