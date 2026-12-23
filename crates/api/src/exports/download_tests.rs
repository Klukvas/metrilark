//! `downloadExport` over HTTP (4-06 S12) against the dedicated task
//! PostgreSQL of auth_ci.py, under real `cp_api` grants and the real
//! `export_open`. The bucket is the in-memory fake of the job tests; the
//! files are encrypted here with the key the row stores, as the job does.
use super::job_tests::{Bucket, Captured, World, world};
use crate::tenancy::usage_fixture::{Member, app, get, member, organization, psql, uuid};
use crate::{dto, http};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use metrilark_core::telemetry::{self, LogFormat};
use metrilark_storage::export_store::{
    ExportBody, ExportKey, ExportObjectKey, ExportObjects, MAX_RANGE_BYTES,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::sync::Arc;
use tower::ServiceExt;
use tracing::instrument::WithSubscriber;
use uuid::Uuid;

/// Over two parts of [`MAX_RANGE_BYTES`] and not a whole number of them.
const LARGE: usize = (2 * MAX_RANGE_BYTES as usize) + 4_321;

fn overview() -> Value {
    json!({"environment":"production","from":"2026-11-01","to":"2026-11-30",
           "timezone":"Europe/Kyiv","datasets":["overview"]})
}

/// Bytes no compressor shortens and no two offsets repeat.
fn content(len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len + 32);
    let mut counter = 0u64;
    while bytes.len() < len {
        bytes.extend_from_slice(&Sha256::digest(counter.to_be_bytes()));
        counter += 1;
    }
    bytes.truncate(len);
    bytes
}

fn encrypt(key: &ExportKey, plaintext: &[u8]) -> Vec<u8> {
    let mut writer = key.encrypt_into(Vec::new()).expect("writer");
    writer.write_all(plaintext).expect("encrypt");
    writer.finish().expect("finish")
}

/// A ready export of `requester` as the job leaves it: the object under its
/// D-13 key, the row with both sizes, a week to live and the stored key.
/// `stored` is what lands in the bucket (the right file unless a test breaks it).
async fn ready(
    world: &World,
    bucket: &Bucket,
    request: &Value,
    plaintext: &[u8],
    stored: impl FnOnce(&[u8], Vec<u8>) -> Vec<u8>,
) -> Uuid {
    let id = Uuid::new_v4();
    let key = ExportKey::generate();
    let object = ExportObjectKey::new(world.org, world.project, id);
    let encrypted = encrypt(&key, plaintext);
    let size = encrypted.len();
    bucket
        .put(&object, ExportBody::Bytes(stored(plaintext, encrypted)))
        .await
        .expect("put");
    let identity = String::from_utf8(key.to_stored().to_vec()).expect("ASCII key");
    let rows = psql(
        "postgres",
        &[
            ("id", id.to_string()),
            ("org", world.org.to_string()),
            ("project", world.project.to_string()),
            ("user", world.viewer.user_id.to_string()),
            ("request", request.to_string()),
            ("object", object.as_str().to_owned()),
            ("identity", identity),
            ("plain", plaintext.len().to_string()),
            ("size", size.to_string()),
        ],
        r#"INSERT INTO public.export (id,organization_id,project_id,generation,requested_by,state,request,object_key,enc_identity,plaintext_size,size_bytes,created_at,finished_at,expires_at)
SELECT :'id',:'org',:'project',generation,:'user','ready',:'request'::jsonb,:'object',convert_to(:'identity','UTF8'),:'plain',:'size',now()-interval '1 hour',now()-interval '1 minute',now()+interval '7 days'
FROM public.project WHERE id=:'project' RETURNING 'export|' || id;"#,
    );
    uuid(&rows, "export")
}

fn the_file(_: &[u8], encrypted: Vec<u8>) -> Vec<u8> {
    encrypted
}

fn file_path(org: Uuid, export: Uuid) -> String {
    format!(
        "/api/v1/orgs/{}/exports/{}/file",
        dto::typeid("org", org),
        dto::typeid("exp", export)
    )
}

fn router(bucket: &Arc<Bucket>) -> Router {
    let app = http::App {
        downloads: super::download::Downloads::new(bucket.clone()),
        ..app()
    };
    http::router(app).0
}

async fn fetch(
    router: &Router,
    caller: &Member,
    path: &str,
    headers: &[(&str, &str)],
) -> Response<Body> {
    let mut request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header("cookie", &caller.cookie);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    router
        .clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response")
}

fn header<'a>(response: &'a Response<Body>, name: &str) -> &'a str {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_else(|| panic!("no {name}"))
}

/// Frames until `limit` bytes arrived or the body ended.
async fn read_up_to(body: &mut Body, limit: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    while bytes.len() < limit {
        let Some(frame) = body.frame().await else {
            break;
        };
        if let Ok(data) = frame.expect("frame").into_data() {
            bytes.extend_from_slice(&data);
        }
    }
    bytes
}

async fn error_code(response: Response<Body>) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, serde_json::from_slice(&bytes).expect("JSON error"))
}

/// Parts of 8 MiB, a cut without `Range` resumed with `If-Range` into the
/// same file (sha256 equal), a foreign `ETag` answered whole, 416 past the
/// end, and a third concurrent stream of one user refused until one closes.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn download_export_range_resume_and_concurrency() {
    let app = app();
    let world = world(&app);
    let bucket = Arc::new(Bucket::default());
    let plaintext = content(LARGE);
    let export = ready(&world, &bucket, &overview(), &plaintext, the_file).await;
    let router = router(&bucket);
    let path = file_path(world.org, export);

    let whole = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(whole.status(), StatusCode::OK);
    assert_eq!(header(&whole, "content-length"), LARGE.to_string());
    assert_eq!(header(&whole, "accept-ranges"), "bytes");
    assert_eq!(header(&whole, "content-type"), "application/zip");
    assert_eq!(header(&whole, "x-content-type-options"), "nosniff");
    assert_eq!(
        header(&whole, "content-disposition"),
        format!(
            "attachment; filename=\"metrilark-export-{}.zip\"",
            dto::typeid("exp", export)
        )
    );
    let etag = header(&whole, "etag").to_owned();
    assert!(
        etag.starts_with('"') && etag.ends_with('"') && etag.len() > 2,
        "{etag}"
    );
    // The connection breaks a little past the first part (Caddy's 55 s).
    let mut cut = whole.into_body();
    let received = read_up_to(&mut cut, MAX_RANGE_BYTES as usize + 1).await;
    drop(cut);
    assert!(received.len() > MAX_RANGE_BYTES as usize && received.len() < LARGE);

    let range = format!("bytes={}-", received.len());
    let resumed = fetch(
        &router,
        &world.viewer,
        &path,
        &[("range", &range), ("if-range", &etag)],
    )
    .await;
    assert_eq!(resumed.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header(&resumed, "content-range"),
        format!("bytes {}-{}/{LARGE}", received.len(), LARGE - 1)
    );
    assert_eq!(
        header(&resumed, "content-length"),
        (LARGE - received.len()).to_string()
    );
    assert_eq!(header(&resumed, "etag"), etag);
    let rest = resumed
        .into_body()
        .collect()
        .await
        .expect("rest")
        .to_bytes();
    let joined: Vec<u8> = received.iter().chain(rest.iter()).copied().collect();
    assert_eq!(Sha256::digest(&joined), Sha256::digest(&plaintext));

    let foreign = fetch(
        &router,
        &world.viewer,
        &path,
        &[("range", &range), ("if-range", "\"foreign\"")],
    )
    .await;
    assert_eq!(foreign.status(), StatusCode::OK);
    assert_eq!(header(&foreign, "content-length"), LARGE.to_string());
    drop(foreign);

    let tail = fetch(&router, &world.viewer, &path, &[("range", "bytes=-10")]).await;
    assert_eq!(
        header(&tail, "content-range"),
        format!("bytes {}-{}/{LARGE}", LARGE - 10, LARGE - 1)
    );
    let tail = tail.into_body().collect().await.expect("tail").to_bytes();
    assert_eq!(&tail[..], &plaintext[LARGE - 10..]);
    let past = fetch(
        &router,
        &world.viewer,
        &path,
        &[("range", &format!("bytes={LARGE}-"))],
    )
    .await;
    assert_eq!(past.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(header(&past, "content-range"), format!("bytes */{LARGE}"));

    let first = fetch(&router, &world.viewer, &path, &[]).await;
    let second = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(
        (first.status(), second.status()),
        (StatusCode::OK, StatusCode::OK)
    );
    let third = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(header(&third, "retry-after"), "60");
    let (status, body) = error_code(third).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        (body["code"].as_str(), body["scope"].as_str()),
        (Some("rate_limited"), Some("user"))
    );
    drop(first);
    let again = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(
        again.status(),
        StatusCode::OK,
        "a closed stream frees its place"
    );
}

/// User A's export by the path of B, where A is a member too: 404 (B2-13);
/// someone else's export of the same organization: 404; A removed from the
/// organization: 403 `not_member`.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn export_open_rejects_foreign_org_path() {
    let app = app();
    let world = world(&app);
    let bucket = Arc::new(Bucket::default());
    let export = ready(&world, &bucket, &overview(), &content(1_000), the_file).await;
    let router = router(&bucket);
    let other_owner = member(&app, "export-download-b");
    let other = organization(&other_owner, Some(&world.viewer));
    let colleague = member(&app, "export-download-colleague");
    psql(
        "postgres",
        &[
            ("org", world.org.to_string()),
            ("user", colleague.user_id.to_string()),
        ],
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES (:'org',:'user','admin');",
    );

    let by_other_path = fetch(&router, &world.viewer, &file_path(other, export), &[]).await;
    assert_eq!(
        code(by_other_path).await,
        (StatusCode::NOT_FOUND, "not_found".into())
    );
    let by_colleague = fetch(&router, &colleague, &file_path(world.org, export), &[]).await;
    assert_eq!(
        code(by_colleague).await,
        (StatusCode::NOT_FOUND, "not_found".into())
    );
    let own = fetch(&router, &world.viewer, &file_path(world.org, export), &[]).await;
    assert_eq!(own.status(), StatusCode::OK);
    drop(own);

    psql(
        "postgres",
        &[
            ("org", world.org.to_string()),
            ("user", world.viewer.user_id.to_string()),
        ],
        "DELETE FROM public.membership WHERE organization_id=:'org' AND user_id=:'user';",
    );
    let removed = fetch(&router, &world.viewer, &file_path(world.org, export), &[]).await;
    assert_eq!(
        code(removed).await,
        (StatusCode::FORBIDDEN, "not_member".into())
    );
}

/// The three numbers agree: `ExportJob.size_bytes`, `Content-Length` and the
/// bytes received, all equal to `export.plaintext_size`.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn download_export_content_length_equals_plaintext_size() {
    let app = app();
    let world = world(&app);
    let bucket = Arc::new(Bucket::default());
    let plaintext = content(MAX_RANGE_BYTES as usize + 77);
    let export = ready(&world, &bucket, &overview(), &plaintext, the_file).await;
    let router = router(&bucket);
    let job_path = format!(
        "/api/v1/orgs/{}/exports/{}",
        dto::typeid("org", world.org),
        dto::typeid("exp", export)
    );
    let (status, job) = get(&router, &world.viewer, &job_path).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    let response = fetch(&router, &world.viewer, &file_path(world.org, export), &[]).await;
    let length: u64 = header(&response, "content-length").parse().expect("length");
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    assert_eq!(job["size_bytes"], json!(plaintext.len()));
    assert_eq!(length, plaintext.len() as u64);
    assert_eq!(body.len(), plaintext.len());
    assert_eq!(&body[..], &plaintext[..]);
}

/// An open hold of a property key the export touches (a `prop:` filter or a
/// breakdowns dataset) is 410 `export_expired`, as is `expires_at` passed;
/// a hold of another key leaves the file readable; not ready is 409.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn download_export_held_property_key_410() {
    let app = app();
    let world = world(&app);
    let bucket = Arc::new(Bucket::default());
    let filtered = json!({"environment":"production","from":"2026-11-01","to":"2026-11-30",
        "timezone":"Europe/Kyiv","datasets":["overview"],"filters":["prop:plan:pro"]});
    let breakdowns = json!({"environment":"production","from":"2026-11-01","to":"2026-11-30",
        "timezone":"Europe/Kyiv","datasets":["breakdowns"]});
    let by_filter = ready(&world, &bucket, &filtered, &content(500), the_file).await;
    let by_dataset = ready(&world, &bucket, &breakdowns, &content(500), the_file).await;
    let untouched = ready(&world, &bucket, &overview(), &content(500), the_file).await;
    let router = router(&bucket);
    psql(
        "postgres",
        &[
            ("org", world.org.to_string()),
            ("project", world.project.to_string()),
        ],
        "INSERT INTO public.registry_hold (registry_seq,kind,organization_id,project_id,key_name) VALUES (nextval('public.deletion_registry_seq'),'property_key',:'org',:'project','plan');",
    );
    for export in [by_filter, by_dataset] {
        let response = fetch(&router, &world.viewer, &file_path(world.org, export), &[]).await;
        assert_eq!(
            code(response).await,
            (StatusCode::GONE, "export_expired".into())
        );
    }
    let readable = fetch(
        &router,
        &world.viewer,
        &file_path(world.org, untouched),
        &[],
    )
    .await;
    assert_eq!(readable.status(), StatusCode::OK);
    drop(readable);

    psql(
        "postgres",
        &[("id", untouched.to_string())],
        "UPDATE public.export SET expires_at=now()-interval '1 second' WHERE id=:'id';",
    );
    let expired = fetch(
        &router,
        &world.viewer,
        &file_path(world.org, untouched),
        &[],
    )
    .await;
    assert_eq!(
        code(expired).await,
        (StatusCode::GONE, "export_expired".into())
    );
    psql(
        "postgres",
        &[("id", untouched.to_string())],
        "UPDATE public.export SET state='running',expires_at=NULL WHERE id=:'id';",
    );
    let running = fetch(
        &router,
        &world.viewer,
        &file_path(world.org, untouched),
        &[],
    )
    .await;
    assert_eq!(
        code(running).await,
        (StatusCode::CONFLICT, "export_not_ready".into())
    );
}

/// A file that does not open with its row's key fails before the first byte:
/// 500 and the alert code. A chunk broken past the first part cuts the
/// connection after the 200 instead, and logs that.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn download_export_decrypt_error_before_first_byte_500() {
    let app = app();
    let world = world(&app);
    let bucket = Arc::new(Bucket::default());
    let other_key = |plaintext: &[u8], _: Vec<u8>| encrypt(&ExportKey::generate(), plaintext);
    let foreign = ready(&world, &bucket, &overview(), &content(4_000), other_key).await;
    let broken_late = |_: &[u8], mut encrypted: Vec<u8>| {
        let late = encrypted.len() - 1_000;
        encrypted[late] ^= 0xff;
        encrypted
    };
    let late = ready(&world, &bucket, &overview(), &content(LARGE), broken_late).await;
    let router = router(&bucket);
    let logs = Captured::default();
    let sink = logs.clone();
    let subscriber = telemetry::subscriber(LogFormat::Json, Some("info"), move || sink.clone())
        .expect("subscriber");
    let (before, after) = async {
        let before = fetch(&router, &world.viewer, &file_path(world.org, foreign), &[]).await;
        let before = code(before).await;
        let after = fetch(&router, &world.viewer, &file_path(world.org, late), &[]).await;
        let status = after.status();
        let collected = after.into_body().collect().await;
        (before, (status, collected.is_err()))
    }
    .with_subscriber(subscriber)
    .await;
    assert_eq!(
        before,
        (StatusCode::INTERNAL_SERVER_ERROR, "internal_error".into())
    );
    assert_eq!(
        after,
        (StatusCode::OK, true),
        "the stream breaks, it does not end"
    );
    let output = String::from_utf8(logs.0.lock().expect("logs").clone()).expect("UTF8");
    let events: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON log"))
        .collect();
    let codes: Vec<(&str, &str)> = events
        .iter()
        .filter_map(|event| Some((event["code"].as_str()?, event["error"].as_str()?)))
        .collect();
    assert!(
        codes.contains(&("export_download_failed", "export_store_tampered")),
        "{output}"
    );
    assert!(
        codes.contains(&("export_download_aborted", "export_store_tampered")),
        "{output}"
    );
    assert!(!output.contains("AGE-SECRET-KEY"), "{output}");
}

/// Every 200 and 206 writes one `export.downloaded` entry by the caller, with
/// no details (ADR-0003 п. 14); a 416, a 409 and a 410 write none.
#[tokio::test]
#[ignore = "requires dedicated task PostgreSQL LOGIN roles and psql on PATH"]
async fn download_export_audits_each_file_response() {
    let app = app();
    let world = world(&app);
    let bucket = Arc::new(Bucket::default());
    let export = ready(&world, &bucket, &overview(), &content(500), the_file).await;
    let router = router(&bucket);
    let path = file_path(world.org, export);
    let entries = || {
        let rows = psql(
            "postgres",
            &[("id", export.to_string())],
            "SELECT 'entries|' || string_agg(organization_id || ',' || actor_kind || ',' || actor_user_id || ',' || target_type || ',' || details::text, ';') FROM public.audit_event WHERE action='export.downloaded' AND target_id=:'id';",
        );
        rows.get("entries").cloned().unwrap_or_default()
    };

    let whole = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(whole.status(), StatusCode::OK);
    drop(whole);
    let part = fetch(&router, &world.viewer, &path, &[("range", "bytes=0-9")]).await;
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    drop(part);
    let past = fetch(&router, &world.viewer, &path, &[("range", "bytes=500-")]).await;
    assert_eq!(past.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let entry = format!("{},user,{},export,{{}}", world.org, world.viewer.user_id);
    assert_eq!(entries(), format!("{entry};{entry}"));

    psql(
        "postgres",
        &[("id", export.to_string())],
        "UPDATE public.export SET expires_at=now()-interval '1 second' WHERE id=:'id';",
    );
    let expired = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(
        code(expired).await,
        (StatusCode::GONE, "export_expired".into())
    );
    psql(
        "postgres",
        &[("id", export.to_string())],
        "UPDATE public.export SET state='running',expires_at=NULL WHERE id=:'id';",
    );
    let running = fetch(&router, &world.viewer, &path, &[]).await;
    assert_eq!(
        code(running).await,
        (StatusCode::CONFLICT, "export_not_ready".into())
    );
    assert_eq!(entries(), format!("{entry};{entry}"));
}

async fn code(response: Response<Body>) -> (StatusCode, String) {
    let (status, body) = error_code(response).await;
    (status, body["code"].as_str().unwrap_or_default().to_owned())
}
