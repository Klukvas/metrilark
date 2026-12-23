//! One bounded, canonical JSON message per protocol transition. An
//! explicit null cannot be omitted, and positional records, repeated
//! keys and alternate encodings do not silently become valid inputs.
use super::Closed;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub(crate) const LIMIT: usize = 48 * 1024;

pub(crate) async fn write(
    socket: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
) -> Result<(), Closed> {
    let bytes = serde_json::to_vec(value).map_err(|_| Closed::Envelope)?;
    if bytes.len() > LIMIT {
        return Err(Closed::Cap);
    }
    socket
        .write_u32(bytes.len() as u32)
        .await
        .map_err(|_| Closed::Session)?;
    socket.write_all(&bytes).await.map_err(|_| Closed::Session)
}

pub(crate) async fn read<T: Serialize + for<'de> Deserialize<'de>>(
    socket: &mut (impl AsyncRead + Unpin),
) -> Result<T, Closed> {
    let n = socket.read_u32().await.map_err(|_| Closed::Session)? as usize;
    if !(1..=LIMIT).contains(&n) {
        return Err(Closed::Cap);
    }
    let mut bytes = vec![0; n];
    socket
        .read_exact(&mut bytes)
        .await
        .map_err(|_| Closed::Session)?;
    let value: T = serde_json::from_slice(&bytes).map_err(|_| Closed::Envelope)?;
    if serde_json::to_vec(&value).map_err(|_| Closed::Envelope)? != bytes {
        return Err(Closed::Envelope);
    }
    Ok(value)
}

pub(crate) async fn end(socket: &mut (impl AsyncRead + Unpin)) -> Result<(), Closed> {
    if socket.read(&mut [0]).await.map_err(|_| Closed::Session)? != 0 {
        return Err(Closed::Session);
    }
    Ok(())
}
