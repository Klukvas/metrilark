use super::*;
use metrilark_storage::mail::MailAlert;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn smtp_fixture(
    rcpt: &'static str,
    data: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("SMTP fixture");
    let port = listener.local_addr().expect("address").port();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut io = BufReader::new(stream);
        io.get_mut()
            .write_all(b"220 fixture ESMTP\r\n")
            .await
            .expect("greeting");
        loop {
            let mut line = String::new();
            if io.read_line(&mut line).await.expect("SMTP command") == 0 {
                break;
            }
            let reply = if line.starts_with("EHLO") {
                "250 fixture\r\n"
            } else if line.starts_with("MAIL FROM") {
                "250 accepted\r\n"
            } else if line.starts_with("RCPT TO") {
                rcpt
            } else if line == "DATA\r\n" {
                io.get_mut()
                    .write_all(b"354 send data\r\n")
                    .await
                    .expect("DATA");
                loop {
                    let mut line = String::new();
                    io.read_line(&mut line).await.expect("body");
                    if line == ".\r\n" {
                        break;
                    }
                }
                data
            } else {
                "221 bye\r\n"
            };
            io.get_mut()
                .write_all(reply.as_bytes())
                .await
                .expect("reply");
            if line.starts_with("QUIT") {
                break;
            }
        }
    });
    (port, task)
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
async fn notice(auth: &PgAuth, db: &PgPool) -> (Uuid, EmailForms) {
    let address = email("smtp");
    let (view, _) = signup(auth, db, &address).await;
    let id:Uuid=sqlx::query_scalar("INSERT INTO public.notification_outbox(kind,user_id,recipient_limit_hmac) VALUES('password.changed',$1,$2) RETURNING id").bind(view.user.id).bind(keys().limit_mac(address.limit()).as_slice()).fetch_one(db).await.expect("notice");
    (id, address)
}
pub(super) async fn suppression(auth: &PgAuth, db: &PgPool) {
    for (rcpt, data, should_suppress) in [
        ("550 5.1.1 missing\r\n", "250 accepted\r\n", true),
        ("550 5.1.10 null MX\r\n", "250 accepted\r\n", true),
        ("550 5.2.1 disabled\r\n", "250 accepted\r\n", true),
        ("550 recipient rejected\r\n", "250 accepted\r\n", false),
        ("550 5.7.1 policy\r\n", "250 accepted\r\n", false),
        ("250 accepted\r\n", "550 5.1.1 DATA rejected\r\n", false),
    ] {
        let (id, address) = notice(auth, db).await;
        let (port, server) = smtp_fixture(rcpt, data).await;
        let result = sender(port).poll().await.expect("SMTP outcome");
        if should_suppress {
            assert_eq!(result, MailPoll::Failed);
        } else {
            assert!(
                matches!(
                    result,
                    MailPoll::Alert(MailAlert::SmtpConfiguration(failure))
                        if failure.code == Some(550)
                ),
                "{result:?}"
            );
        }
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .expect("bounded fixture")
            .expect("server");
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM public.email_suppression WHERE address_hmac=$1)",
        )
        .bind(keys().suppression_mac(address.limit()).as_slice())
        .fetch_one(db)
        .await
        .expect("suppression");
        assert_eq!(exists, should_suppress);
        let state: (String, Option<String>, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT state,recipient,terminal_at FROM public.notification_outbox WHERE id=$1",
        )
        .bind(id)
        .fetch_one(db)
        .await
        .expect("terminal");
        assert_eq!(state.0, "failed");
        assert!(state.1.is_none());
        assert!(state.2.is_some());
    }
    atomic_suppression_failure(auth, db).await;
}
async fn atomic_suppression_failure(auth: &PgAuth, db: &PgPool) {
    let (id, address) = notice(auth, db).await;
    let (port, server) = smtp_fixture("550 5.1.1 missing\r\n", "250 accepted\r\n").await;
    sqlx::query("REVOKE INSERT(address_hmac,reason,created_at,expires_at) ON public.email_suppression FROM cp_api").execute(db).await.expect("inject suppression failure");
    let result = sender(port).poll().await;
    sqlx::query("GRANT INSERT(address_hmac,reason,created_at,expires_at) ON public.email_suppression TO cp_api").execute(db).await.expect("restore exact grants");
    assert!(matches!(result, Err(AuthError::Unavailable)));
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("bounded fixture")
        .expect("server");
    let state: String =
        sqlx::query_scalar("SELECT state FROM public.notification_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(db)
            .await
            .expect("rollback state");
    assert_eq!(state, "sending");
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM public.email_suppression WHERE address_hmac=$1)",
    )
    .bind(keys().suppression_mac(address.limit()).as_slice())
    .fetch_one(db)
    .await
    .expect("rollback suppression");
    assert!(!exists);
    sqlx::query("UPDATE public.notification_outbox SET state='cancelled' WHERE id=$1")
        .bind(id)
        .execute(db)
        .await
        .expect("own fixture terminal");
}

pub(super) async fn held_recipient(auth: &PgAuth, db: &PgPool) {
    let target = email("held-target");
    let (target_view, _) = signup(auth, db, &target).await;
    let seq = (u64::from_be_bytes(*random_id().as_bytes().first_chunk::<8>().expect("bytes"))
        & (i64::MAX as u64)) as i64;
    sqlx::query("INSERT INTO public.registry_hold(registry_seq,kind,user_id) VALUES($1,'user',$2)")
        .bind(seq)
        .bind(target_view.user.id)
        .execute(db)
        .await
        .expect("target hold");
    let address = email("held-sender");
    let (view, current) = signup(auth, db, &address).await;
    stepup(auth, &current, &address).await;
    auth.request_email_change(&current.digest, &target, keys().limit_mac(target.limit()))
        .await
        .expect("neutral accepted");
    // Port 1 has no SMTP fixture: a held explicit recipient must be cancelled before network I/O.
    assert_eq!(
        sender(1).poll().await.expect("held target cancelled"),
        MailPoll::Idle
    );
    let state:String=sqlx::query_scalar("SELECT state FROM public.notification_outbox WHERE user_id=$1 AND kind='email_change.taken'").bind(view.user.id).fetch_one(db).await.expect("taken mail");
    assert_eq!(state, "cancelled");
}

pub(super) async fn recovery_budget(auth: &PgAuth, db: &PgPool) {
    let address = email("recovery-budget");
    let (view, _) = signup(auth, db, &address).await;
    let mac = keys().limit_mac(address.limit());
    let mut requests = tokio::task::JoinSet::new();
    for _ in 0..12 {
        let auth = auth.clone();
        let address = address.clone();
        requests.spawn(async move { auth.recovery(&address, mac).await });
    }
    while let Some(result) = requests.join_next().await {
        result.expect("concurrent request").expect("neutral")
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind='recovery'",
    )
    .bind(view.user.id)
    .fetch_one(db)
    .await
    .expect("hour budget");
    assert_eq!(count, 3);
    for _ in 0..3 {
        sqlx::query("UPDATE public.notification_outbox SET created_at=now()-interval '2 hours' WHERE user_id=$1 AND kind='recovery'").bind(view.user.id).execute(db).await.expect("own historical fixtures");
        for _ in 0..3 {
            auth.recovery(&address, mac)
                .await
                .expect("new hourly window")
        }
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.notification_outbox WHERE user_id=$1 AND kind='recovery'",
    )
    .bind(view.user.id)
    .fetch_one(db)
    .await
    .expect("no daily recovery limit");
    assert_eq!(count, 12);
}
