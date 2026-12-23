//! Both authorization routes run through an actual local Axum server.
use super::{super::*, support::*};
use crate::SourceClass;
use std::io::{Read, Write};

#[tokio::test]
#[ignore = "requires loopback permission; sandbox bind returned Operation not permitted"]
async fn local_server_accepts_json_header_and_simple_browser_post() {
    let h = Harness::new(SourceClass::PublicBrowser);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("local listener");
    let addr = listener.local_addr().expect("address");
    let server =
        tokio::spawn(async move { axum::serve(listener, h.router).await.expect("server") });
    for (path, content, authorization) in [
        (
            EVENTS_PATH.to_owned(),
            "application/json",
            format!("X-Metrilark-Project: {PUBLIC}\r\n"),
        ),
        (
            format!("{EVENTS_PATH}?pid={PUBLIC}"),
            "text/plain;charset=UTF-8",
            String::new(),
        ),
    ] {
        let body = event().to_string();
        let raw = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{authorization}Content-Type: {content}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let response = tokio::task::spawn_blocking(move || {
            let mut stream = std::net::TcpStream::connect(addr).expect("connect");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .expect("timeout");
            stream.write_all(raw.as_bytes()).expect("write");
            let mut bytes = String::new();
            stream.read_to_string(&mut bytes).expect("read");
            bytes
        })
        .await
        .expect("client");
        assert!(response.starts_with("HTTP/1.1 202"), "{response}");
        assert!(response.contains("\"status\":"));
    }
    server.abort();
}
