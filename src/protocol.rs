pub mod lines;

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::Utf8Error;

use serde::{Deserialize, Serialize};

use crate::images::ImageId;
use crate::names::{ImageName, VmId};

#[derive(PartialEq, Eq, Debug, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Resolve { name: ImageName },
    Start { image: ImageId, vm: VmId },
    // A struct variant, because serde accepts extra fields on a unit variant.
    Stop {},
    Delete { vm: VmId },
}

pub fn parse_request(line: &[u8]) -> Result<Request, MalformedRequest> {
    let text = std::str::from_utf8(line).map_err(MalformedRequest::NotUtf8)?;

    // serde also accepts the array form of a tagged enum.
    if !text.trim_ascii_start().starts_with('{') {
        return Err(MalformedRequest::NotAnObject);
    }

    serde_json::from_str(text).map_err(MalformedRequest::Json)
}

#[derive(Debug)]
pub enum MalformedRequest {
    NotUtf8(Utf8Error),
    NotAnObject,
    Json(serde_json::Error),
}

impl fmt::Display for MalformedRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotUtf8(error) => error.fmt(formatter),
            Self::NotAnObject => formatter.write_str("a request is a JSON object"),
            Self::Json(error) => error.fmt(formatter),
        }
    }
}

impl From<MalformedRequest> for RequestError {
    fn from(error: MalformedRequest) -> Self {
        Self::InvalidRequest {
            reason: error.to_string(),
        }
    }
}

#[derive(Debug)]
pub enum InvalidRequest {
    LineTooLong,
    VmAlreadyOnConnection,
}

impl fmt::Display for InvalidRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LineTooLong => formatter.write_str("the line is too long"),
            Self::VmAlreadyOnConnection => {
                formatter.write_str("the connection already has a running VM")
            }
        }
    }
}

impl From<InvalidRequest> for RequestError {
    fn from(error: InvalidRequest) -> Self {
        Self::InvalidRequest {
            reason: error.to_string(),
        }
    }
}

#[derive(PartialEq, Eq, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RequestError {
    UnknownImage,
    ImageTooLarge,
    /// The disks of the VM belong to this image.
    ImageMismatch {
        image: ImageId,
    },
    VmAlreadyRunning,
    VmLimitReached,
    StartFailed {
        reason: String,
        console: String,
    },
    InvalidRequest {
        reason: String,
    },
    Internal {
        reason: String,
    },
}

pub enum Response {
    Resolved { image: ImageId },
    Started { vsock: PathBuf, restarted: bool },
    Done,
    Error(RequestError),
}

#[derive(Serialize)]
struct Reply<'a> {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<&'a ImageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vsock: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    restarted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a RequestError>,
}

impl Response {
    pub fn to_line(&self) -> String {
        let done = Reply {
            ok: true,
            image: None,
            vsock: None,
            restarted: None,
            error: None,
        };
        let reply = match self {
            Self::Resolved { image } => Reply {
                image: Some(image),
                ..done
            },
            Self::Started { vsock, restarted } => Reply {
                vsock: Some(vsock),
                restarted: Some(*restarted),
                ..done
            },
            Self::Done => done,
            Self::Error(error) => Reply {
                ok: false,
                error: Some(error),
                ..done
            },
        };
        // Cannot fail: the only path is made of ASCII names.
        let mut line = serde_json::to_string(&reply).expect("a response is valid JSON");
        line.push('\n');
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::examples::image_id;
    use crate::names::examples::{image_name, vm_id};

    #[test]
    fn each_request_parses() {
        assert_eq!(
            parse_request(br#"{"request":"resolve","name":"app"}"#).unwrap(),
            Request::Resolve {
                name: image_name("app")
            }
        );
        let image = image_id('a');
        let start = format!(r#"{{"request":"start","image":"{image}","vm":"run-7"}}"#);
        assert_eq!(
            parse_request(start.as_bytes()).unwrap(),
            Request::Start {
                image,
                vm: vm_id("run-7")
            }
        );
        assert_eq!(
            parse_request(br#" {"request":"stop"}"#).unwrap(),
            Request::Stop {}
        );
        assert_eq!(
            parse_request(br#"{"request":"delete","vm":"run-7"}"#).unwrap(),
            Request::Delete { vm: vm_id("run-7") }
        );
    }

    #[test]
    fn bad_requests_are_refused() {
        let refused: [&[u8]; 11] = [
            br#"{"request":"resolve","name":"../app"}"#,
            br#"{"request":"start","image":"agent","vm":"a"}"#,
            br#"{"request":"reboot"}"#,
            br#"{"request":"delete","vm":"a","path":"/x"}"#,
            br#"{"request":"stop","vm":"a"}"#,
            br#"{"request":"delete","vm":"a","vm":"b"}"#,
            br#"{"request":"stop","request":"stop"}"#,
            br#"["stop"]"#,
            b"{\"request\":\"delete\",\"vm\":\"\xff\"}",
            br#"{"request":"stop"} x"#,
            b"stop",
        ];
        for line in refused {
            assert!(
                parse_request(line).is_err(),
                "accepted: {}",
                String::from_utf8_lossy(line)
            );
        }
    }

    #[test]
    fn bad_names_are_refused() {
        let long = "a".repeat(65);
        for text in ["", &long, "-a", "a/b", "a.b", "a_b", "..", "é"] {
            let line = format!(r#"{{"request":"delete","vm":"{text}"}}"#);
            assert!(parse_request(line.as_bytes()).is_err(), "accepted: {line}");
        }
    }

    #[test]
    fn each_response_is_one_json_line() {
        let image = image_id('a');
        let mismatch =
            format!(r#"{{"ok":false,"error":{{"type":"image_mismatch","image":"{image}"}}}}"#);
        let resolved = format!(r#"{{"ok":true,"image":"{image}"}}"#);
        let cases = [
            (
                Response::Resolved {
                    image: image.clone(),
                },
                resolved.as_str(),
            ),
            (
                Response::Error(RequestError::ImageMismatch { image }),
                mismatch.as_str(),
            ),
            (
                Response::Error(RequestError::ImageTooLarge),
                r#"{"ok":false,"error":{"type":"image_too_large"}}"#,
            ),
            (
                Response::Started {
                    vsock: "/run/segno-vmd/vsock/run-7/vsock.sock".into(),
                    restarted: false,
                },
                r#"{"ok":true,"vsock":"/run/segno-vmd/vsock/run-7/vsock.sock","restarted":false}"#,
            ),
            (Response::Done, r#"{"ok":true}"#),
            (
                Response::Error(RequestError::UnknownImage),
                r#"{"ok":false,"error":{"type":"unknown_image"}}"#,
            ),
            (
                Response::Error(RequestError::VmAlreadyRunning),
                r#"{"ok":false,"error":{"type":"vm_already_running"}}"#,
            ),
            (
                Response::Error(RequestError::VmLimitReached),
                r#"{"ok":false,"error":{"type":"vm_limit_reached"}}"#,
            ),
            (
                Response::Error(RequestError::StartFailed {
                    reason: "r".to_owned(),
                    console: "a\nb".to_owned(),
                }),
                r#"{"ok":false,"error":{"type":"start_failed","reason":"r","console":"a\nb"}}"#,
            ),
            (
                Response::Error(RequestError::InvalidRequest {
                    reason: "r".to_owned(),
                }),
                r#"{"ok":false,"error":{"type":"invalid_request","reason":"r"}}"#,
            ),
            (
                Response::Error(RequestError::Internal {
                    reason: "r".to_owned(),
                }),
                r#"{"ok":false,"error":{"type":"internal","reason":"r"}}"#,
            ),
        ];
        for (response, json) in cases {
            assert_eq!(response.to_line(), format!("{json}\n"));
        }
    }
}
