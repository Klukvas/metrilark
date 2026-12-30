//! Service letters outside every budget (ADR-0003 п. 9, 4-08 S15): planned
//! maintenance with ingestion stopped (operations, availability method
//! «Исключения») and SDK versions near the end of their support
//! (operations «Версии SDK»). Fixed text; only dates, SDK names and versions
//! from the control plane, and the dashboard root.
use super::MailConfig;
use super::templates::{Context, quoted_name};
use chrono::{DateTime, Duration, NaiveTime, Utc};

/// The availability method: the announcement goes out no later than 72 h
/// before the window.
const MAINTENANCE_NOTICE_HOURS: i64 = 72;
/// Windows start at 01:00 UTC and end by 05:00 UTC, at most 60 min each.
const MAINTENANCE_WINDOW_START_HOUR: i64 = 1;

/// One SDK version a project of the organization still sends, and when its
/// support ends (`sdk_release.support_ends_at`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SdkEndOfSupport {
    pub sdk: String,
    pub version: String,
    pub support_ends_at: DateTime<Utc>,
}

/// The maintenance window a letter announced at `announced_at` names: the
/// first 01:00 UTC at least 72 h later. An outbox row has no column for a
/// date, so the letter's own time fixes the window, and the operator's
/// `email maintenance-notice --start` must name exactly this instant.
pub fn maintenance_window_start(announced_at: DateTime<Utc>) -> DateTime<Utc> {
    let earliest = announced_at + Duration::hours(MAINTENANCE_NOTICE_HOURS);
    let same_day = earliest.date_naive().and_time(NaiveTime::MIN).and_utc()
        + Duration::hours(MAINTENANCE_WINDOW_START_HOUR);
    if same_day >= earliest {
        same_day
    } else {
        same_day + Duration::days(1)
    }
}

/// Subject and body of a service kind, or None for any other kind.
pub(super) fn service_text(
    config: &MailConfig,
    kind: &str,
    context: &Context,
) -> Option<(&'static str, String)> {
    let origin = &config.origin;
    let (subject, text) = match kind {
        "maintenance.planned" => {
            let day = maintenance_window_start(context.at).format("%Y-%m-%d");
            (
                "Metrilark planned maintenance",
                format!(
                    "Metrilark will stop event ingestion for planned maintenance on {day} between 01:00 and 05:00 UTC, for at most 60 minutes. Events sent while ingestion is stopped are not collected. The Metrilark status page shows when the maintenance starts and ends."
                ),
            )
        }
        "sdk.deprecation" => (
            "Metrilark SDK version reaching end of support",
            sdk_text(context),
        ),
        _ => return None,
    };
    Some((subject, format!("{text}\n\n{origin}")))
}

fn sdk_text(context: &Context) -> String {
    let organization = quoted_name(context);
    let versions: String = context
        .sdk_versions
        .iter()
        .map(|item| {
            format!(
                "\n- {} {}: support ends {}",
                item.sdk,
                item.version,
                item.support_ends_at.format("%Y-%m-%d")
            )
        })
        .collect();
    format!(
        "Projects of {organization} on Metrilark sent events in the last 30 days with an SDK version whose support ends soon:\n{versions}\n\nUpdate the SDK before that date. After it the version gets no fixes; the events it sends are still accepted. The diagnostics screen of each project shows the SDK versions it sends."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn the_window_is_the_first_one_am_utc_at_least_72_hours_later() {
        for (announced, window) in [
            ("2027-01-10T00:30:00Z", "2027-01-13T01:00:00Z"),
            ("2027-01-10T01:00:00Z", "2027-01-13T01:00:00Z"),
            ("2027-01-10T01:00:00.001Z", "2027-01-14T01:00:00Z"),
            ("2027-01-10T23:59:59Z", "2027-01-14T01:00:00Z"),
            ("2027-02-25T12:00:00Z", "2027-03-01T01:00:00Z"),
        ] {
            assert_eq!(maintenance_window_start(at(announced)), at(window));
        }
    }

    #[test]
    fn service_letters_name_dates_and_versions_and_link_only_the_dashboard() {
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
        let mut context = Context::at(at("2027-01-10T09:00:00Z"), Some("Acme".into()));
        let (_, maintenance) =
            service_text(&config, "maintenance.planned", &context).expect("maintenance");
        assert!(maintenance.contains("on 2027-01-14 between 01:00 and 05:00 UTC"));
        assert!(
            !maintenance.contains("Acme"),
            "one letter for every organization"
        );
        context.sdk_versions = vec![
            SdkEndOfSupport {
                sdk: "browser".into(),
                version: "1.2.3".into(),
                support_ends_at: at("2027-07-01T00:00:00Z"),
            },
            SdkEndOfSupport {
                sdk: "node".into(),
                version: "0.9.0".into(),
                support_ends_at: at("2027-04-01T00:00:00Z"),
            },
        ];
        let (_, sdk) = service_text(&config, "sdk.deprecation", &context).expect("sdk");
        assert!(sdk.contains("the organization \"Acme\" (name set by a user)"));
        assert!(sdk.contains("- browser 1.2.3: support ends 2027-07-01"));
        assert!(sdk.contains("- node 0.9.0: support ends 2027-04-01"));
        for text in [maintenance, sdk] {
            assert!(text.ends_with("\n\nhttps://dashboard.example.test"));
            assert_eq!(text.matches("https://").count(), 1);
        }
        assert!(service_text(&config, "sdk.removed", &context).is_none());
    }
}
