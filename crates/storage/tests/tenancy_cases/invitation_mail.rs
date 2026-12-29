//! The worker and invitation letters, against the owned Mailpit: the token is
//! minted at send time and rotated by a resend; the recipient budget and a
//! registry hold park a letter as `deferred`; an expired invitation's letter
//! is cancelled.
use super::super::{World, hold_seq, keys, settings};
use super::invitations::address;
use metrilark_control::authz::Role;
use metrilark_identity::EmailForms;
use metrilark_storage::mail::{MailConfig, MailPoll, PgMail};
use uuid::Uuid;

fn sender() -> PgMail {
    let port = std::env::var("METRILARK_AUTH_TEST_SMTP_PORT").expect("Mailpit port");
    let config = MailConfig {
        host: "127.0.0.1".into(),
        port: port.parse().expect("port"),
        from: "robot@example.test".into(),
        origin: "https://dashboard.example.test".into(),
        starttls: false,
        env: None,
        credentials: None,
        google: false,
    };
    PgMail::new(&settings("cp_api"), config, keys()).expect("sender")
}

/// Cancel earlier tenancy fixtures; other suites may still have queued mail.
async fn quiet(w: &World) {
    let sql = "UPDATE public.notification_outbox SET state='cancelled' WHERE state IN ('pending','deferred','sending') AND (user_id IN (SELECT id FROM public.user WHERE email LIKE 'tenancy105-%') OR invitation_id IN (SELECT id FROM public.invitation WHERE email LIKE 'tenancy105-%'))";
    sqlx::query(sql).execute(&w.db).await.expect("quiet queue");
}

/// Capture the new letter, including on resend when an older one is already sent.
async fn pending_letter(w: &World, invitation: Uuid) -> Uuid {
    let letters: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM public.notification_outbox WHERE invitation_id=$1 AND kind='invitation' AND state='pending'")
        .bind(invitation).fetch_all(&w.db).await.expect("pending invitation letter");
    assert_eq!(letters.len(), 1, "invitation {invitation}: {letters:?}");
    letters[0]
}

/// A poll can process another suite's mail. Only our exact outbox row proves
/// progress; the bounded history identifies starvation or an unexpected outcome.
async fn poll_until(
    w: &World,
    mail: &PgMail,
    invitation: Uuid,
    letter: Uuid,
    expected: &str,
) -> MailPoll {
    const MAX_POLLS: usize = 100;
    let mut history = Vec::new();
    for _ in 0..MAX_POLLS {
        let poll = mail.poll().await.unwrap_or_else(|error| {
            panic!("invitation {invitation}, outbox {letter}: {error:?}; polls={history:?}")
        });
        let (state, attempts, unsent): (String, i16, bool) = sqlx::query_as("SELECT state,attempts,sent_at IS NULL FROM public.notification_outbox WHERE id=$1 AND invitation_id=$2 AND kind='invitation'")
            .bind(letter).bind(invitation).fetch_one(&w.db).await.expect("own invitation letter");
        history.push((poll, state.clone(), attempts));
        if state == expected {
            if expected == "deferred" {
                assert_eq!((attempts, unsent), (0, true), "{history:?}");
            }
            return poll;
        }
        assert!(
            matches!(state.as_str(), "pending" | "deferred" | "sending"),
            "invitation {invitation}, outbox {letter}: expected {expected}; polls={history:?}"
        );
    }
    panic!(
        "invitation {invitation}, outbox {letter}: did not reach {expected} after {MAX_POLLS} polls; polls={history:?}"
    );
}

async fn tokens(w: &World, invitation: Uuid) -> Vec<(bool, bool)> {
    let sql = "SELECT t.consumed_at IS NULL,t.expires_at=i.expires_at FROM public.one_time_token t JOIN public.invitation i ON i.id=t.invitation_id WHERE t.invitation_id=$1 ORDER BY t.created_at,t.id";
    let query = sqlx::query_as(sql).bind(invitation);
    query.fetch_all(&w.db).await.expect("tokens")
}

async fn delivery(w: &World, invitation: Uuid) -> String {
    let sql = "SELECT delivery FROM public.invitation WHERE id=$1";
    let query = sqlx::query_scalar(sql).bind(invitation);
    query.fetch_one(&w.db).await.expect("delivery")
}

/// Letters already sent to the address in the last hour, as fixture rows.
async fn fill_recipient_budget(w: &World, invitation: Uuid, email: &EmailForms) {
    let sql = "INSERT INTO public.notification_outbox (kind,invitation_id,recipient_limit_hmac,state,created_at,sent_at) SELECT 'invitation',$1,$2,'sent',now()-interval '1 day',now()-interval '10 minutes' FROM generate_series(1,3)";
    let mac = keys().limit_mac(email.limit());
    let insert = sqlx::query(sql).bind(invitation).bind(mac.as_slice());
    insert.execute(&w.db).await.expect("sent letters");
}

pub(crate) async fn delivery_rotation_and_deferral(w: &World) {
    let owner = w.person("mail-owner").await;
    let org = w.organization(&owner).await;
    let mail = sender();
    quiet(w).await;
    let guest = address("mail");
    let invited = w
        .invite(&owner, org, &guest, Role::Viewer)
        .await
        .expect("invite");
    let first = pending_letter(w, invited.id).await;
    assert_eq!(
        poll_until(w, &mail, invited.id, first, "sent").await,
        MailPoll::Sent
    );
    assert_eq!(w.invitation_letters(invited.id).await, ["sent"]);
    assert_eq!(delivery(w, invited.id).await, "sent");
    assert_eq!(
        tokens(w, invited.id).await,
        [(true, true)],
        "expires with the invitation"
    );
    w.age_letters(invited.id).await;
    w.resend(&owner, org, invited.id).await.expect("resend");
    assert_eq!(delivery(w, invited.id).await, "queued");
    let resent = pending_letter(w, invited.id).await;
    assert_ne!(first, resent, "resend queues a new letter");
    assert_eq!(
        poll_until(w, &mail, invited.id, resent, "sent").await,
        MailPoll::Sent
    );
    assert_eq!(w.invitation_letters(invited.id).await, ["sent", "sent"]);
    assert_eq!(delivery(w, invited.id).await, "sent");
    assert_eq!(
        tokens(w, invited.id).await,
        [(false, true), (true, true)],
        "the resent letter's token replaces the first"
    );
    recipient_budget(w, &owner, org, &mail).await;
    held_recipient(w, &owner, org, &mail).await;
    let late = w
        .invite(&owner, org, &address("late"), Role::Viewer)
        .await
        .expect("invite");
    let letter = pending_letter(w, late.id).await;
    w.expire(late.id).await;
    poll_until(w, &mail, late.id, letter, "cancelled").await;
    assert_eq!(w.invitation_letters(late.id).await, ["cancelled"]);
    assert!(
        tokens(w, late.id).await.is_empty(),
        "no token for a dead invitation"
    );
}

async fn recipient_budget(w: &World, owner: &super::super::Person, org: Uuid, mail: &PgMail) {
    let busy = address("busy");
    let invited = w
        .invite(owner, org, &busy, Role::Viewer)
        .await
        .expect("invite");
    let letter = pending_letter(w, invited.id).await;
    fill_recipient_budget(w, invited.id, &busy).await;
    poll_until(w, mail, invited.id, letter, "deferred").await;
    let letters = w.invitation_letters(invited.id).await;
    assert_eq!(letters, ["sent", "sent", "sent", "deferred"]);
    assert_eq!(delivery(w, invited.id).await, "queued", "no reason shown");
    assert!(tokens(w, invited.id).await.is_empty());
    let sql = "UPDATE public.notification_outbox SET sent_at=sent_at-interval '1 day' WHERE invitation_id=$1 AND state='sent'";
    sqlx::query(sql)
        .bind(invited.id)
        .execute(&w.db)
        .await
        .expect("free budget");
    assert_eq!(
        poll_until(w, mail, invited.id, letter, "sent").await,
        MailPoll::Sent
    );
    assert_eq!(w.invitation_letters(invited.id).await, ["sent"; 4]);
    assert_eq!(delivery(w, invited.id).await, "sent");
    assert_eq!(tokens(w, invited.id).await, [(true, true)]);
}

async fn held_recipient(w: &World, owner: &super::super::Person, org: Uuid, mail: &PgMail) {
    let held = w.person("mail-held").await;
    let seq = hold_seq();
    let sql = "INSERT INTO public.registry_hold (registry_seq,kind,user_id) VALUES ($1,'user',$2)";
    sqlx::query(sql)
        .bind(seq)
        .bind(held.id)
        .execute(&w.db)
        .await
        .expect("hold");
    let invited = w
        .invite(owner, org, &held.email, Role::Viewer)
        .await
        .expect("same 201");
    let letter = pending_letter(w, invited.id).await;
    poll_until(w, mail, invited.id, letter, "deferred").await;
    assert_eq!(w.invitation_letters(invited.id).await, ["deferred"]);
    assert_eq!(delivery(w, invited.id).await, "queued");
    assert!(tokens(w, invited.id).await.is_empty());
    let sql = "UPDATE public.registry_hold SET voided_at=now() WHERE registry_seq=$1";
    sqlx::query(sql)
        .bind(seq)
        .execute(&w.db)
        .await
        .expect("void");
    assert_eq!(
        poll_until(w, mail, invited.id, letter, "sent").await,
        MailPoll::Sent
    );
    assert_eq!(w.invitation_letters(invited.id).await, ["sent"]);
    assert_eq!(delivery(w, invited.id).await, "sent");
    assert_eq!(tokens(w, invited.id).await, [(true, true)]);
}
