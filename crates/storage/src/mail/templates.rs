use super::{MAIL_KINDS, MailConfig};
use crate::auth::AuthError;
use chrono::{DateTime, Utc};
use metrilark_identity::{ExposeSecret, RawToken};

/// Anti-phishing (ADR-0003 п. 8): a user-chosen organization name is quoted,
/// cut to 60 characters and marked as set by a user.
const ORGANIZATION_NAME_CHARS: usize = 60;

// Token landing pages: ADR-0003 §9 and the frontend routes are checked below.
const CONFIRM_EMAIL_PATH: &str = "/confirm-email";
const RECOVER_PATH: &str = "/recover";
const CONFIRM_EMAIL_CHANGE_PATH: &str = "/confirm-email-change";
const INVITE_PATH: &str = "/invite";
/// The page that asks for a recovery letter; it takes no token.
const RECOVERY_REQUEST_PATH: &str = "/recovery";
/// Google does not vouch for this address (ADR-0014), so an attempt to sign in
/// with it ends in the same letter as a registration.
const GOOGLE_HINT: &str = " If you were signing in with Google: sign in with your password first, then connect Google in the Account section.";

/// Per-row facts a fixed template may show: never free text from the actor.
#[derive(Debug, Clone)]
pub(super) struct Context {
    pub organization_name: Option<String>,
    pub project_name: Option<String>,
    /// When the change happened: the outbox row is written in its transaction.
    pub at: DateTime<Utc>,
    /// Invitation letters only: the inviter's current address (none for a
    /// deleted or held inviter) and the offered role.
    pub inviter: Option<String>,
    pub role: Option<String>,
    /// `sdk.deprecation` only: the versions still sent, read at send time.
    pub sdk_versions: Vec<super::service_templates::SdkEndOfSupport>,
}
impl Context {
    pub fn at(at: DateTime<Utc>, organization_name: Option<String>) -> Self {
        Self {
            organization_name,
            project_name: None,
            at,
            inviter: None,
            role: None,
            sdk_versions: Vec::new(),
        }
    }
}

pub(super) fn render(
    config: &MailConfig,
    kind: &str,
    recipient: &str,
    token: Option<&RawToken>,
    context: &Context,
) -> Result<Vec<u8>, AuthError> {
    if !MAIL_KINDS.contains(&kind) {
        return Err(AuthError::InvalidInput);
    }
    if let Some(text) = membership_text(kind, context) {
        return message(
            config,
            recipient,
            "Your Metrilark organization access changed",
            text,
        );
    }
    if let Some(text) = deletion_text(config, kind, context) {
        let subject = if kind.starts_with("project.") {
            "Metrilark project deletion"
        } else {
            "Metrilark organization deletion"
        };
        return message(config, recipient, subject, text);
    }
    if let Some((subject, text)) =
        super::auto_deletion_templates::auto_deletion_text(config, kind, context)
    {
        return message(config, recipient, subject, text);
    }
    if let Some((subject, text)) = super::deleted_templates::deleted_text(config, kind, context) {
        return message(config, recipient, subject, text);
    }
    if let Some((subject, text)) = super::quota_templates::quota_text(config, kind, context) {
        return message(config, recipient, subject, text);
    }
    if let Some((subject, text)) = super::service_templates::service_text(config, kind, context) {
        return message(config, recipient, subject, text);
    }
    if let Some((subject, text)) = super::restore_templates::restore_text(config, kind, context) {
        return message(config, recipient, subject, text);
    }
    if let Some((subject, text)) = registry_text(config, kind, context) {
        return message(config, recipient, subject, text);
    }
    if kind == "organization.owner_assigned" {
        let body = owner_assigned_text(context);
        return message(
            config,
            recipient,
            "Metrilark organization owner assigned",
            body,
        );
    }
    if kind == "invitation" {
        let body = invitation_text(config, token, context)?;
        return message(config, recipient, INVITATION_SUBJECT, body);
    }
    let (subject, text, path) = match kind {
        "registration" => (
            "Confirm your Metrilark email",
            "Confirm your email and choose your password.",
            Some(CONFIRM_EMAIL_PATH),
        ),
        "registration.exists" => (
            "Your Metrilark account",
            "You already have an account. Sign in or request password recovery.",
            Some("/login"),
        ),
        "recovery" => (
            "Recover your Metrilark account",
            "Choose a new password using the link below.",
            Some(RECOVER_PATH),
        ),
        "email_change.confirm" => (
            "Confirm your Metrilark email change",
            "Confirm your new email address using the link below.",
            Some(CONFIRM_EMAIL_CHANGE_PATH),
        ),
        "email_change.taken" => (
            "Metrilark email change",
            "This address already belongs to an account. The requested email change was not completed.",
            None,
        ),
        "email_change.notice" => (
            "Your Metrilark email changed",
            "Your account email address was changed. Contact support if you did not do this.",
            None,
        ),
        "password.changed" => (
            "Your Metrilark password changed",
            "Your account password was changed. Request recovery if you did not do this.",
            Some(RECOVER_PATH),
        ),
        "google.linked" => (
            "Google sign-in was connected to your Metrilark account",
            "Your Metrilark account can now be opened with your Google account. If this was not you, recover access with the link below: recovery disconnects Google and signs out every device.",
            Some(RECOVERY_REQUEST_PATH),
        ),
        "google.unlinked" => (
            "Google sign-in was disconnected from your Metrilark account",
            "Your Metrilark account can no longer be opened with your Google account. If this was not you, recover access with the link below.",
            Some(RECOVERY_REQUEST_PATH),
        ),
        "account.deleted" => (
            "Your Metrilark account was deleted",
            "Your Metrilark account was deleted. Organizations you belonged to keep their data; only a new invitation returns access. Backups that still hold your address expire within 35 days.",
            None,
        ),
        "password.disabled" => (
            "Recover your Metrilark password",
            "Your password has been disabled after repeated unsuccessful attempts. Request password recovery.",
            Some(RECOVER_PATH),
        ),
        _ => return Err(AuthError::InvalidInput),
    };
    let mut body = text.to_owned();
    if config.google && matches!(kind, "registration" | "registration.exists") {
        body.push_str(GOOGLE_HINT);
    }
    if let Some(path) = path {
        body.push_str("\n\n");
        body.push_str(&config.origin);
        body.push_str(path);
        if let Some(token) = token {
            body.push_str("#t=");
            body.push_str(token.expose().expose_secret());
        }
    }
    message(config, recipient, subject, body)
}

fn message(
    config: &MailConfig,
    recipient: &str,
    subject: &str,
    body: String,
) -> Result<Vec<u8>, AuthError> {
    let message = lettre::Message::builder()
        .from(config.from.parse().map_err(|_| AuthError::InvalidInput)?)
        .to(recipient.parse().map_err(|_| AuthError::InvalidInput)?)
        .subject(subject)
        .header(lettre::message::header::ContentType::TEXT_PLAIN)
        .body(body)
        .map_err(|_| AuthError::InvalidInput)?;
    Ok(message.formatted())
}

/// Fixed and free of the organization name (ADR-0003 п. 8, anti-phishing).
const INVITATION_SUBJECT: &str = "You are invited to a Metrilark organization";

pub(super) fn quoted_name(context: &Context) -> String {
    match &context.organization_name {
        Some(name) => format!(
            "the organization \"{}\" (name set by a user)",
            name.chars()
                .take(ORGANIZATION_NAME_CHARS)
                .collect::<String>()
        ),
        None => "an organization".to_owned(),
    }
}

/// Registry flag letters (3-04): fixed text, no key or event names (ADR-0005/0006).
fn registry_text(
    config: &MailConfig,
    kind: &str,
    context: &Context,
) -> Option<(&'static str, String)> {
    let organization = quoted_name(context);
    let project = quoted_project(context);
    let origin = &config.origin;
    let (subject, text) = match kind {
        "registry.property_key_auto_denied" => (
            "Metrilark property key limit reached",
            format!(
                "{organization} project {project} on Metrilark reached the live property-key limit. Extra keys are auto-denied: events are still accepted, but those keys stay out of reports until an admin reviews the registry."
            ),
        ),
        "registry.property_key_probable_identifier" => (
            "Metrilark possible personal data in a property key",
            format!(
                "{organization} project {project} on Metrilark saw a property key that looks like a personal identifier (high cardinality or an id-like name). It cannot be used in filters or funnels. Review the property-key registry in the dashboard."
            ),
        ),
        "registry.event_name_probable_identifier" => (
            "Metrilark possible personal data in an event name",
            format!(
                "{organization} project {project} on Metrilark saw an event name that looks like a personal identifier. Review event names in the dashboard and block unsafe ones if needed."
            ),
        ),
        "registry.event_names_over_daily_limit" => (
            "Metrilark too many distinct event names",
            format!(
                "{organization} project {project} on Metrilark recorded more than 500 distinct event names in one day. That usually means dynamic names. Review the event-name registry in the dashboard."
            ),
        ),
        _ => return None,
    };
    // Never embed key or event names — only CP organization/project labels.
    Some((subject, format!("{text}\n\n{origin}")))
}

/// The project a letter is about, quoted, cut and marked like the organization.
pub(super) fn quoted_project(context: &Context) -> String {
    context.project_name.as_ref().map_or_else(
        || "a project".to_owned(),
        |name| {
            format!(
                "the project \"{}\" (name set by a user)",
                name.chars()
                    .take(ORGANIZATION_NAME_CHARS)
                    .collect::<String>()
            )
        },
    )
}

/// A fixed template: the quoted, cut and marked name, the inviter's address
/// next to it, no message from the sender, and one link to the dashboard.
fn invitation_text(
    config: &MailConfig,
    token: Option<&RawToken>,
    context: &Context,
) -> Result<String, AuthError> {
    let token = token.ok_or(AuthError::InvalidInput)?;
    let inviter = context.inviter.as_deref().unwrap_or("A Metrilark user");
    let role = context.role.as_deref().unwrap_or("member");
    Ok(format!(
        "{inviter} invited you to join {} on Metrilark as {role}.\n\nThe link below works for 7 days from the invitation. If you did not expect it, ignore this letter.\n\n{}{}#t={}",
        quoted_name(context),
        config.origin,
        INVITE_PATH,
        token.expose().expose_secret()
    ))
}

/// ADR-0007 п. 3: every owner and admin learns of a requested or cancelled
/// deletion, with the date the window closes. The link is the dashboard root.
fn deletion_text(config: &MailConfig, kind: &str, context: &Context) -> Option<String> {
    let organization = quoted_name(context);
    let when = context.at.format("%Y-%m-%d %H:%M UTC");
    let project = quoted_project(context);
    match kind {
        "project.deletion_scheduled" => {
            let until = (context.at + chrono::Duration::days(7)).format("%Y-%m-%d %H:%M UTC");
            Some(format!(
                "An owner or admin requested the deletion of {project} in {organization} on Metrilark at {when}. Reports, exports and data collection are paused. Any owner or admin can cancel the deletion in the dashboard until {until}. Then data is removed from working systems within 48 hours and encrypted backups within 35 days. Backups are used only for disaster recovery; deletion is reapplied before access reopens. Previously downloaded exports cannot be recalled. The site stops sending events within one minute; events accepted during that minute are removed with the project, or retained if you cancel deletion.\n\n{}",
                config.origin
            ))
        }
        "project.deletion_cancelled" => Some(format!(
            "An owner or admin cancelled the deletion of {project} in {organization} on Metrilark at {when}. Access and data collection are restored.\n\n{}",
            config.origin
        )),
        "organization.deletion_scheduled" => {
            let until = (context.at + chrono::Duration::days(7)).format("%Y-%m-%d %H:%M UTC");
            Some(format!(
                "An owner requested the deletion of {organization} on Metrilark at {when}. Reports, exports and data collection are paused. Any owner can cancel the deletion in the dashboard until {until}; after that the data is deleted.\n\n{}",
                config.origin
            ))
        }
        "organization.deletion_cancelled" => Some(format!(
            "An owner cancelled the deletion of {organization} on Metrilark at {when}. Access and data collection are restored.\n\n{}",
            config.origin
        )),
        _ => None,
    }
}

/// ADR-0003 п. 5 шаг 6: every member learns that the operator gave the
/// organization an owner after a restore left it without one. No link and no
/// name of the new owner: the members see who it is in the dashboard.
fn owner_assigned_text(context: &Context) -> String {
    let organization = quoted_name(context);
    let when = context.at.format("%Y-%m-%d %H:%M UTC");
    format!(
        "Metrilark support assigned an owner to {organization} at {when}: after a service restore the organization had none. The member list in the dashboard shows the new owner.\n\nIf you did not expect this, contact Metrilark support."
    )
}

/// ADR-0003 п. 11: who and when, without a sign-in link. «Who» is the role:
/// only an owner lowers another member's role or removes them.
fn membership_text(kind: &str, context: &Context) -> Option<String> {
    let action = match kind {
        "membership.demoted" => "lowered your role in",
        "membership.removed" => "removed you from",
        _ => return None,
    };
    let organization = quoted_name(context);
    let when = context.at.format("%Y-%m-%d %H:%M UTC");
    Some(format!(
        "An owner {action} {organization} on Metrilark at {when}.\n\nIf you think this is a mistake, contact the owners of that organization."
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_landing_paths_match_adr_and_frontend_routes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let adr = std::fs::read_to_string(root.join("docs/adr/0003-dashboard-auth-sessions.md"))
            .expect("ADR-0003");
        let section = adr
            .split("### 9. ")
            .nth(1)
            .expect("section 9")
            .split("### 10. ")
            .next()
            .expect("section end");
        let paths = [
            CONFIRM_EMAIL_PATH,
            RECOVER_PATH,
            CONFIRM_EMAIL_CHANGE_PATH,
            INVITE_PATH,
        ];
        let mut lists = section
            .lines()
            .filter_map(|line| line.strip_prefix("- **Страницы из писем:** "));
        let list = lists.next().expect("ADR token landing paths");
        assert!(lists.next().is_none(), "one canonical path list in ADR");
        let documented: Vec<_> = list
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|value| value.starts_with('/'))
            .collect();
        assert_eq!(
            documented, paths,
            "ADR paths must match mail constants exactly"
        );
        // Route groups do not contribute to a Next.js URL.
        fn pages(dir: &std::path::Path, route: &str, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("frontend app directory") {
                let entry = entry.expect("route entry");
                let name = entry.file_name().into_string().expect("UTF-8 route");
                if entry.file_type().expect("file type").is_dir() {
                    let next = if name.starts_with('(') && name.ends_with(')') {
                        route.to_owned()
                    } else {
                        format!("{route}/{name}")
                    };
                    pages(&entry.path(), &next, found);
                } else if name == "page.tsx" {
                    found.push(route.to_owned());
                }
            }
        }
        let mut routes = Vec::new();
        pages(&root.join("frontend/src/app"), "", &mut routes);
        for path in paths {
            assert!(
                routes.iter().any(|route| route == path),
                "missing frontend page: {path}"
            );
        }
    }

    #[test]
    fn fixed_templates_keep_tokens_only_in_first_party_fragment() {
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
        let token = RawToken::generate().expect("random token");
        let context = Context::at(Utc::now(), None);
        for (kind, path) in [
            ("registration", CONFIRM_EMAIL_PATH),
            ("recovery", RECOVER_PATH),
            ("email_change.confirm", CONFIRM_EMAIL_CHANGE_PATH),
            ("invitation", INVITE_PATH),
        ] {
            let raw = render(&config, kind, "reader@example.test", Some(&token), &context)
                .expect("template");
            let mail = String::from_utf8(raw).expect("utf8");
            assert!(mail.contains(&format!("{}{path}", config.origin)));
            assert!(mail.contains("#t="));
            assert!(!mail.contains("?t="));
            assert!(!mail.contains("tracking"));
        }
        assert!(render(&config, "arbitrary", "reader@example.test", None, &context).is_err());
    }
    #[test]
    fn letters_mention_google_only_while_it_is_offered() {
        let config = |google| MailConfig {
            host: "localhost".into(),
            port: 25,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env: None,
            credentials: None,
            google,
        };
        let context = Context::at(Utc::now(), None);
        // Long lines are quoted-printable: joined again before the search.
        let text = |raw: Vec<u8>| {
            let mail = String::from_utf8(raw).expect("utf8");
            mail.replace("=\r\n", "")
        };
        for kind in ["registration", "registration.exists"] {
            let letter = |google| {
                let raw = render(&config(google), kind, "reader@example.test", None, &context);
                text(raw.expect("template"))
            };
            assert!(!letter(false).contains("Google"), "{kind}");
            assert!(letter(true).contains("connect Google in the Account section"));
        }
        for kind in ["google.linked", "google.unlinked"] {
            let raw = render(&config(true), kind, "reader@example.test", None, &context);
            let mail = text(raw.expect("template"));
            assert!(mail.contains("recover access"), "{kind}");
            assert!(mail.contains("https://dashboard.example.test/recovery"));
        }
    }

    #[test]
    fn membership_letters_quote_and_cut_the_name_and_carry_no_link() {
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
        let at = DateTime::parse_from_rfc3339("2026-11-13T10:20:00Z").expect("time");
        let context = Context::at(at.with_timezone(&Utc), Some("A".repeat(70) + "TAIL"));
        for kind in ["membership.demoted", "membership.removed"] {
            let text = membership_text(kind, &context).expect("membership kind");
            assert!(text.contains(&format!("\"{}\" (name set by a user)", "A".repeat(60))));
            assert!(!text.contains("TAIL"));
            assert!(text.contains("2026-11-13 10:20 UTC"));
            let raw =
                render(&config, kind, "reader@example.test", None, &context).expect("template");
            assert!(!String::from_utf8(raw).expect("utf8").contains("https://"));
        }
    }
    #[test]
    fn deletion_letters_name_the_window_and_the_account_letter_has_no_link() {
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
        let at = DateTime::parse_from_rfc3339("2026-11-13T10:20:00Z").expect("time");
        let context = Context::at(at.with_timezone(&Utc), Some("Acme".into()));
        let text =
            deletion_text(&config, "organization.deletion_scheduled", &context).expect("text");
        assert!(text.contains("\"Acme\" (name set by a user)"));
        assert!(text.contains("until 2026-11-20 10:20 UTC"));
        let raw = render(
            &config,
            "account.deleted",
            "old@example.test",
            None,
            &context,
        )
        .expect("template");
        assert!(!String::from_utf8(raw).expect("utf8").contains("https://"));
    }
    #[test]
    fn project_deletion_letters_quote_names_and_explain_the_window() {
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
        let at = DateTime::parse_from_rfc3339("2026-11-13T10:20:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut context = Context::at(at, Some("Acme".into()));
        context.project_name = Some("A".repeat(70) + "TAIL");
        for (kind, action) in [
            ("project.deletion_scheduled", "requested"),
            ("project.deletion_cancelled", "cancelled"),
        ] {
            let text = deletion_text(&config, kind, &context).unwrap();
            assert!(text.contains(action));
            assert!(text.contains(&format!("\"{}\" (name set by a user)", "A".repeat(60))));
            assert!(!text.contains("TAIL"));
            assert!(text.contains("2026-11-13 10:20 UTC"));
            let raw = String::from_utf8(
                render(&config, kind, "reader@example.test", None, &context).unwrap(),
            )
            .unwrap();
            assert!(raw.contains("Subject: Metrilark project deletion"));
            if kind.ends_with("scheduled") {
                for expected in [
                    "2026-11-20 10:20 UTC",
                    "48 hours",
                    "35 days",
                    "disaster recovery",
                    "one minute",
                    "downloaded exports",
                ] {
                    assert!(text.contains(expected));
                }
            } else {
                assert!(text.contains("restored"));
            }
        }
    }
    #[test]
    fn owner_assigned_letter_quotes_the_name_and_carries_no_link() {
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
        let at = DateTime::parse_from_rfc3339("2026-11-13T10:20:00Z").expect("time");
        let context = Context::at(at.with_timezone(&Utc), Some("A".repeat(70) + "TAIL"));
        let text = owner_assigned_text(&context);
        assert!(text.contains(&format!("\"{}\" (name set by a user)", "A".repeat(60))));
        assert!(!text.contains("TAIL"));
        assert!(text.contains("2026-11-13 10:20 UTC"));
        let raw = render(
            &config,
            "organization.owner_assigned",
            "member@example.test",
            None,
            &context,
        )
        .expect("template");
        assert!(!String::from_utf8(raw).expect("utf8").contains("https://"));
    }
    #[test]
    fn invitation_letter_quotes_the_name_and_names_the_inviter() {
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
        let token = RawToken::generate().expect("token");
        let mut context = Context::at(Utc::now(), Some("Pay now at evil.test ".repeat(5)));
        context.inviter = Some("owner@example.test".into());
        context.role = Some("admin".into());
        let raw = render(
            &config,
            "invitation",
            "guest@example.test",
            Some(&token),
            &context,
        )
        .expect("template");
        let mail = String::from_utf8(raw).expect("utf8");
        assert!(mail.contains(&format!("Subject: {INVITATION_SUBJECT}")));
        assert!(
            !INVITATION_SUBJECT.contains("Pay"),
            "no name in the subject"
        );
        let body = invitation_text(&config, Some(&token), &context).expect("body");
        let name: String = "Pay now at evil.test ".repeat(5).chars().take(60).collect();
        assert!(body.contains(&format!("\"{name}\" (name set by a user)")));
        assert!(body.starts_with("owner@example.test invited you"));
        assert!(body.contains(" as admin."));
        let link = format!(
            "https://dashboard.example.test/invite#t={}",
            token.expose().expose_secret()
        );
        assert!(body.ends_with(&link));
        assert!(
            render(&config, "invitation", "guest@example.test", None, &context).is_err(),
            "an invitation letter without a token is never sent"
        );
    }

    #[test]
    fn registry_flag_letters_name_no_keys_or_events() {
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
        let mut context = Context::at(Utc::now(), Some("Acme".into()));
        context.project_name = Some("Shop".into());
        for kind in [
            "registry.property_key_auto_denied",
            "registry.property_key_probable_identifier",
            "registry.event_name_probable_identifier",
            "registry.event_names_over_daily_limit",
        ] {
            let raw = render(&config, kind, "owner@example.test", None, &context).expect(kind);
            let mail = String::from_utf8(raw).expect("utf8");
            assert!(mail.contains("Acme"), "{kind}");
            assert!(mail.contains("Shop"), "{kind}");
            assert!(mail.contains("https://dashboard.example.test"), "{kind}");
            for forbidden in [
                "session_hash",
                "user_id",
                "pageview",
                "prop:",
                "event_name=",
            ] {
                assert!(
                    !mail.contains(forbidden),
                    "{kind} must not mention {forbidden}"
                );
            }
        }
    }
}
