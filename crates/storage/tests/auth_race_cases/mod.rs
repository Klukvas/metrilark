//! Races between the mail worker and the actions that invalidate a queued letter
//! (registration expiry G5, a new email change). The SMTP fixture parks the worker
//! after the message body, so the competing action runs while SMTP is in flight.
use super::*;
use metrilark_storage::mail::{MailAlert, SmtpFailure, SmtpStage};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

const BOUND: Duration = Duration::from_secs(5);

/// SMTP server that reports when the body has arrived and answers only when released.
struct ParkedSmtp {
    port: u16,
    at_data: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
    server: tokio::task::JoinHandle<()>,
}

async fn parked_smtp() -> ParkedSmtp {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("SMTP fixture");
    let port = listener.local_addr().expect("address").port();
    let (reached, at_data) = oneshot::channel();
    let (release, released) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut io = BufReader::new(stream);
        write(&mut io, "220 fixture ESMTP\r\n").await;
        let mut reached = Some(reached);
        let mut released = Some(released);
        loop {
            let mut line = String::new();
            if io.read_line(&mut line).await.expect("SMTP command") == 0 {
                break;
            }
            let reply = if line == "DATA\r\n" {
                write(&mut io, "354 send data\r\n").await;
                read_body(&mut io).await;
                reached
                    .take()
                    .expect("one message")
                    .send(())
                    .expect("test waits");
                released
                    .take()
                    .expect("one message")
                    .await
                    .expect("release");
                "250 accepted\r\n"
            } else if line.starts_with("QUIT") {
                "221 bye\r\n"
            } else {
                "250 ok\r\n"
            };
            write(&mut io, reply).await;
            if line.starts_with("QUIT") {
                break;
            }
        }
    });
    ParkedSmtp {
        port,
        at_data,
        release,
        server,
    }
}

async fn write(io: &mut BufReader<tokio::net::TcpStream>, text: &str) {
    io.get_mut()
        .write_all(text.as_bytes())
        .await
        .expect("reply");
}

async fn read_body(io: &mut BufReader<tokio::net::TcpStream>) {
    loop {
        let mut line = String::new();
        io.read_line(&mut line).await.expect("body");
        if line == ".\r\n" {
            return;
        }
    }
}

fn sender(port: u16) -> PgMail {
    PgMail::new(
        &settings("cp_api"),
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
        keys(),
    )
    .expect("sender")
}

/// Earlier cases leave their own letters queued; the worker must only see this case's row.
async fn quiesce_own_fixtures(db: &PgPool) {
    sqlx::query("UPDATE public.notification_outbox SET state='cancelled' WHERE state IN('pending','deferred','sending') AND (user_id IN(SELECT id FROM public.user WHERE email LIKE 'storage104-%@example.test') OR registration_request_id IN(SELECT id FROM public.registration_request WHERE email LIKE 'storage104-%@example.test'))").execute(db).await.expect("own pending fixtures");
}

/// Queues one registration letter and returns its request and outbox ids.
async fn queued_registration(auth: &PgAuth, db: &PgPool, label: &str) -> (Uuid, Uuid) {
    quiesce_own_fixtures(db).await;
    let address = email(label);
    auth.registration(&address, keys().limit_mac(address.limit()))
        .await
        .expect("register");
    sqlx::query_as("SELECT r.id,o.id FROM public.registration_request r JOIN public.notification_outbox o ON o.registration_request_id=r.id WHERE r.email_canonical=$1 AND o.kind='registration'").bind(address.canonical()).fetch_one(db).await.expect("queued letter")
}

async fn expire(db: &PgPool, request: Uuid) {
    sqlx::query(
        "UPDATE public.registration_request SET expires_at=now()-interval '1 second' WHERE id=$1",
    )
    .bind(request)
    .execute(db)
    .await
    .expect("expire request");
}

type OutboxRow = (String, Option<String>, Option<DateTime<Utc>>, i16);

async fn outbox(db: &PgPool, id: Uuid) -> OutboxRow {
    sqlx::query_as(
        "SELECT state,recipient,terminal_at,attempts FROM public.notification_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(db)
    .await
    .expect("outbox row")
}

/// Expiry that lands before the claim: the worker cancels the letter and never dials SMTP.
pub(super) async fn expiry_before_claim(auth: &PgAuth, db: &PgPool) {
    let (request, letter) = queued_registration(auth, db, "g5-before").await;
    expire(db, request).await;
    // Port 1 has no listener: any SMTP attempt would surface as an error, not Idle.
    assert_eq!(sender(1).poll().await.expect("poll"), MailPoll::Idle);
    let (state, recipient, terminal, attempts) = outbox(db, letter).await;
    assert_eq!((state.as_str(), attempts), ("cancelled", 0));
    assert!(recipient.is_none() && terminal.is_some());
    let tokens: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.one_time_token WHERE registration_request_id=$1",
    )
    .bind(request)
    .fetch_one(db)
    .await
    .expect("tokens");
    assert_eq!(tokens, 0, "a losing claim must not mint a token");
}

/// Claim wins, then expiry runs during SMTP: the late result must not resurrect the row.
pub(super) async fn expiry_during_smtp(auth: &PgAuth, db: &PgPool) {
    let (request, letter) = queued_registration(auth, db, "g5-during").await;
    let smtp = parked_smtp().await;
    let worker = tokio::spawn(async move { sender(smtp.port).poll().await });
    tokio::time::timeout(BOUND, smtp.at_data)
        .await
        .expect("worker reached DATA")
        .expect("fixture");
    assert_eq!(outbox(db, letter).await.0, "sending");
    let capped: bool = sqlx::query_scalar("SELECT bool_and(t.expires_at<=r.expires_at) FROM public.one_time_token t JOIN public.registration_request r ON r.id=t.registration_request_id WHERE r.id=$1").bind(request).fetch_one(db).await.expect("token cap");
    assert!(capped, "token minted at claim must not outlive its request");
    expire(db, request).await;
    let janitor = PgJanitor::new(&settings("cp_janitor")).expect("janitor");
    janitor
        .run_now_for_test()
        .await
        .expect("expiry while sending");
    let cancelled = outbox(db, letter).await;
    assert_eq!(cancelled.0, "cancelled");
    assert!(cancelled.1.is_none() && cancelled.2.is_some());
    smtp.release.send(()).expect("release SMTP");
    let result = tokio::time::timeout(BOUND, worker)
        .await
        .expect("worker finished")
        .expect("task")
        .expect("poll");
    assert_eq!(result, MailPoll::Cancelled);
    assert_eq!(
        outbox(db, letter).await,
        cancelled,
        "late SMTP result changed nothing"
    );
    tokio::time::timeout(BOUND, smtp.server)
        .await
        .expect("bounded fixture")
        .expect("server");
}

/// A worker that crashed in `sending` leaves the row for the next worker after backoff.
pub(super) async fn crashed_sending_is_retried(auth: &PgAuth, db: &PgPool) {
    let (_, letter) = queued_registration(auth, db, "g5-crash").await;
    sqlx::query("UPDATE public.notification_outbox SET state='sending',attempts=1,created_at=now()-interval '2 minutes' WHERE id=$1").bind(letter).execute(db).await.expect("crashed claim");
    let smtp = parked_smtp().await;
    let worker = tokio::spawn(async move { sender(smtp.port).poll().await });
    tokio::time::timeout(BOUND, smtp.at_data)
        .await
        .expect("retried claim reached DATA")
        .expect("fixture");
    smtp.release.send(()).expect("release SMTP");
    let result = tokio::time::timeout(BOUND, worker)
        .await
        .expect("worker finished")
        .expect("task")
        .expect("poll");
    assert_eq!(result, MailPoll::Sent);
    let (state, recipient, _, attempts) = outbox(db, letter).await;
    assert_eq!((state.as_str(), attempts), ("sent", 2));
    assert!(recipient.is_none());
}

/// A new email-change request while the previous confirmation is in SMTP: the old
/// letter is cancelled, its token is dead, and the late result changes nothing.
pub(super) async fn email_change_during_smtp(auth: &PgAuth, db: &PgPool) {
    quiesce_own_fixtures(db).await;
    let address = email("change-race");
    let (view, current) = signup(auth, db, &address).await;
    stepup(auth, &current, &address).await;
    quiesce_own_fixtures(db).await;
    let first = email("change-race-first");
    auth.request_email_change(&current.digest, &first, keys().limit_mac(first.limit()))
        .await
        .expect("first request");
    let letter: Uuid = sqlx::query_scalar("SELECT id FROM public.notification_outbox WHERE user_id=$1 AND kind='email_change.confirm' AND state='pending'").bind(view.user.id).fetch_one(db).await.expect("first letter");
    let smtp = parked_smtp().await;
    let worker = tokio::spawn(async move { sender(smtp.port).poll().await });
    tokio::time::timeout(BOUND, smtp.at_data)
        .await
        .expect("worker reached DATA")
        .expect("fixture");
    let second = email("change-race-second");
    auth.request_email_change(&current.digest, &second, keys().limit_mac(second.limit()))
        .await
        .expect("second request");
    smtp.release.send(()).expect("release SMTP");
    let result = tokio::time::timeout(BOUND, worker)
        .await
        .expect("worker finished")
        .expect("task")
        .expect("poll");
    assert_eq!(result, MailPoll::Cancelled);
    assert_eq!(outbox(db, letter).await.0, "cancelled");
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.one_time_token WHERE outbox_id=$1 AND consumed_at IS NULL",
    )
    .bind(letter)
    .fetch_one(db)
    .await
    .expect("first token");
    assert_eq!(live, 0, "the first letter's token cannot confirm");
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind='email_change.confirm' AND state='pending' AND recipient=$2").bind(view.user.id).bind(second.raw()).fetch_one(db).await.expect("second letter");
    assert_eq!(pending, 1);
    tokio::time::timeout(BOUND, smtp.server)
        .await
        .expect("bounded fixture")
        .expect("server");
}

/// SMTP server that answers MAIL FROM with `mail_reply` and accepts everything else.
async fn scripted_smtp(mail_reply: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("SMTP fixture");
    let port = listener.local_addr().expect("address").port();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut io = BufReader::new(stream);
        write(&mut io, "220 fixture ESMTP\r\n").await;
        loop {
            let mut line = String::new();
            if io.read_line(&mut line).await.expect("SMTP command") == 0 {
                break;
            }
            let reply = if line.starts_with("MAIL FROM") {
                mail_reply
            } else if line == "DATA\r\n" {
                write(&mut io, "354 send data\r\n").await;
                read_body(&mut io).await;
                "250 accepted\r\n"
            } else if line.starts_with("QUIT") {
                "221 bye\r\n"
            } else {
                "250 ok\r\n"
            };
            write(&mut io, reply).await;
            if line.starts_with("QUIT") {
                break;
            }
        }
    });
    (port, server)
}

/// Our relay refuses us: the letter is not the problem, so it keeps its attempt,
/// the token minted for it is voided, and the worker pauses instead of looping.
pub(super) async fn sender_rejection_keeps_the_letter(auth: &PgAuth, db: &PgPool) {
    let (_, letter) = queued_registration(auth, db, "sender-rejected").await;
    let (port, server) = scripted_smtp("550 5.7.1 sender not allowed\r\n").await;
    let sender = sender(port);
    assert_eq!(
        sender.poll().await.expect("poll"),
        MailPoll::Alert(MailAlert::SmtpSender(SmtpFailure {
            stage: SmtpStage::Mail,
            code: Some(550)
        }))
    );
    tokio::time::timeout(BOUND, server)
        .await
        .expect("bounded fixture")
        .expect("server");
    let (state, recipient, terminal, attempts) = outbox(db, letter).await;
    assert_eq!((state.as_str(), attempts), ("pending", 0));
    assert!(recipient.is_some() && terminal.is_none());
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.one_time_token WHERE outbox_id=$1 AND consumed_at IS NULL",
    )
    .bind(letter)
    .fetch_one(db)
    .await
    .expect("tokens");
    assert_eq!(live, 0, "the undelivered token is void");
    // Paused: no new SMTP connection (nothing listens on the old port any more).
    assert_eq!(sender.poll().await.expect("paused poll"), MailPoll::Idle);
    assert_eq!(outbox(db, letter).await.0, "pending");
}

/// A row whose stored address no longer parses fails alone; the next letter still goes.
pub(super) async fn unreadable_row_does_not_block_the_queue(auth: &PgAuth, db: &PgPool) {
    let (broken_request, broken) = queued_registration(auth, db, "unreadable").await;
    sqlx::query("UPDATE public.registration_request SET email='not an address' WHERE id=$1")
        .bind(broken_request)
        .execute(db)
        .await
        .expect("corrupt the stored address");
    let address = email("after-unreadable");
    auth.registration(&address, keys().limit_mac(address.limit()))
        .await
        .expect("second letter");
    let (port, server) = scripted_smtp("250 sender ok\r\n").await;
    assert_eq!(sender(port).poll().await.expect("poll"), MailPoll::Sent);
    tokio::time::timeout(BOUND, server)
        .await
        .expect("bounded fixture")
        .expect("server");
    assert_eq!(outbox(db, broken).await.0, "failed");
}
