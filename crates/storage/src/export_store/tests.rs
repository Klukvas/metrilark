//! Encryption and ranged reads against an in-memory bucket that records every
//! GET; the real client against a local server that answers on purpose.
use super::*;
use metrilark_core::deploy::DeployEnv;
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

const CHUNK: u64 = CHUNK_SIZE;

#[derive(Debug, Default)]
struct MemoryBucket {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    gets: Mutex<Vec<Range<u64>>>,
}

impl MemoryBucket {
    fn with(key: &ExportObjectKey, bytes: Vec<u8>) -> Self {
        let bucket = Self::default();
        bucket
            .objects
            .lock()
            .expect("objects")
            .insert(key.as_str().to_owned(), bytes);
        bucket
    }

    fn take_gets(&self) -> Vec<Range<u64>> {
        std::mem::take(&mut *self.gets.lock().expect("gets"))
    }
}

impl ExportObjects for MemoryBucket {
    fn put<'a>(&'a self, key: &'a ExportObjectKey, body: ExportBody) -> StoreFuture<'a, ()> {
        let ExportBody::Bytes(bytes) = body else {
            return Box::pin(async { Err(ExportStoreError::Local) });
        };
        self.objects
            .lock()
            .expect("objects")
            .insert(key.as_str().to_owned(), bytes);
        Box::pin(async { Ok(()) })
    }

    fn get_range<'a>(
        &'a self,
        key: &'a ExportObjectKey,
        range: Range<u64>,
    ) -> StoreFuture<'a, Vec<u8>> {
        self.gets.lock().expect("gets").push(range.clone());
        let objects = self.objects.lock().expect("objects");
        let result = objects
            .get(key.as_str())
            .ok_or(ExportStoreError::NotFound)
            .map(|bytes| {
                let end = usize::try_from(range.end).expect("end").min(bytes.len());
                let start = usize::try_from(range.start).expect("start").min(end);
                bytes[start..end].to_vec()
            });
        Box::pin(async { result })
    }

    fn list<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, Vec<StoredObject>> {
        let listed = self
            .objects
            .lock()
            .expect("objects")
            .iter()
            .filter(|(key, _)| prefix.contains(key))
            .map(|(key, bytes)| StoredObject {
                key: key.clone(),
                size: bytes.len() as u64,
            })
            .collect();
        Box::pin(async { Ok(listed) })
    }

    fn delete<'a>(&'a self, key: &'a ExportObjectKey) -> StoreFuture<'a, ()> {
        self.objects.lock().expect("objects").remove(key.as_str());
        Box::pin(async { Ok(()) })
    }

    fn delete_prefix<'a>(&'a self, prefix: &'a ExportPrefix) -> StoreFuture<'a, usize> {
        let mut objects = self.objects.lock().expect("objects");
        let before = objects.len();
        objects.retain(|key, _| !prefix.contains(key));
        let removed = before - objects.len();
        Box::pin(async move { Ok(removed) })
    }
}

fn plaintext(length: u64) -> Vec<u8> {
    (0..length)
        .map(|i| u8::try_from((i * 31 + i / 7) % 251).expect("byte"))
        .collect()
}

fn encrypt(key: &ExportKey, plaintext: &[u8]) -> Vec<u8> {
    let mut writer = key.encrypt_into(Vec::new()).expect("writer");
    writer.write_all(plaintext).expect("write");
    writer.finish().expect("finish")
}

fn object_key() -> ExportObjectKey {
    ExportObjectKey::new(Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3))
}

fn slice(bytes: &[u8], range: &Range<u64>) -> Vec<u8> {
    let start = usize::try_from(range.start).expect("start");
    let end = usize::try_from(range.end).expect("end");
    bytes[start..end].to_vec()
}

/// The chunk span a range must fetch, computed here from the format alone.
fn chunk_span(header: u64, size: u64, range: &Range<u64>) -> Range<u64> {
    let first = range.start / CHUNK;
    let last = (range.end - 1) / CHUNK;
    header + first * ENCRYPTED_CHUNK_SIZE..(header + (last + 1) * ENCRYPTED_CHUNK_SIZE).min(size)
}

#[tokio::test]
async fn range_decrypt_reads_only_needed_chunks() {
    let key = ExportKey::generate();
    // A short last chunk, and a file of whole chunks (its last chunk is full).
    for length in [3 * CHUNK + 1234, 2 * CHUNK] {
        let plain = plaintext(length);
        let encrypted = encrypt(&key, &plain);
        let size = encrypted.len() as u64;
        // age writes no empty chunk after whole chunks: one tag per chunk.
        let header = size - length - length.div_ceil(CHUNK) * 16;
        let bucket = MemoryBucket::with(&object_key(), encrypted);
        let ranges = [
            0..10,
            CHUNK - 5..CHUNK + 5,
            CHUNK..CHUNK + 100,
            CHUNK..2 * CHUNK,
            length - 1..length,
            length - 700..length,
            0..length,
        ];
        for range in ranges {
            let read = read_range(&bucket, &object_key(), size, length, &key, range.clone())
                .await
                .expect("range");
            assert_eq!(read, slice(&plain, &range), "{length} {range:?}");
            assert_eq!(
                bucket.take_gets(),
                vec![0..HEADER_PROBE, chunk_span(header, size, &range)],
                "{length} {range:?}"
            );
        }
    }
    // A middle byte of a 40-chunk file costs the header and one chunk.
    let plain = plaintext(40 * CHUNK);
    let encrypted = encrypt(&key, &plain);
    let size = encrypted.len() as u64;
    let bucket = MemoryBucket::with(&object_key(), encrypted);
    let middle = 17 * CHUNK + 9;
    let read = read_range(
        &bucket,
        &object_key(),
        size,
        40 * CHUNK,
        &key,
        middle..middle + 1,
    )
    .await
    .expect("middle");
    assert_eq!(read, slice(&plain, &(middle..middle + 1)));
    let fetched: u64 = bucket.take_gets().iter().map(|r| r.end - r.start).sum();
    assert!(fetched <= HEADER_PROBE + ENCRYPTED_CHUNK_SIZE, "{fetched}");
}

#[tokio::test]
async fn tampered_chunk_fails() {
    let key = ExportKey::generate();
    let plain = plaintext(3 * CHUNK + 100);
    let encrypted = encrypt(&key, &plain);
    let size = encrypted.len() as u64;
    let length = plain.len() as u64;
    let header = usize::try_from(size - (3 * ENCRYPTED_CHUNK_SIZE + 100 + 16)).expect("header");
    let chunk = usize::try_from(ENCRYPTED_CHUNK_SIZE).expect("chunk");

    // One flipped bit in chunk 2: its bytes never come back, chunk 0 still does.
    let mut tampered = encrypted.clone();
    tampered[header + 2 * chunk + 77] ^= 0x01;
    let bucket = MemoryBucket::with(&object_key(), tampered);
    let inside = 2 * CHUNK + 5..2 * CHUNK + 50;
    assert_eq!(
        read_range(&bucket, &object_key(), size, length, &key, inside).await,
        Err(ExportStoreError::Tampered)
    );
    let clean = 10..20;
    assert_eq!(
        read_range(&bucket, &object_key(), size, length, &key, clean.clone()).await,
        Ok(slice(&plain, &clean))
    );

    // A changed header MAC, a dropped last chunk, a foreign key, a bad range.
    let mut header_changed = encrypted.clone();
    header_changed[header - 20] ^= 0x01;
    let bucket = MemoryBucket::with(&object_key(), header_changed);
    assert_eq!(
        read_range(&bucket, &object_key(), size, length, &key, 0..10).await,
        Err(ExportStoreError::Tampered)
    );
    // Dropping the last chunk leaves whole, authentic chunks: the cut object
    // is refused at any offset whether the caller believes the cut size or the
    // real one, since neither agrees with the row's plaintext size.
    let truncated = encrypted[..header + 3 * chunk].to_vec();
    let short_size = truncated.len() as u64;
    let bucket = MemoryBucket::with(&object_key(), truncated);
    for (believed, range) in [
        (short_size, 3 * CHUNK - 10..3 * CHUNK),
        (short_size, 0..10),
        (size, length - 10..length),
    ] {
        assert_eq!(
            read_range(
                &bucket,
                &object_key(),
                believed,
                length,
                &key,
                range.clone()
            )
            .await,
            Err(ExportStoreError::Tampered),
            "{believed} {range:?}"
        );
    }
    // age cannot tell a stanza for another key from a changed one: either
    // way the object does not open with the key its own row holds.
    let bucket = MemoryBucket::with(&object_key(), encrypted.clone());
    assert_eq!(
        read_range(
            &bucket,
            &object_key(),
            size,
            length,
            &ExportKey::generate(),
            0..10
        )
        .await,
        Err(ExportStoreError::Tampered)
    );
    let bucket = MemoryBucket::with(&object_key(), changed_stanza(&encrypted));
    assert_eq!(
        read_range(&bucket, &object_key(), size, length, &key, 0..10).await,
        Err(ExportStoreError::Tampered),
        "a changed mlkem768x25519 stanza"
    );
    assert_eq!(
        ExportKey::from_stored(b"AGE-SECRET-KEY-PQ-1QQQ").err(),
        Some(ExportStoreError::Key),
        "an unreadable stored key"
    );
    let bucket = MemoryBucket::with(&object_key(), encrypted);
    for range in [length..length + 1, 5..5, 0..length + 1] {
        assert_eq!(
            read_range(&bucket, &object_key(), size, length, &key, range).await,
            Err(ExportStoreError::Range)
        );
    }
    assert_eq!(
        read_range(
            &bucket,
            &object_key(),
            size + 1,
            length,
            &key,
            length - 9..length + 1
        )
        .await,
        Err(ExportStoreError::Tampered),
        "an object shorter than its row"
    );
}

/// The `-> mlkem768x25519 ` stanza line of an object's header.
const PQ_STANZA: &[u8] = b"-> mlkem768x25519 ";

/// The object with one base64 character of its mlkem768x25519 stanza body
/// changed: still a well-formed header, but the file key no longer unwraps.
fn changed_stanza(encrypted: &[u8]) -> Vec<u8> {
    let text = &encrypted[..usize::try_from(HEADER_PROBE)
        .expect("probe")
        .min(encrypted.len())];
    let stanza = text
        .windows(PQ_STANZA.len())
        .position(|w| w == PQ_STANZA)
        .expect("stanza");
    let body = stanza
        + text[stanza..]
            .iter()
            .position(|&b| b == b'\n')
            .expect("stanza line")
        + 1;
    let mut changed = encrypted.to_vec();
    changed[body + 5] = if changed[body + 5] == b'A' {
        b'B'
    } else {
        b'A'
    };
    changed
}

/// `Probe::<T>::FORMATTABLE` is the inherent constant when `T: Debug` and
/// falls back to the blanket trait otherwise (the `impls` crate's trick).
struct DebugProbe<T>(std::marker::PhantomData<T>);
trait NotDebug {
    const FORMATTABLE: bool = false;
}
impl<T> NotDebug for DebugProbe<T> {}
impl<T: std::fmt::Debug> DebugProbe<T> {
    const FORMATTABLE: bool = true;
}
struct DisplayProbe<T>(std::marker::PhantomData<T>);
trait NotDisplay {
    const FORMATTABLE: bool = false;
}
impl<T> NotDisplay for DisplayProbe<T> {}
impl<T: std::fmt::Display> DisplayProbe<T> {
    const FORMATTABLE: bool = true;
}

struct CloneProbe<T>(std::marker::PhantomData<T>);
trait NotClone {
    const CLONABLE: bool = false;
}
impl<T> NotClone for CloneProbe<T> {}
impl<T: Clone> CloneProbe<T> {
    const CLONABLE: bool = true;
}

/// What the types can prove: the key has no `Debug`, `Display` or `Clone`, so
/// it is neither formatted nor copied, and its stored form is `Zeroizing`.
/// The decapsulation key inside is zeroized on drop by x-wing
/// (`ZeroizeOnDrop`); seeing that would take `unsafe` reads of freed memory. Errors
/// carry codes only, so formatting one cannot show the key.
#[tokio::test]
async fn export_key_is_never_formatted_or_cloned() {
    // Checked at compile time: giving the key Debug, Display or Clone breaks the build.
    const { assert!(!DebugProbe::<ExportKey>::FORMATTABLE) };
    const { assert!(!DisplayProbe::<ExportKey>::FORMATTABLE) };
    const { assert!(!CloneProbe::<ExportKey>::CLONABLE) };
    const { assert!(DebugProbe::<String>::FORMATTABLE && DisplayProbe::<String>::FORMATTABLE) };
    const { assert!(CloneProbe::<String>::CLONABLE) };

    let key = ExportKey::generate();
    let stored: zeroize::Zeroizing<Vec<u8>> = key.to_stored();
    let secret = String::from_utf8(stored.to_vec()).expect("ascii");
    assert!(
        secret.starts_with("AGE-SECRET-KEY-PQ-1"),
        "age::pq encoding"
    );
    let reopened = ExportKey::from_stored(&stored).expect("round trip");
    let plain = plaintext(CHUNK + 10);
    let encrypted = encrypt(&reopened, &plain);
    let size = encrypted.len() as u64;
    let bucket = MemoryBucket::with(&object_key(), encrypted);
    let read = read_range(&bucket, &object_key(), size, CHUNK + 10, &key, 5..CHUNK + 5).await;
    assert_eq!(read, Ok(slice(&plain, &(5..CHUNK + 5))));
    let failures = [
        read_range(
            &bucket,
            &object_key(),
            size,
            CHUNK + 10,
            &ExportKey::generate(),
            0..1,
        )
        .await,
        read_range(&bucket, &object_key(), size, CHUNK + 10, &key, 0..size).await,
        ExportKey::from_stored(b"AGE-SECRET-KEY-PQ-1QQQ").map(|_| Vec::new()),
    ];
    let lowered = secret.to_ascii_lowercase();
    for failure in failures {
        let error = failure.expect_err("fails");
        let text = format!("{error} {error:?} {}", error.code());
        assert!(
            !text.contains(&secret) && !text.contains(&lowered),
            "{text}"
        );
        assert!(!text.contains("AGE-SECRET-KEY"), "{text}");
    }
}

#[tokio::test]
async fn an_empty_export_has_no_readable_range() {
    let key = ExportKey::generate();
    let encrypted = encrypt(&key, &[]);
    let size = encrypted.len() as u64;
    let bucket = MemoryBucket::with(&object_key(), encrypted);
    for range in [0..1, 0..0, 3..9] {
        assert_eq!(
            read_range(&bucket, &object_key(), size, 0, &key, range.clone()).await,
            Err(ExportStoreError::Range),
            "{range:?}"
        );
    }
}

/// The object with a 4.6 KB grease stanza after the version line: a
/// well-formed age header that no longer fits in [`HEADER_PROBE`].
fn long_header(encrypted: &[u8]) -> Vec<u8> {
    let version = encrypted
        .iter()
        .position(|&b| b == b'\n')
        .expect("version line")
        + 1;
    let mut stanza = b"-> grease-long\n".to_vec();
    for _ in 0..72 {
        stanza.extend_from_slice(&[b'A'; 64]);
        stanza.push(b'\n');
    }
    stanza.push(b'\n');
    [&encrypted[..version], &stanza, &encrypted[version..]].concat()
}

#[tokio::test]
async fn damaged_headers_are_refused_after_one_probe() {
    let key = ExportKey::generate();
    let encrypted = encrypt(&key, &plaintext(CHUNK + 5));
    let mut other_version = encrypted.clone();
    let digit = other_version
        .windows(3)
        .position(|w| w == b"/v1")
        .expect("version")
        + 2;
    other_version[digit] = b'2';
    let mut no_mac = encrypted.clone();
    let mac = no_mac
        .windows(4)
        .position(|w| w == b"--- ")
        .expect("mac line");
    no_mac[mac] = b'+';
    let cases = [
        ("longer than the probe", long_header(&encrypted)),
        ("another version", other_version),
        ("no MAC line", no_mac),
        ("not an age file", plaintext(HEADER_PROBE + 1000)),
    ];
    for (name, object) in cases {
        let size = object.len() as u64;
        let bucket = MemoryBucket::with(&object_key(), object);
        assert_eq!(
            read_range(&bucket, &object_key(), size, 5, &key, 0..5).await,
            Err(ExportStoreError::Tampered),
            "{name}"
        );
        assert_eq!(bucket.take_gets(), vec![0..HEADER_PROBE], "{name}");
    }
}

/// Bytes after the last chunk, counted in by the row's size: the size the row's
/// `size_bytes` implies no longer matches its `plaintext_size`, so no range of
/// the object decrypts, not only one that ends the file (age would otherwise
/// open the last full chunk as the final one and read ranges before the junk).
#[tokio::test]
async fn garbage_after_the_last_chunk_is_refused() {
    let key = ExportKey::generate();
    for length in [3 * CHUNK + 100, 2 * CHUNK] {
        let plain = plaintext(length);
        let encrypted = encrypt(&key, &plain);
        for extra in [5usize, 16, 100] {
            let object = [encrypted.as_slice(), &vec![0x5a; extra]].concat();
            let size = object.len() as u64;
            let bucket = MemoryBucket::with(&object_key(), object);
            let case = format!("{length} + {extra}");
            // The plaintext length the row's size implies, from the format alone.
            let header = encrypted.len() as u64 - length - length.div_ceil(CHUNK) * 16;
            let payload = size - header;
            let chunks = payload.div_ceil(ENCRYPTED_CHUNK_SIZE);
            let last = payload - (chunks - 1) * ENCRYPTED_CHUNK_SIZE;
            let claimed = payload - chunks * 16;
            let ends = if last < 16 {
                vec![1, length]
            } else {
                vec![claimed]
            };
            for end in ends {
                assert_eq!(
                    read_range(&bucket, &object_key(), size, length, &key, end - 1..end).await,
                    Err(ExportStoreError::Tampered),
                    "{case}: up to {end}"
                );
            }
            // The row's plaintext size disagrees with what the object's
            // size implies, so no offset of the object is readable.
            for range in [0..10, CHUNK..CHUNK + 1, length - 10..length] {
                assert_eq!(
                    read_range(&bucket, &object_key(), size, length, &key, range.clone()).await,
                    Err(ExportStoreError::Tampered),
                    "{case}: {range:?}"
                );
            }
        }
    }
}

#[test]
fn object_keys_follow_d13() {
    let organization = Uuid::from_u128(0xa1);
    let project = Uuid::from_u128(0xb2);
    let export = Uuid::from_u128(0xc3);
    let key = ExportObjectKey::new(organization, project, export);
    assert_eq!(
        key.as_str(),
        format!("exports/{organization}/{project}/{export}.age")
    );
    assert_eq!(ExportObjectKey::from_stored(key.as_str()), Ok(key.clone()));
    assert!(ExportPrefix::project(organization, project).contains(key.as_str()));
    assert!(ExportPrefix::organization(organization).contains(key.as_str()));
    assert!(!ExportPrefix::organization(project).contains(key.as_str()));
    let upper = key
        .as_str()
        .to_ascii_uppercase()
        .replace("EXPORTS/", "exports/");
    let foreign = [
        "",
        "exports/",
        "exports/x/y/z.age",
        &format!("exports/{organization}/{export}.age"),
        &format!("exports/{organization}/{project}/{export}.zip"),
        &format!("exports/{organization}/{project}/{export}/{export}.age"),
        &upper.replace(".AGE", ".age"),
    ];
    for value in foreign {
        assert_eq!(
            ExportObjectKey::from_stored(value),
            Err(ExportStoreError::Rejected),
            "{value}"
        );
    }
}

fn settings(endpoint: String) -> S3ExportSettings {
    S3ExportSettings {
        endpoint,
        bucket: "exports".into(),
        region: "garage".into(),
        path_style: true,
        access_key_id: "GK0123456789abcdef01234567".into(),
        secret_access_key: "fixture-secret-not-real".into(),
        env: Some(DeployEnv::Test),
    }
}

/// The store applies the configuration's own rules (`ExportsSettings::validate`):
/// plain http only for a disposable environment or a staging-local loopback.
#[test]
fn plain_http_is_refused_where_the_config_refuses_it() {
    let build = |endpoint: &str, env: Option<DeployEnv>| {
        S3ExportStore::new(S3ExportSettings {
            env,
            ..settings(endpoint.into())
        })
        .err()
    };
    let refused = Some(ExportStoreError::Rejected);
    assert_eq!(build("http://127.0.0.1:3900", None), refused);
    assert_eq!(
        build("http://127.0.0.1:3900", Some(DeployEnv::Production)),
        refused
    );
    assert_eq!(
        build("http://s3.example.com", Some(DeployEnv::StagingLocal)),
        refused
    );
    assert_eq!(
        build(
            "https://user:pass@s3.example.com",
            Some(DeployEnv::Production)
        ),
        refused
    );
    assert_eq!(
        build("https://s3.example.com", Some(DeployEnv::Production)),
        None
    );
    assert_eq!(
        build("http://127.0.0.1:3900", Some(DeployEnv::StagingLocal)),
        None
    );
    assert_eq!(
        build("http://127.0.0.1:3900", Some(DeployEnv::Development)),
        None
    );
}

#[test]
fn statuses_map_to_stable_kinds_and_settings_stay_redacted() {
    assert_eq!(s3::status(403), ExportStoreError::Auth);
    assert_eq!(s3::status(404), ExportStoreError::NotFound);
    // Ranges are asked only inside `export.size_bytes`: 416 means the object
    // is shorter than its row, not that the caller asked badly.
    assert_eq!(s3::status(416), ExportStoreError::Tampered);
    assert_eq!(s3::status(503), ExportStoreError::Service);
    assert_eq!(s3::status(400), ExportStoreError::Rejected);
    assert_eq!(
        ExportStoreError::BucketVersioned.code(),
        "export_store_bucket_versioned"
    );
    let mut empty = settings("http://127.0.0.1:1".into());
    empty.access_key_id = "".into();
    assert_eq!(
        S3ExportStore::new(empty).err(),
        Some(ExportStoreError::Rejected)
    );
    let settings = settings("http://127.0.0.1:1".into());
    assert_eq!(format!("{settings:?}"), "S3ExportSettings([REDACTED])");
    let store = S3ExportStore::new(settings).expect("store");
    assert_eq!(format!("{store:?}"), "S3ExportStore([REDACTED])");
}

/// A local S3 stand-in: every request gets `reply(request head)`, and the
/// connection then stays open, so a client that waits for more than the reply
/// announces hangs instead of seeing the end of the stream.
async fn serve(reply: impl Fn(&str) -> String + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let reply = Arc::new(reply);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let reply = Arc::clone(&reply);
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buffer = [0u8; 4096];
                while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => seen.extend_from_slice(&buffer[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&seen).into_owned();
                if stream.write_all(reply(&head).as_bytes()).await.is_ok() {
                    tokio::time::sleep(std::time::Duration::from_secs(120)).await;
                }
            });
        }
    });
    port
}

/// Answers every request with 200 and `body`.
async fn answering(body: &'static str) -> u16 {
    serve(move |_| {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    })
    .await
}

#[tokio::test]
async fn versioned_bucket_is_refused_at_start() {
    let cases = [
        (
            "<VersioningConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"/>",
            Ok(()),
        ),
        (
            "<VersioningConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Status>Enabled</Status></VersioningConfiguration>",
            Err(ExportStoreError::BucketVersioned),
        ),
        (
            "<VersioningConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Status>Suspended</Status></VersioningConfiguration>",
            Err(ExportStoreError::BucketVersioned),
        ),
    ];
    for (body, expected) in cases {
        let port = answering(body).await;
        let store =
            S3ExportStore::new(settings(format!("http://127.0.0.1:{port}"))).expect("store");
        assert_eq!(store.check_bucket().await, expected, "{body}");
    }
}

#[tokio::test]
async fn ranges_past_the_cap_are_refused_before_any_get() {
    let key = ExportKey::generate();
    let length = MAX_RANGE_BYTES + 2 * CHUNK;
    let plain = plaintext(length);
    let encrypted = encrypt(&key, &plain);
    let size = encrypted.len() as u64;
    let bucket = MemoryBucket::with(&object_key(), encrypted);
    for range in [0..MAX_RANGE_BYTES + 1, 7..MAX_RANGE_BYTES + 8, 0..length] {
        assert_eq!(
            read_range(&bucket, &object_key(), size, length, &key, range.clone()).await,
            Err(ExportStoreError::Range),
            "{range:?}"
        );
        assert_eq!(bucket.take_gets(), Vec::<Range<u64>>::new(), "{range:?}");
    }
    let longest = CHUNK + 3..CHUNK + 3 + MAX_RANGE_BYTES;
    assert_eq!(
        read_range(&bucket, &object_key(), size, length, &key, longest.clone()).await,
        Ok(slice(&plain, &longest))
    );
}

/// A body longer than the range asked for is refused as soon as its length
/// shows, not after it has been read into memory.
#[tokio::test]
async fn an_oversized_range_body_is_refused_before_it_is_read() {
    let announced = |_: &str| {
        "HTTP/1.1 206 Partial Content\r\nContent-Length: 1073741824\r\nContent-Range: bytes 0-1073741823/1073741824\r\n\r\n".to_owned()
    };
    let unannounced = |_: &str| {
        format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n64\r\n{}\r\n",
            "x".repeat(100)
        )
    };
    for port in [serve(announced).await, serve(unannounced).await] {
        let store =
            S3ExportStore::new(settings(format!("http://127.0.0.1:{port}"))).expect("store");
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            store.get_range(&object_key(), 0..10),
        )
        .await
        .expect("refused without waiting for the body");
        assert_eq!(answer, Err(ExportStoreError::Rejected), "{port}");
    }
}

/// The versioning check of start-up is repeated before a purge: versioning
/// turned on while the process runs would keep every "deleted" export.
#[tokio::test]
async fn purge_refuses_a_bucket_versioned_since_start() {
    let prefix = ExportPrefix::organization(Uuid::from_u128(1));
    for (status, expected, deletes) in [
        (
            "<Status>Enabled</Status>",
            Err(ExportStoreError::BucketVersioned),
            0,
        ),
        ("", Ok(1), 1),
    ] {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let log = Arc::clone(&seen);
        let listed = object_key();
        let port = serve(move |head| {
            let line = head.lines().next().unwrap_or_default().to_owned();
            log.lock().expect("log").push(line.clone());
            let body = if line.contains("versioning") {
                format!("<VersioningConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{status}</VersioningConfiguration>")
            } else if line.starts_with("GET") {
                format!(
                    "<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>exports</Name><IsTruncated>false</IsTruncated><Contents><Key>{}</Key><Size>10</Size></Contents></ListBucketResult>",
                    listed.as_str()
                )
            } else {
                return "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_owned();
            };
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        })
        .await;
        let store =
            S3ExportStore::new(settings(format!("http://127.0.0.1:{port}"))).expect("store");
        assert_eq!(store.delete_prefix(&prefix).await, expected, "{status}");
        let requests = seen.lock().expect("log").clone();
        let deleted = requests
            .iter()
            .filter(|line| line.starts_with("DELETE"))
            .count();
        assert_eq!(deleted, deletes, "{requests:?}");
    }
}

/// The key of every export is `age::pq`: its header carries exactly one
/// `mlkem768x25519` stanza and no X25519 one, the whole header fits the probe,
/// and a stored X25519 identity (an age test vector) is refused.
#[tokio::test]
async fn exports_use_the_post_quantum_key_only() {
    let key = ExportKey::generate();
    let encrypted = encrypt(&key, &plaintext(10));
    let size = encrypted.len() as u64;
    let header_len = size - 10 - 16;
    assert!(header_len <= HEADER_PROBE, "{header_len}");
    let header = &encrypted[..usize::try_from(header_len).expect("header")];
    let count = |tag: &[u8]| header.windows(tag.len()).filter(|w| *w == tag).count();
    assert_eq!(count(PQ_STANZA), 1);
    assert_eq!(count(b"-> X25519 "), 0);
    let bucket = MemoryBucket::with(&object_key(), encrypted);
    assert_eq!(
        read_range(&bucket, &object_key(), size, 10, &key, 0..10).await,
        Ok(plaintext(10))
    );
    let x25519 = b"AGE-SECRET-KEY-1GFPYYSJZGFPYYSJZGFPYYSJZGFPYYSJZGFPYYSJZGFPYYSJZGFPQ4EGAEX";
    assert_eq!(
        ExportKey::from_stored(x25519).err(),
        Some(ExportStoreError::Key),
        "an X25519 identity"
    );
}

#[tokio::test]
async fn verification_needs_a_complete_unversioned_listing() {
    let prefix = ExportPrefix::organization(Uuid::from_u128(1));
    for (status, page, expected) in [
        (
            "<Status>Suspended</Status>",
            "<IsTruncated>false</IsTruncated>",
            Err(ExportStoreError::BucketVersioned),
        ),
        ("", "", Err(ExportStoreError::Rejected)),
        (
            "",
            "<IsTruncated>true</IsTruncated>",
            Err(ExportStoreError::Rejected),
        ),
        (
            "",
            "<IsTruncated>true</IsTruncated><NextContinuationToken>same</NextContinuationToken>",
            Err(ExportStoreError::Rejected),
        ),
        (
            "",
            "<IsTruncated>false</IsTruncated><NextContinuationToken>extra</NextContinuationToken>",
            Err(ExportStoreError::Rejected),
        ),
        ("", "<IsTruncated>false</IsTruncated>", Ok(vec![])),
    ] {
        let port = serve(move |head| {
            let body = if head.lines().next().unwrap_or_default().contains("versioning") {
                format!("<VersioningConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{status}</VersioningConfiguration>")
            } else {
                format!("<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>exports</Name>{page}</ListBucketResult>")
            };
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())
        }).await;
        let store = S3ExportStore::new(settings(format!("http://127.0.0.1:{port}"))).unwrap();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(8), store.list(&prefix))
            .await
            .expect("listing timeout");
        assert_eq!(reply, expected, "page={page}");
    }
}
