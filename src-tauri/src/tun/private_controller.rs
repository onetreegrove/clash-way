use serde_json::Value;
use std::{fmt, path::Path, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
    time::timeout,
};

#[cfg(not(test))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(test)]
const REQUEST_TIMEOUT: Duration = Duration::from_millis(300);
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RequestFailure {
    NotCommitted(String),
    CommittedUnknown(String),
}

impl fmt::Display for RequestFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCommitted(message) | Self::CommittedUnknown(message) => {
                formatter.write_str(message)
            }
        }
    }
}

pub(crate) async fn request(
    socket: &Path,
    method: &str,
    path: &str,
    secret: &str,
    body: Option<&Value>,
) -> Result<(u16, Vec<u8>), RequestFailure> {
    let body = match body {
        Some(body) => serde_json::to_vec(body).map_err(|error| {
            RequestFailure::NotCommitted(format!(
                "failed to encode private controller request: {error}"
            ))
        })?,
        None => Vec::new(),
    };
    let header = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {secret}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut request = header.into_bytes();
    request.extend_from_slice(&body);
    let mut fully_written = false;
    let result = timeout(REQUEST_TIMEOUT, async {
        let mut stream = UnixStream::connect(socket)
            .await
            .map_err(|error| format!("private controller connection failed: {error}"))?;
        let mut written = 0;
        while written < request.len() {
            let count = stream
                .write(&request[written..])
                .await
                .map_err(|error| format!("private controller request write failed: {error}"))?;
            if count == 0 {
                return Err("private controller request write returned zero bytes".into());
            }
            written += count;
        }
        fully_written = true;
        let mut response = Vec::new();
        stream
            .take((MAX_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut response)
            .await
            .map_err(|error| format!("private controller response read failed: {error}"))?;
        if response.len() > MAX_RESPONSE_BYTES {
            return Err("private controller response exceeds its fixed bound".into());
        }
        parse_response(response)
    })
    .await;
    match result {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(error)) if fully_written => Err(RequestFailure::CommittedUnknown(error)),
        Ok(Err(error)) => Err(RequestFailure::NotCommitted(error)),
        Err(_) if fully_written => Err(RequestFailure::CommittedUnknown(
            "private controller request timed out after its full request was written".into(),
        )),
        Err(_) => Err(RequestFailure::NotCommitted(
            "private controller request timed out before its full request was written".into(),
        )),
    }
}

fn parse_response(response: Vec<u8>) -> Result<(u16, Vec<u8>), String> {
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| "private controller returned malformed HTTP".to_string())?;
    let header = std::str::from_utf8(&response[..header_end])
        .map_err(|_| "private controller returned non-UTF8 HTTP headers".to_string())?;
    let status = header
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or_else(|| "private controller returned malformed HTTP status".to_string())?;
    Ok((status, response[header_end + 4..].to_vec()))
}
