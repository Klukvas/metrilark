//! Append-only JSON Lines fixture for the local stand. Each complete line is
//! {"address":"member@example.test","reason":"complaint"} or "hard_bounce".
//! The opaque position is the offset of the next unread byte.
use super::{FeedError, PageEnd, Provider, Reason, Sink};
use secrecy::{ExposeSecret, SecretString};
use std::io::SeekFrom;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, BufReader};
use zeroize::Zeroizing;

#[derive(Debug)]
pub struct Fake {
    fixture: PathBuf,
}
impl Fake {
    pub fn new(fixture: PathBuf) -> Self {
        Self { fixture }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    address: SecretString,
    reason: Reason,
}

impl Provider for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }

    async fn page(
        &self,
        _read_key: &SecretString,
        cursor: &SecretString,
        sink: &mut Sink<'_>,
    ) -> Result<PageEnd, FeedError> {
        let file = tokio::fs::File::open(&self.fixture)
            .await
            .map_err(|_| FeedError::Unavailable)?;
        if !file
            .metadata()
            .await
            .map_err(|_| FeedError::Unavailable)?
            .is_file()
        {
            return Err(FeedError::Unavailable);
        }
        decode(file, cursor, sink).await
    }
}

pub(super) async fn decode(
    mut file: impl AsyncRead + AsyncSeek + Unpin,
    cursor: &SecretString,
    sink: &mut Sink<'_>,
) -> Result<PageEnd, FeedError> {
    let mut offset: u64 = match cursor.expose_secret() {
        "" => 0,
        raw => raw.parse().map_err(|_| FeedError::InvalidPage)?,
    };
    if offset > 0 {
        file.seek(SeekFrom::Start(offset - 1))
            .await
            .map_err(|_| FeedError::Unavailable)?;
        if file.read_u8().await.map_err(|_| FeedError::InvalidPage)? != b'\n' {
            return Err(FeedError::InvalidPage);
        }
    }
    let mut reader = BufReader::new(file);
    while sink.remaining() > 0 {
        let mut line = Zeroizing::new(Vec::new());
        let n = (&mut reader)
            .take(2048)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| FeedError::Unavailable)?;
        if n == 0 {
            break;
        }
        if line.last() != Some(&b'\n') {
            return Err(FeedError::InvalidPage);
        }
        let event: Event = serde_json::from_slice(&line).map_err(|_| FeedError::InvalidPage)?;
        sink.push(event.address.expose_secret(), event.reason)?;
        offset = offset.checked_add(n as u64).ok_or(FeedError::InvalidPage)?;
    }
    let more = !reader
        .fill_buf()
        .await
        .map_err(|_| FeedError::Unavailable)?
        .is_empty();
    Ok(PageEnd {
        next: offset.to_string().into(),
        more,
    })
}
