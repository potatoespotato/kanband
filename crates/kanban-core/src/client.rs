//! Клиент демона без зависимостей: HTTP/1.1 поверх `std::os::unix::net::UnixStream`.
//!
//! Один запрос — одно соединение (`Connection: close`).

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::api::{ApiError, ErrorKind};

/// `KANBAN_SOCKET`, иначе `$XDG_RUNTIME_DIR/kanban/kanban.sock`, иначе `/tmp/kanban-$USER/kanban.sock`.
pub fn default_socket() -> PathBuf {
    if let Some(path) = std::env::var_os("KANBAN_SOCKET") {
        return path.into();
    }
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(runtime) => PathBuf::from(runtime).join("kanban"),
        None => {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            PathBuf::from(format!("/tmp/kanban-{user}"))
        }
    };
    dir.join("kanban.sock")
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("демон недоступен ({path}): {source}")]
    Connect {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("обмен с демоном: {0}")]
    Io(#[from] std::io::Error),
    #[error("ответ демона не разобран: {0}")]
    Protocol(String),
    #[error("{0}")]
    Api(#[from] ApiError),
}

pub struct Client {
    socket: PathBuf,
    timeout: Duration,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            timeout: Duration::from_secs(60),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn is_up(&self) -> bool {
        self.call::<_, serde_json::Value>("/health", &serde_json::json!({}))
            .is_ok()
    }

    pub fn call<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        route: &str,
        body: &Req,
    ) -> Result<Resp, ClientError> {
        let body = serde_json::to_vec(body).map_err(|e| ClientError::Protocol(e.to_string()))?;
        let mut stream =
            UnixStream::connect(&self.socket).map_err(|source| ClientError::Connect {
                path: self.socket.clone(),
                source,
            })?;
        stream.set_read_timeout(Some(self.timeout))?;
        let head = format!(
            "POST {route} HTTP/1.1\r\nHost: kanban\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(&body)?;
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw)?;
        let (status, payload) = parse_response(&raw)?;
        if status == 200 {
            serde_json::from_slice(&payload).map_err(|e| ClientError::Protocol(e.to_string()))
        } else {
            let err = serde_json::from_slice::<ApiError>(&payload).unwrap_or_else(|_| ApiError {
                kind: ErrorKind::Internal,
                message: format!("HTTP {status}: {}", String::from_utf8_lossy(&payload)),
            });
            Err(err.into())
        }
    }
}

fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>), ClientError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| ClientError::Protocol("нет конца заголовков".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = &raw[split + 4..];
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ClientError::Protocol(format!("статус не разобран: {head}")))?;
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:")
            && l.to_ascii_lowercase().contains("chunked")
    });
    Ok((
        status,
        if chunked {
            dechunk(body)?
        } else {
            body.to_vec()
        },
    ))
}

fn dechunk(mut body: &[u8]) -> Result<Vec<u8>, ClientError> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| ClientError::Protocol("битый chunk".into()))?;
        let size_text = String::from_utf8_lossy(&body[..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| ClientError::Protocol(format!("размер chunk: {size_text}")))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size + 2 {
            return Err(ClientError::Protocol("chunk короче заявленного".into()));
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_length_and_chunked_bodies() {
        let plain = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(parse_response(plain).unwrap(), (200, b"{}".to_vec()));
        let chunked = b"HTTP/1.1 422 X\r\ntransfer-encoding: chunked\r\n\r\n3\r\n{\"a\r\n4\r\n\":1}\r\n0\r\n\r\n";
        assert_eq!(
            parse_response(chunked).unwrap(),
            (422, b"{\"a\":1}".to_vec())
        );
    }
}
