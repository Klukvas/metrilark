//! age encryption of export files (ADR-0007 п. 9, 4-06 D-10).
//!
//! One `age::pq` identity (hybrid ML-KEM-768 + X25519) per export; the payload is age STREAM: 64 KiB chunks,
//! each authenticated on its own. A range needs the header and only the chunks
//! holding its bytes. They are fetched into a sparse view of the object and
//! age decrypts from that view; reading anything else from it fails, so a range
//! can never pull in more of the object than [`Layout::ciphertext_span`] says.
use super::ExportStoreError;
use age::secrecy::ExposeSecret;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::str::FromStr;
use zeroize::Zeroizing;

/// Plaintext bytes per STREAM chunk (fixed by the age format).
pub const CHUNK_SIZE: u64 = 64 * 1024;
const TAG_SIZE: u64 = 16;
/// A stored chunk: the plaintext and its Poly1305 tag.
pub const ENCRYPTED_CHUNK_SIZE: u64 = CHUNK_SIZE + TAG_SIZE;
/// The header plus the payload nonce must fit in this many leading bytes. One
/// `mlkem768x25519` stanza (a 1120-byte encapsulated key, about 1.5 KB in
/// base64), age's grease stanza (≤ 100 bytes of body) and the MAC take under
/// 1.8 KB; a longer header is refused as damaged.
pub const HEADER_PROBE: u64 = 4096;

/// The secret of one export. It leaves the process only as [`Self::to_stored`]
/// bytes for `export.enc_identity`. No `Debug`, `Display`, `Clone` or serde,
/// so it cannot reach a log line or a response by accident; the decapsulation
/// key inside is zeroized on drop (x-wing `ZeroizeOnDrop`).
#[allow(
    missing_debug_implementations,
    reason = "a key must not be formattable (4-06: the key never reaches logs)"
)]
pub struct ExportKey(age::pq::Identity);

impl ExportKey {
    pub fn generate() -> Self {
        Self(age::pq::Identity::generate())
    }

    /// The age secret-key encoding (`AGE-SECRET-KEY-PQ-1…`), zeroized on drop.
    pub fn to_stored(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(self.0.to_string().expose_secret().as_bytes().to_vec())
    }

    /// Only a post-quantum identity: an X25519 or any other age key is
    /// refused, so no export can be written or read with the older key.
    pub fn from_stored(bytes: &[u8]) -> Result<Self, ExportStoreError> {
        let text = std::str::from_utf8(bytes).map_err(|_| ExportStoreError::Key)?;
        age::pq::Identity::from_str(text)
            .map(Self)
            .map_err(|_| ExportStoreError::Key)
    }

    /// Writes the age header into `output` and returns the writer that
    /// encrypts what follows. [`ExportWriter::finish`] must be called, or the
    /// file ends without its last chunk and never decrypts.
    pub fn encrypt_into<W: Write>(&self, output: W) -> Result<ExportWriter<W>, ExportStoreError> {
        let recipient = self.0.to_public();
        let encryptor =
            age::Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
                .map_err(|_| ExportStoreError::Local)?;
        encryptor
            .wrap_output(output)
            .map(ExportWriter)
            .map_err(|_| ExportStoreError::Local)
    }

    fn identity(&self) -> &dyn age::Identity {
        &self.0
    }
}

/// Encrypts everything written to it into the wrapped writer.
pub struct ExportWriter<W: Write>(age::stream::StreamWriter<W>);

impl<W: Write> ExportWriter<W> {
    /// Writes the last chunk and returns the wrapped writer.
    pub fn finish(self) -> io::Result<W> {
        self.0.finish()
    }
}

impl<W: Write> Write for ExportWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<W: Write> std::fmt::Debug for ExportWriter<W> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExportWriter(..)")
    }
}

/// Where the parts of an encrypted object sit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Layout {
    header_len: u64,
    object_size: u64,
}

impl Layout {
    /// Parses the header (no key needed) from the leading bytes of the object.
    pub(super) fn read(probe: &[u8], object_size: u64) -> Result<Self, ExportStoreError> {
        let mut cursor = io::Cursor::new(probe);
        // `Decryptor::new` reads exactly the header and the payload nonce.
        let parsed = age::Decryptor::new(&mut cursor).is_ok();
        let header_len = cursor.position();
        if parsed && header_len < object_size {
            Ok(Self {
                header_len,
                object_size,
            })
        } else {
            Err(ExportStoreError::Tampered)
        }
    }

    fn chunk_count(&self) -> u64 {
        (self.object_size - self.header_len).div_ceil(ENCRYPTED_CHUNK_SIZE)
    }

    /// Every chunk carries a tag. Only an empty file has an empty last chunk:
    /// age never writes one after whole chunks, so a lone tag there is junk
    /// that happens to be tag-sized.
    pub(super) fn plaintext_len(&self) -> Result<u64, ExportStoreError> {
        let chunks = self.chunk_count();
        let last = (self.object_size - self.header_len) - (chunks - 1) * ENCRYPTED_CHUNK_SIZE;
        if last < TAG_SIZE || (last == TAG_SIZE && chunks > 1) {
            return Err(ExportStoreError::Tampered);
        }
        Ok(self.object_size - self.header_len - chunks * TAG_SIZE)
    }

    /// The whole chunks that hold plaintext `range` (non-empty, inside the file).
    pub(super) fn ciphertext_span(&self, range: &Range<u64>) -> Range<u64> {
        let first = range.start / CHUNK_SIZE;
        let last = (range.end - 1) / CHUNK_SIZE;
        let start = self.header_len + first * ENCRYPTED_CHUNK_SIZE;
        let end = self.header_len + (last + 1) * ENCRYPTED_CHUNK_SIZE;
        start..end.min(self.object_size)
    }
}

/// Decrypts plaintext `range` from an object holding only the fetched parts.
/// A range that ends the file also proves the file ends there: a stream cut
/// at a chunk boundary is otherwise made of authentic chunks only.
pub(super) fn decrypt_range(
    key: &ExportKey,
    object: SparseObject,
    range: Range<u64>,
    ends_file: bool,
) -> Result<Vec<u8>, ExportStoreError> {
    let decryptor = age::Decryptor::new(object).map_err(|_| ExportStoreError::Tampered)?;
    // The key comes from the object's own row. age cannot tell a stanza
    // wrapped for another key from a changed one (both are NoMatchingKeys),
    // so a key that parses but does not open the object means the pair is
    // damaged: Tampered, like any other refusal of the header.
    let mut reader = decryptor
        .decrypt(std::iter::once(key.identity()))
        .map_err(|_| ExportStoreError::Tampered)?;
    position(&mut reader, range.start).map_err(|_| ExportStoreError::Tampered)?;
    let length = range.end - range.start;
    if length > super::MAX_RANGE_BYTES {
        return Err(ExportStoreError::Range);
    }
    let length = usize::try_from(length).map_err(|_| ExportStoreError::Range)?;
    let mut plaintext = vec![0; length];
    reader
        .read_exact(&mut plaintext)
        .map_err(|_| ExportStoreError::Tampered)?;
    if ends_file && !matches!(reader.read(&mut [0u8; 1]), Ok(0)) {
        return Err(ExportStoreError::Tampered);
    }
    Ok(plaintext)
}

/// Seeks the age reader to `start` loading only the chunk that holds it.
/// A seek that lands exactly on a chunk boundary makes age measure the whole
/// plaintext, which reads the last chunk; landing one byte in and stepping
/// back loads the same chunk and nothing else.
fn position<R: Read + Seek>(reader: &mut R, start: u64) -> io::Result<()> {
    if start == 0 || !start.is_multiple_of(CHUNK_SIZE) {
        reader.seek(SeekFrom::Start(start))?;
    } else {
        reader.seek(SeekFrom::Start(start + 1))?;
        reader.seek(SeekFrom::Current(-1))?;
    }
    Ok(())
}

/// An object of known size of which only some byte ranges were fetched.
/// Reading outside them is an error, never a silent fetch.
#[derive(Debug)]
pub(super) struct SparseObject {
    size: u64,
    parts: Vec<(u64, Vec<u8>)>,
    position: u64,
}

impl SparseObject {
    pub(super) fn new(size: u64) -> Self {
        Self {
            size,
            parts: Vec::new(),
            position: 0,
        }
    }

    pub(super) fn with_part(mut self, offset: u64, bytes: Vec<u8>) -> Self {
        self.parts.push((offset, bytes));
        self
    }
}

impl Read for SparseObject {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.position >= self.size {
            return Ok(0);
        }
        let position = self.position;
        let available = self
            .parts
            .iter()
            .find_map(|(offset, bytes)| {
                let from = usize::try_from(position.checked_sub(*offset)?).ok()?;
                bytes.get(from..).filter(|rest| !rest.is_empty())
            })
            .ok_or_else(|| io::Error::other("export range outside the fetched chunks"))?;
        let count = available.len().min(buf.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for SparseObject {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.size.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.position = position;
        Ok(position)
    }
}
