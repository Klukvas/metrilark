#![allow(clippy::unwrap_used)]
use super::*;

#[tokio::test]
async fn control_requires_the_direct_privileged_parent() {
    let (own, _) = UnixStream::pair().unwrap();
    assert_eq!(parent(&own), Err(CLOSED));
}

#[tokio::test]
async fn only_the_registered_writer_and_exact_start_can_be_challenged() {
    let pid = std::process::id() + 1;
    let bytes = [VERSION.as_slice(), &pid.to_be_bytes(), &[9; 32]].concat();
    let read = async |input: &[u8]| {
        let (mut out, mut input_socket) = UnixStream::pair().unwrap();
        out.write_all(input).await.unwrap();
        out.shutdown().await.unwrap();
        ticket(&mut input_socket, [9; 32]).await
    };
    let peer = read(&bytes).await.unwrap();
    assert_eq!((peer.pid, peer.uid), (pid, WORKER_UID));
    for size in [0, 4, 7, 8, 39] {
        assert!(read(&bytes[..size]).await.is_err());
    }
    for bad in [0, std::process::id()] {
        let mut changed = bytes.clone();
        changed[4..8].copy_from_slice(&bad.to_be_bytes());
        assert!(read(&changed).await.is_err());
    }
    for index in [0, 3, 8, 39] {
        let mut changed = bytes.clone();
        changed[index] ^= 1;
        assert!(read(&changed).await.is_err());
    }
}

#[tokio::test]
async fn confirmation_needs_one_nonempty_tag_and_eof() {
    let tag = [7; 16];
    for data in [vec![], vec![0; 16], vec![7; 15], vec![7; 17], vec![7; 32]] {
        let (mut a, mut b) = UnixStream::pair().unwrap();
        a.write_all(&data).await.unwrap();
        a.shutdown().await.unwrap();
        assert_eq!(last(&mut b).await, Err(CLOSED));
    }
    let (mut a, mut b) = UnixStream::pair().unwrap();
    finish(&mut a, tag).await.unwrap();
    assert_eq!(last(&mut b).await.unwrap(), tag);
    assert_eq!(last(&mut b).await, Err(CLOSED));
    finish(&mut b, tag).await.unwrap();
    assert_eq!(last(&mut a).await.unwrap(), tag);
}

#[tokio::test]
async fn a_full_tag_without_eof_does_not_authorize_publication() {
    let (mut a, mut b) = UnixStream::pair().unwrap();
    a.write_all(&[1; 16]).await.unwrap();
    assert!(
        timeout(Duration::from_millis(25), last(&mut b))
            .await
            .is_err()
    );
}
