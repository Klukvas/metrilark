//! Ordinary HTTP/1 keepalive regressions: early responses must leave the
//! upstream connection usable after a bounded request body finishes arriving.
use super::{super::*, support::*};
use crate::SourceClass;
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, tcp::OwnedReadHalf},
    task::JoinHandle,
    time::{Instant, timeout},
};

struct Server(JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn connect(router: axum::Router) -> (Server, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = Server(tokio::spawn(async move {
        axum::serve(listener, router).await.expect("server");
    }));
    let stream = TcpStream::connect(address).await.expect("connect");
    (server, stream)
}

async fn response(reader: &mut BufReader<OwnedReadHalf>) -> u16 {
    let mut line = String::new();
    assert_ne!(reader.read_line(&mut line).await.expect("status"), 0);
    let status = line.split_whitespace().nth(1).expect("status code");
    let status = status.parse().expect("numeric status");
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.expect("header"), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().expect("length"));
        }
    }
    let mut body = vec![0; length.expect("content-length")];
    reader.read_exact(&mut body).await.expect("response body");
    status
}

async fn reusable(config: HttpConfig, expected: u16) {
    let h = Harness::with_config(resolved(SourceClass::TrustedServer), config);
    let (_server, stream) = connect(h.router).await;
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let length = 500 * 1024;
    writer
        .write_all(
            format!(
                "POST /v1/events HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAuthorization: Bearer invalid\r\nContent-Length: {length}\r\n\r\nx"
            )
            .as_bytes(),
        )
        .await
        .expect("request headers");
    if expected == 503 {
        assert_eq!(response(&mut reader).await, expected);
    }
    writer
        .write_all(&vec![b'x'; length - 1])
        .await
        .expect("remaining request body");
    if expected == 401 {
        assert_eq!(response(&mut reader).await, expected);
    }
    writer
        .write_all(b"GET /next HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .expect("second request");
    assert_eq!(
        response(&mut reader).await,
        if expected == 503 { 503 } else { 404 }
    );
    assert_eq!(h.control.lookups(), 0);
    assert_eq!(h.writer.calls(), 0);
}

/// Only catches a hung test. A 5 s guard flaked under load average 75 while the
/// harness itself was still starting, so timing claims live in the assertions.
const HANG_GUARD: Duration = Duration::from_secs(30);

#[tokio::test]
async fn unauthorized_body_finishes_before_next_request_on_same_connection() {
    timeout(HANG_GUARD, reusable(HttpConfig::default(), 401))
        .await
        .expect("keepalive deadline");
}

#[tokio::test]
async fn load_shed_body_finishes_before_next_request_on_same_connection() {
    let config = HttpConfig {
        max_in_flight: 0,
        ..HttpConfig::default()
    };
    timeout(HANG_GUARD, reusable(config, 503))
        .await
        .expect("keepalive deadline");
}

#[tokio::test]
async fn stalled_rejected_body_closes_connection_after_drain_deadline() {
    timeout(HANG_GUARD, async {
        let h = Harness::new(SourceClass::TrustedServer);
        let (_server, stream) = connect(h.router).await;
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let started = Instant::now();
        writer
            .write_all(b"POST /v1/events HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAuthorization: Bearer invalid\r\nContent-Length: 512000\r\n\r\nx")
            .await
            .expect("request");
        assert_eq!(response(&mut reader).await, 401);
        let mut byte = [0];
        assert_eq!(reader.read(&mut byte).await.expect("connection closes"), 0);
        let closed_after = started.elapsed();
        // The drain deadline closed it: not before that deadline, and well before
        // the 8 s body read could have been the one to give up instead.
        assert!(closed_after >= drain::DRAIN_TIMEOUT - Duration::from_millis(200));
        assert!(closed_after < body::BODY_TIMEOUT - Duration::from_secs(2));
    })
    .await
    .expect("stalled connection deadline");
}
