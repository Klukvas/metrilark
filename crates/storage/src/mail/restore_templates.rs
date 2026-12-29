//! Letters of a control-plane restore (ADR-0003 п. 5 steps 4–5, ADR-0007
//! п. 11; 4-07 S22). `restore_notify` queues one letter per user: an owner of
//! a live organization gets the owner letter, which carries the user part
//! too (decision 4-07 S22: one letter per user, not one per organization).
//! `lifecycle_reconcile_apply` queues the rescheduled-deletion letters. The
//! time shown is when the restore queued the letter: what was changed in
//! the hours before it may be lost and must be repeated.
use super::MailConfig;
use super::templates::{Context, quoted_name, quoted_project};

const USER_PART: &str = "If you changed your password or email address, or deleted your account, shortly before this moment, please do it again: those changes may have been lost.";

/// Subject and body of a restore kind, or None for any other kind.
pub(super) fn restore_text(
    config: &MailConfig,
    kind: &str,
    context: &Context,
) -> Option<(&'static str, String)> {
    let when = context.at.format("%Y-%m-%d %H:%M UTC");
    let origin = &config.origin;
    let (subject, text) = match kind {
        "restore.user_notice" => (
            "Metrilark data was restored",
            format!("Metrilark restored its account data from a backup at {when}. {USER_PART}"),
        ),
        "restore.owner_notice" => (
            "Metrilark data was restored: check your organizations",
            format!(
                "Metrilark restored its account data from a backup at {when}. In the organizations you own, please check roles, members and backend keys changed shortly before this moment, send pending invitations again, and repeat any deletion or cancellation of a deletion you requested then. {USER_PART}"
            ),
        ),
        "project.deletion_rescheduled" => (
            "Metrilark project deletion",
            format!(
                "After a restore of Metrilark data at {when}, the deletion of {} in {} is scheduled again. You can still cancel it in the dashboard for at least 72 hours.",
                quoted_project(context),
                quoted_name(context)
            ),
        ),
        "organization.deletion_rescheduled" => (
            "Metrilark organization deletion",
            format!(
                "After a restore of Metrilark data at {when}, the deletion of {} is scheduled again. You can still cancel it in the dashboard for at least 72 hours.",
                quoted_name(context)
            ),
        ),
        _ => return None,
    };
    Some((subject, format!("{text}\n\n{origin}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn config() -> MailConfig {
        MailConfig {
            host: "localhost".into(),
            port: 25,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        }
    }

    fn at() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-17T03:40:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn restore_letters_give_the_moment_and_what_to_repeat() {
        let context = Context::at(at(), None);
        let (_, user) = restore_text(&config(), "restore.user_notice", &context).expect("user");
        assert!(user.contains("2026-12-17 03:40 UTC") && user.contains(USER_PART));
        let (_, owner) = restore_text(&config(), "restore.owner_notice", &context).expect("owner");
        assert!(owner.contains("backend keys") && owner.contains(USER_PART));
        assert!(restore_text(&config(), "account.deleted", &context).is_none());
    }

    #[test]
    fn rescheduled_letters_quote_the_names() {
        let mut context = Context::at(at(), Some("Acme".into()));
        context.project_name = Some("Shop".into());
        let (_, project) =
            restore_text(&config(), "project.deletion_rescheduled", &context).expect("project");
        assert!(project.contains("\"Shop\" (name set by a user)"));
        assert!(project.contains("\"Acme\" (name set by a user)"));
        let (_, organization) =
            restore_text(&config(), "organization.deletion_rescheduled", &context).expect("org");
        assert!(organization.contains("72 hours"));
    }
}
