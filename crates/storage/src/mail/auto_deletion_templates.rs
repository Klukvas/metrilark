//! Auto-deletion letters to owners (ADR-0007 п. 15, 4-04 S10): on day 60 of
//! an unpaid cycle and when the system schedules the deletion. Fixed text
//! with the quoted organization name and the dashboard root; the dates come
//! from the moment the row was written, the way the timer computed them.
use super::MailConfig;
use super::templates::{Context, quoted_name};
use chrono::Duration;
use metrilark_billing::dates::AUTO_DELETION_NOTICE;

/// The cancellation window of a scheduled deletion (ADR-0007 п. 3).
const CANCEL_WINDOW_DAYS: i64 = 7;

/// Subject and body of an auto-deletion kind, or None for any other kind.
pub(super) fn auto_deletion_text(
    config: &MailConfig,
    kind: &str,
    context: &Context,
) -> Option<(&'static str, String)> {
    let organization = quoted_name(context);
    let origin = &config.origin;
    let (subject, text) = match kind {
        // Written on day 60 or later of the cycle: deletion waits at least
        // the notice after the letter (dates::auto_deletion_at).
        "organization.auto_deletion_warning" => {
            let not_before = (context.at + AUTO_DELETION_NOTICE).format("%Y-%m-%d %H:%M UTC");
            (
                "Metrilark organization will be deleted",
                format!(
                    "{organization} on Metrilark has had no trial and no active subscription for 60 days. Its data will be deleted, not before {not_before}, unless an owner subscribes to a plan or chooses \"Keep data\" on the usage screen of the dashboard."
                ),
            )
        }
        "organization.auto_deletion_scheduled" => {
            let when = context.at.format("%Y-%m-%d %H:%M UTC");
            let until =
                (context.at + Duration::days(CANCEL_WINDOW_DAYS)).format("%Y-%m-%d %H:%M UTC");
            (
                "Metrilark organization deletion",
                format!(
                    "Metrilark scheduled the deletion of {organization} at {when}: it has had no trial and no active subscription for 90 days. Reports, exports and data collection are paused. Any owner can cancel the deletion in the dashboard until {until} and then subscribe to a plan; after that the data is deleted."
                ),
            )
        }
        _ => return None,
    };
    Some((subject, format!("{text}\n\n{origin}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    #[test]
    fn auto_deletion_letters_quote_the_name_and_give_the_dates() {
        let config = MailConfig {
            host: "localhost".into(),
            port: 25,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google: false,
        };
        let at = DateTime::parse_from_rfc3339("2026-12-02T10:20:00Z")
            .expect("time")
            .with_timezone(&Utc);
        let context = Context::at(at, Some("A".repeat(70) + "TAIL"));
        let (_, warning) =
            auto_deletion_text(&config, "organization.auto_deletion_warning", &context)
                .expect("warning");
        assert!(
            warning.contains("not before 2027-01-01 10:20 UTC"),
            "{warning}"
        );
        let (_, scheduled) =
            auto_deletion_text(&config, "organization.auto_deletion_scheduled", &context)
                .expect("scheduled");
        assert!(scheduled.contains("at 2026-12-02 10:20 UTC"), "{scheduled}");
        assert!(
            scheduled.contains("until 2026-12-09 10:20 UTC"),
            "{scheduled}"
        );
        for text in [warning, scheduled] {
            assert!(text.contains(&format!("\"{}\" (name set by a user)", "A".repeat(60))));
            assert!(!text.contains("TAIL"));
            assert!(text.ends_with("\n\nhttps://dashboard.example.test"));
            assert_eq!(text.matches("https://").count(), 1);
        }
        assert!(auto_deletion_text(&config, "organization.deletion_scheduled", &context).is_none());
    }
}
