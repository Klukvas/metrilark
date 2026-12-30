//! The "deleted" letters (ADR-0007 п. 12, 4-06 S5): queued by
//! `lifecycle_advance` for the owners and the initiator fixed at the fence.
//! The name comes from `deletion_job.target_name` at send time; the dates from
//! the moment the row was written, which is the moment of `deleted`.
//! "Deleted from working systems", not "destroyed": `count() = 0` does not
//! prove that disk blocks were overwritten.
use super::MailConfig;
use super::templates::{Context, quoted_name, quoted_project};
use chrono::Duration;

/// Encrypted backups that may still hold the data expire within this many
/// days of the purge (ADR-0007 п. 13, ADR-0008 п. 1).
const BACKUP_EXPIRY_DAYS: i64 = 35;

/// Subject and body of a "deleted" kind, or None for any other kind.
pub(super) fn deleted_text(
    config: &MailConfig,
    kind: &str,
    context: &Context,
) -> Option<(&'static str, String)> {
    let (subject, what) = match kind {
        "project.deleted" => (
            "Metrilark project deleted",
            format!("{} in {}", quoted_project(context), quoted_name(context)),
        ),
        "organization.deleted" => ("Metrilark organization deleted", quoted_name(context)),
        _ => return None,
    };
    let when = context.at.format("%Y-%m-%d %H:%M UTC");
    let backups = (context.at + Duration::days(BACKUP_EXPIRY_DAYS)).format("%Y-%m-%d %H:%M UTC");
    Some((
        subject,
        format!(
            "The data of {what} on Metrilark was deleted from working systems at {when}. Encrypted backups expire no later than {backups}. Previously downloaded exports cannot be recalled.\n\n{}",
            config.origin
        ),
    ))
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
        DateTime::parse_from_rfc3339("2026-12-16T10:20:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn deleted_letters_quote_the_fixed_name_and_give_both_dates() {
        let mut context = Context::at(at(), Some("Acme".into()));
        context.project_name = Some("P".repeat(70) + "TAIL");
        let (subject, project) =
            deleted_text(&config(), "project.deleted", &context).expect("project letter");
        assert_eq!(subject, "Metrilark project deleted");
        assert!(project.contains(&format!(
            "the project \"{}\" (name set by a user)",
            "P".repeat(60)
        )));
        assert!(project.contains("in the organization \"Acme\" (name set by a user)"));
        assert!(!project.contains("TAIL"));
        let organization = Context::at(at(), Some("Acme".into()));
        let (_, organization) = deleted_text(&config(), "organization.deleted", &organization)
            .expect("organization letter");
        for text in [project, organization] {
            assert!(
                text.contains("working systems at 2026-12-16 10:20 UTC"),
                "{text}"
            );
            assert!(
                text.contains("no later than 2027-01-20 10:20 UTC"),
                "{text}"
            );
            assert!(text.contains("cannot be recalled"), "{text}");
            assert!(text.ends_with("\n\nhttps://dashboard.example.test"));
            assert_eq!(text.matches("https://").count(), 1);
        }
    }

    #[test]
    fn deleted_letter_without_a_name_stays_generic() {
        let context = Context::at(at(), None);
        let (_, text) =
            deleted_text(&config(), "project.deleted", &context).expect("project letter");
        assert!(text.starts_with("The data of a project in an organization on Metrilark"));
        assert!(deleted_text(&config(), "project.deletion_scheduled", &context).is_none());
    }
}
