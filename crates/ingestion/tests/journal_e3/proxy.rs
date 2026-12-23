//! TCP proxy between the engine pool and the primary. It counts new TCP
//! connections and every CancelRequest packet (a new connection whose first
//! message carries code 80877102), and can cut all live connections (EOF).
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub const CANCEL_REQUEST_CODE: u32 = 80_877_102;

#[derive(Debug)]
pub struct Proxy {
    pub port: u16,
    cancels: Arc<AtomicU64>,
    connections: Arc<AtomicU64>,
    sever: watch::Sender<u64>,
}

impl Proxy {
    pub async fn start(upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("proxy bind");
        let port = listener.local_addr().expect("proxy address").port();
        let cancels = Arc::new(AtomicU64::new(0));
        let connections = Arc::new(AtomicU64::new(0));
        let (sever, _) = watch::channel(0_u64);
        let (task_cancels, task_connections, task_sever) = (
            Arc::clone(&cancels),
            Arc::clone(&connections),
            sever.clone(),
        );
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                task_connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(relay(
                    client,
                    upstream,
                    Arc::clone(&task_cancels),
                    task_sever.subscribe(),
                ));
            }
        });
        Self {
            port,
            cancels,
            connections,
            sever,
        }
    }

    pub fn cancels(&self) -> u64 {
        self.cancels.load(Ordering::SeqCst)
    }

    pub fn connections(&self) -> u64 {
        self.connections.load(Ordering::SeqCst)
    }

    /// EOF injection: closes both directions of every live connection.
    pub fn sever_all(&self) {
        self.sever.send_modify(|generation| *generation += 1);
    }
}

async fn relay(
    mut client: TcpStream,
    upstream: SocketAddr,
    cancels: Arc<AtomicU64>,
    mut sever: watch::Receiver<u64>,
) {
    sever.borrow_and_update();
    let mut head = [0_u8; 8];
    if client.read_exact(&mut head).await.is_err() {
        return;
    }
    if u32::from_be_bytes([head[4], head[5], head[6], head[7]]) == CANCEL_REQUEST_CODE {
        cancels.fetch_add(1, Ordering::SeqCst);
    }
    let Ok(mut server) = TcpStream::connect(upstream).await else {
        return;
    };
    if server.write_all(&head).await.is_err() {
        return;
    }
    tokio::select! {
        _ = copy_bidirectional(&mut client, &mut server) => {}
        _ = sever.changed() => {}
    }
}

/// A well-formed CancelRequest (positive control of the detector).
pub async fn send_cancel_request(port: u16, pid: i32, secret: i32) {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("cancel connect");
    let mut packet = Vec::with_capacity(16);
    packet.extend_from_slice(&16_u32.to_be_bytes());
    packet.extend_from_slice(&CANCEL_REQUEST_CODE.to_be_bytes());
    packet.extend_from_slice(&pid.to_be_bytes());
    packet.extend_from_slice(&secret.to_be_bytes());
    stream.write_all(&packet).await.expect("cancel write");
    let mut rest = Vec::new();
    // The server closes a cancel connection without a reply.
    let _ = stream.read_to_end(&mut rest).await;
}
