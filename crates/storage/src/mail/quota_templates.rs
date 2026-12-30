//! Quota and anomaly letters (ADR-0004 п. 11). Fixed text with the quoted
//! organization and project names and the dashboard root: only names and
//! dates from the control plane, nothing from the mirror rows.
use super::MailConfig;
use super::templates::{Context, quoted_name, quoted_project};

/// Subject and body of a quota kind, or None for any other kind.
pub(super) fn quota_text(
    config: &MailConfig,
    kind: &str,
    context: &Context,
) -> Option<(&'static str, String)> {
    let organization = quoted_name(context);
    let origin = &config.origin;
    let (subject, text) = match kind {
        "quota.reached_80" => (
            "Metrilark quota: 80% used",
            format!(
                "{organization} on Metrilark has used 80% of the events included in its plan, plus the credits of this window, for the current quota window. Data collection continues. The usage screen of the dashboard shows the counts and the stop point."
            ),
        ),
        "quota.reached_100" => (
            "Metrilark quota: 100% used",
            format!(
                "{organization} on Metrilark has used all events included in its plan and the credits of this window for the current quota window. Data collection continues without extra charge up to the stop point of the plan; after it new production events are refused until the next window or an upgrade."
            ),
        ),
        "quota.stopped" => (
            "Metrilark data collection stopped",
            format!(
                "{organization} on Metrilark reached the stop point of its plan for the current quota window. New production events are refused until the next window begins or the plan is upgraded. Reports keep working."
            ),
        ),
        "quota.trial_stopped" => (
            "Metrilark trial data collection stopped",
            format!(
                "{organization} on Metrilark has used all events included in its trial. New production events are refused; subscribe to a plan to continue. Reports keep working."
            ),
        ),
        "quota.anomaly" => {
            let when = context.at.format("%Y-%m-%d %H:%M UTC");
            (
                "Unusual traffic in a Metrilark project",
                format!(
                    "Metrilark noticed unusual traffic in {} of {organization} (reported at {when}): far more billable events, or a far larger share of bots, than in the same hour of the previous days. Billable events count toward the quota. The dashboard shows the traffic of each project.",
                    quoted_project(context)
                ),
            )
        }
        "quota.upgrade_suggest" => (
            "Metrilark: consider a larger plan",
            format!(
                "{organization} on Metrilark used more than the events included in its plan in each of its last two quota windows on that plan. A larger plan includes more events and moves the stop point further, so data collection is less likely to stop before a window ends. The usage screen of the dashboard shows the counts."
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

    #[test]
    fn quota_letters_quote_names_and_link_only_the_dashboard() {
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
        let mut context = Context::at(at, Some("A".repeat(70) + "TAIL"));
        context.project_name = Some("Shop".into());
        for kind in [
            "quota.reached_80",
            "quota.reached_100",
            "quota.stopped",
            "quota.trial_stopped",
            "quota.anomaly",
            "quota.upgrade_suggest",
        ] {
            let (_, text) = quota_text(&config, kind, &context).expect("quota kind");
            assert!(text.contains(&format!("\"{}\" (name set by a user)", "A".repeat(60))));
            assert!(!text.contains("TAIL"));
            assert!(text.ends_with("\n\nhttps://dashboard.example.test"));
            assert_eq!(text.matches("https://").count(), 1);
        }
        let (_, hundred) = quota_text(&config, "quota.reached_100", &context).expect("100");
        assert!(
            hundred.contains("all events included in its plan and the credits of this window"),
            "the 100 % point includes window credits (owner's decision 2026-12-02)"
        );
        let (_, anomaly) = quota_text(&config, "quota.anomaly", &context).expect("anomaly");
        assert!(anomaly.contains("the project \"Shop\" (name set by a user)"));
        assert!(anomaly.contains("2026-12-02 10:20 UTC"));
        assert!(quota_text(&config, "quota.staging_stopped", &context).is_none());
    }
}
