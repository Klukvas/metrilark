//! One `POST /v1/events` over a real TCP connection, as Caddy would send it.
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct Reply {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: serde_json::Value,
}

impl Reply {
    /// `status` of the only result of a single accepted or duplicate event.
    pub fn outcome(&self) -> &str {
        self.body["results"][0]["status"]
            .as_str()
            .unwrap_or_default()
    }

    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }
}

#[derive(Clone, Copy)]
pub enum Key<'a> {
    Public(&'a str),
    Backend(&'a str),
}

pub struct Post<'a> {
    pub key: Key<'a>,
    pub forwarded_for: Option<&'a str>,
    pub body: serde_json::Value,
}

const USER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0 Safari/537.36";

pub async fn post(addr: SocketAddr, request: Post<'_>) -> Reply {
    let mut stream = open(addr, request).await;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("read response");
    parse(&String::from_utf8(raw).expect("utf-8 response"))
}

/// A sent request whose response can still be pending at COMMIT.
pub async fn open(addr: SocketAddr, request: Post<'_>) -> TcpStream {
    let body = request.body.to_string();
    let credential = match request.key {
        Key::Public(id) => format!("X-Metrilark-Project: {id}\r\n"),
        Key::Backend(secret) => format!("Authorization: Bearer {secret}\r\n"),
    };
    let forwarded = request
        .forwarded_for
        .map(|address| format!("X-Forwarded-For: {address}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "POST /v1/events HTTP/1.1\r\nHost: ingest.test\r\nContent-Type: application/json\r\n\
         User-Agent: {USER_AGENT}\r\n{credential}{forwarded}Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).await.expect("connect ingest");
    stream
        .write_all(format!("{head}{body}").as_bytes())
        .await
        .expect("send request");
    stream
}

fn parse(raw: &str) -> Reply {
    let (head, body) = raw.split_once("\r\n\r\n").expect("response head");
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("status line");
    let retry_after = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("retry-after")
            .then(|| value.trim().to_owned())
    });
    Reply {
        status,
        retry_after,
        body: serde_json::from_str(body).unwrap_or(serde_json::Value::Null),
    }
}
