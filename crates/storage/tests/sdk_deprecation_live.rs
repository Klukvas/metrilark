//! 4-08 S15: the SDK deprecation pass on a live migrated control plane
//! (`scripts/ci.sh --only integration`) under the real `cp_api` login: one
//! letter per organization and manager however many projects send the
//! version and however often the pass repeats, none while the version flush
//! is stale, none for an unverified browser version or a version outside
//! its stage day.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

#[path = "billing_schema_live/fixture.rs"]
mod fixture;

use fixture::Database;
use metrilark_core::config::PostgresSettings;
use metrilark_identity::{SecretString, SessionKeys};
use metrilark_storage::mail::{MailConfig, MailPoll, PgMail};
use metrilark_storage::sdk_deprecation::{DeprecationRun, PgSdkDeprecation};
use sqlx::{AssertSqlSafe, PgPool};
use std::sync::Arc;
use uuid::Uuid;

fn variable(key: &str) -> Option<String> {
    std::env::var(format!("METRILARK__CONTROL_DB__{key}")).ok()
}

/// `cp_api`'s login, with the superuser's password, and the API keys.
async fn cp_api(db: &PgPool) -> (PostgresSettings, Arc<SessionKeys>) {
    let password = variable("PASSWORD").expect("METRILARK__CONTROL_DB__PASSWORD");
    fixture::set_login_password("cp_api").await;
    let database: String = sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .expect("database");
    let settings = PostgresSettings {
        host: variable("HOST").unwrap_or_else(|| "127.0.0.1".to_owned()),
        port: variable("PORT").map_or(5432, |port| port.parse().expect("port")),
        user: "cp_api".into(),
        database,
        max_connections: 1,
        acquire_timeout_ms: 5000,
        password: Some(password.into()),
        password_file: None,
    };
    let keys = SessionKeys::new(
        1,
        SecretString::from("fixture-master-key-00000000000000000000"),
        None,
        SecretString::from("fixture-suppression-key-000000000000000"),
    )
    .expect("keys");
    (settings, Arc::new(keys))
}

async fn exec(db: &PgPool, sql: &str) {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(db)
        .await
        .expect(sql);
}

async fn person(db: &PgPool, label: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO public.user (email,email_canonical,name) VALUES ($1,$1,$2) RETURNING id",
    )
    .bind(format!("{label}-{}@example.test", Uuid::new_v4().simple()))
    .bind(label)
    .fetch_one(db)
    .await
    .expect("user")
}

/// An organization with an owner, an admin and a viewer.
async fn organization(db: &PgPool) -> Uuid {
    let owner = person(db, "owner").await;
    let mut tx = db.begin().await.expect("seed tx");
    let organization: Uuid = sqlx::query_scalar(
        "INSERT INTO public.organization (name,created_by,trial_eligible) VALUES ('Sdk',$1,false) RETURNING id",
    )
    .bind(owner)
    .fetch_one(&mut *tx)
    .await
    .expect("organization");
    sqlx::query(
        "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,'owner')",
    )
    .bind(organization)
    .bind(owner)
    .execute(&mut *tx)
    .await
    .expect("owner");
    tx.commit().await.expect("seed commit");
    for role in ["admin", "viewer"] {
        let user = person(db, role).await;
        sqlx::query(
            "INSERT INTO public.membership (organization_id,user_id,role) VALUES ($1,$2,$3)",
        )
        .bind(organization)
        .bind(user)
        .bind(role)
        .execute(db)
        .await
        .expect("member");
    }
    organization
}

/// A project of `organization` that sent `version` of the browser SDK in
/// `hours` distinct hours, the last one now.
async fn sends(db: &PgPool, organization: Uuid, version: (i16, i16, i16), hours: i32) {
    let project: Uuid = sqlx::query_scalar(
        "INSERT INTO public.project (organization_id,name,timezone) VALUES ($1,'Shop','UTC') RETURNING id",
    )
    .bind(organization)
    .fetch_one(db)
    .await
    .expect("project");
    let environment: Uuid = sqlx::query_scalar(
        "INSERT INTO public.environment (project_id,kind,hostname_filter_enabled) VALUES ($1,'production',false) RETURNING id",
    )
    .bind(project)
    .fetch_one(db)
    .await
    .expect("environment");
    sqlx::query(
        "INSERT INTO public.sdk_version_seen (project_id,environment_id,source_class,sdk_name,major,minor,patch,first_seen_at,last_seen_at,hours_seen) \
         VALUES ($1,$2,'public_browser','browser',$3,$4,$5,date_trunc('hour',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'-interval '40 days',date_trunc('hour',now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC',$6)",
    )
    .bind(project)
    .bind(environment)
    .bind(version.0)
    .bind(version.1)
    .bind(version.2)
    .bind(hours)
    .execute(db)
    .await
    .expect("version seen");
}

/// Letters of the organization: `(role, count)` by role of the recipient.
async fn letters(db: &PgPool, organization: Uuid) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT m.role,count(*) FROM public.notification_outbox o \
         JOIN public.membership m ON m.user_id=o.user_id AND m.organization_id=o.organization_id \
         WHERE o.kind='sdk.deprecation' AND o.organization_id=$1 GROUP BY m.role ORDER BY m.role",
    )
    .bind(organization)
    .fetch_all(db)
    .await
    .expect("letters")
}

#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn one_letter_per_organization_and_manager_across_repeated_passes() {
    let database = Database::new().await;
    let db = &database.admin;
    // 1.0.0 ends in 90 days minus an hour: its 90-day stage began an hour
    // ago. 1.1.0 ends in 60 days: no stage today.
    exec(
        db,
        "INSERT INTO public.sdk_release (sdk_name,major,minor,patch,released_at,support_ends_at) VALUES \
         ('browser',1,0,0,now()-interval '1 year',now()+interval '90 days'-interval '1 hour'), \
         ('browser',1,1,0,now()-interval '1 year',now()+interval '60 days')",
    )
    .await;
    let both = organization(db).await;
    sends(db, both, (1, 0, 0), 30).await;
    sends(db, both, (1, 0, 0), 48).await;
    let unverified = organization(db).await;
    sends(db, unverified, (1, 0, 0), 5).await;
    let off_stage = organization(db).await;
    sends(db, off_stage, (1, 1, 0), 30).await;
    let (settings, keys) = cp_api(db).await;
    let task = PgSdkDeprecation::new(&settings, keys).expect("pass");

    // No flush in the last 24 h: the version list cannot be trusted yet.
    exec(
        db,
        "INSERT INTO public.sdk_seen_flush (instance_id,flushed_at) VALUES ('ingest-1',now()-interval '25 hours')",
    )
    .await;
    assert_eq!(
        task.run().await.expect("stale pass"),
        DeprecationRun {
            stale: true,
            ..DeprecationRun::default()
        }
    );
    assert!(letters(db, both).await.is_empty());

    exec(db, "UPDATE public.sdk_seen_flush SET flushed_at=now()").await;
    let first = task.run().await.expect("first pass");
    assert_eq!(first.organizations, 1);
    assert_eq!(first.failed, 0);
    for repeat in 0..2 {
        let again = task.run().await.expect("repeated pass");
        assert_eq!(again.organizations, 0, "repeat {repeat}");
    }
    let managers = vec![("admin".to_owned(), 1), ("owner".to_owned(), 1)];
    assert_eq!(letters(db, both).await, managers);
    assert!(
        letters(db, unverified).await.is_empty(),
        "under 24 hours seen"
    );
    assert!(letters(db, off_stage).await.is_empty(), "no stage today");

    // The day's letters went out and turned terminal: still one per day.
    exec(
        db,
        "UPDATE public.notification_outbox SET state='sent',sent_at=now() WHERE kind='sdk.deprecation'",
    )
    .await;
    assert_eq!(task.run().await.expect("after sending").organizations, 0);
    assert_eq!(letters(db, both).await, managers);
}

/// The worker reads the versions at send time: the letter lists each ending
/// version the organization sends, earliest end first, and a letter whose
/// organization sends none any more is cancelled without SMTP.
#[tokio::test]
#[ignore = "needs compose PostgreSQL; scripts/ci.sh --only integration"]
async fn the_worker_lists_the_versions_or_cancels_the_letter() {
    let database = Database::new().await;
    let db = &database.admin;
    exec(
        db,
        "INSERT INTO public.sdk_release (sdk_name,major,minor,patch,released_at,support_ends_at) VALUES \
         ('browser',1,0,0,now()-interval '1 year',now()+interval '90 days'-interval '1 hour'), \
         ('browser',1,1,0,now()-interval '1 year',now()+interval '60 days'), \
         ('browser',2,0,0,now()-interval '1 month',NULL)",
    )
    .await;
    exec(
        db,
        "INSERT INTO public.sdk_seen_flush (instance_id) VALUES ('ingest-1')",
    )
    .await;
    let sending = organization(db).await;
    sends(db, sending, (1, 0, 0), 30).await;
    sends(db, sending, (1, 1, 0), 30).await;
    sends(db, sending, (2, 0, 0), 30).await;
    let (settings, keys) = cp_api(db).await;
    let task = PgSdkDeprecation::new(&settings, keys.clone()).expect("pass");
    assert_eq!(task.run().await.expect("pass").organizations, 1);
    exec(
        db,
        "UPDATE public.notification_outbox SET state='cancelled' WHERE kind='sdk.deprecation' \
         AND user_id IN (SELECT user_id FROM public.membership WHERE role='admin')",
    )
    .await;
    // An organization that no longer sends an ending version.
    let upgraded = organization(db).await;
    sends(db, upgraded, (2, 0, 0), 30).await;
    let upgraded_owner: Uuid = sqlx::query_scalar(
        "SELECT user_id FROM public.membership WHERE organization_id=$1 AND role='owner'",
    )
    .bind(upgraded)
    .fetch_one(db)
    .await
    .expect("owner");
    sqlx::query(
        "INSERT INTO public.notification_outbox (kind,user_id,organization_id,recipient_limit_hmac) \
         VALUES ('sdk.deprecation',$1,$2,$3)",
    )
    .bind(upgraded_owner)
    .bind(upgraded)
    .bind([7u8; 32].as_slice())
    .execute(db)
    .await
    .expect("stale letter");

    let (port, bodies) = smtp_sink().await;
    let mail = PgMail::new(
        &settings,
        MailConfig {
            host: "127.0.0.1".into(),
            port,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        },
        keys,
    )
    .expect("sender");
    let mut sent = 0;
    for _ in 0..6 {
        match mail.poll().await.expect("poll") {
            MailPoll::Sent => sent += 1,
            MailPoll::Idle => break,
            _ => {}
        }
    }
    assert_eq!(sent, 1, "the owner's letter only");
    let body = bodies.lock().expect("bodies").join("");
    let unfolded = body.replace("=\r\n", "").replace("\r\n", "\n");
    let first = unfolded
        .find("- browser 1.1.0: support ends")
        .expect("1.1.0 listed");
    let second = unfolded
        .find("- browser 1.0.0: support ends")
        .expect("1.0.0 listed");
    assert!(first < second, "earliest end first: {unfolded}");
    assert!(!unfolded.contains("browser 2.0.0"), "no end of support set");
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM public.notification_outbox WHERE kind='sdk.deprecation' AND organization_id=$1",
    )
    .bind(upgraded)
    .fetch_all(db)
    .await
    .expect("states");
    assert_eq!(states, vec!["cancelled".to_owned()]);
}

/// An SMTP server that accepts every letter and keeps each DATA body.
async fn smtp_sink() -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("SMTP sink");
    let port = listener.local_addr().expect("address").port();
    let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = bodies.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let mut io = BufReader::new(stream);
            io.get_mut()
                .write_all(b"220 sink ESMTP\r\n")
                .await
                .expect("greeting");
            loop {
                let mut line = String::new();
                if io.read_line(&mut line).await.expect("command") == 0 {
                    break;
                }
                let reply = if line == "DATA\r\n" {
                    io.get_mut().write_all(b"354 go\r\n").await.expect("DATA");
                    let mut body = String::new();
                    loop {
                        let mut line = String::new();
                        io.read_line(&mut line).await.expect("body");
                        if line == ".\r\n" {
                            break;
                        }
                        body.push_str(&line);
                    }
                    kept.lock().expect("bodies").push(body);
                    "250 queued\r\n"
                } else if line.starts_with("QUIT") {
                    "221 bye\r\n"
                } else {
                    "250 ok\r\n"
                };
                io.get_mut()
                    .write_all(reply.as_bytes())
                    .await
                    .expect("reply");
                if line.starts_with("QUIT") {
                    break;
                }
            }
        }
    });
    (port, bodies)
}
