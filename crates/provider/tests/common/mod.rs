//! Loopback HTTP doors for the tests. A door reads the whole request before it answers: a socket
//! closed with unread bytes sends RST, and the client sees a reset instead of the answer.
#![allow(dead_code)]

use std::io::{Error, ErrorKind, Read, Result};
use std::net::{Shutdown, TcpStream};

/// One request as it arrived: the head up to and including the blank line, then the body.
pub struct Request {
    pub head: String,
    pub body: Vec<u8>,
}

impl Request {
    /// `POST /v1/chat/completions HTTP/1.1`.
    pub fn line(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }

    pub fn path(&self) -> &str {
        self.line().split_whitespace().nth(1).unwrap_or("")
    }
}

/// Reads the head to `\r\n\r\n`, then `Content-Length` bytes of body.
pub fn read_request(conn: &mut TcpStream) -> Result<Request> {
    let mut got = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = conn.read(&mut chunk)?;
        if n == 0 {
            return Err(Error::new(
                ErrorKind::UnexpectedEof,
                "closed inside the head",
            ));
        }
        got.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&got[..end]).into_owned();
    let len = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = got.split_off(end);
    if body.len() < len {
        let mut rest = vec![0u8; len - body.len()];
        conn.read_exact(&mut rest)?;
        body.extend_from_slice(&rest);
    }
    body.truncate(len);
    Ok(Request { head, body })
}

/// Ends the answer with a FIN: what was written is delivered before the client sees EOF.
pub fn finish(conn: TcpStream) {
    let _ = conn.shutdown(Shutdown::Write);
}
