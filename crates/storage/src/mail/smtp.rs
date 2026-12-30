//! Low-level lettre commands preserve the SMTP stage of a negative response.
use super::MailConfig;
use lettre::transport::smtp::{
    authentication::{Credentials, Mechanism},
    client::{AsyncSmtpConnection, TlsParameters},
    commands::{Data, Mail, Rcpt},
    extension::ClientId,
};
use metrilark_identity::ExposeSecret;
use std::error::Error;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Sent,
    Transient(SmtpFailure),
    Rejected {
        failure: SmtpFailure,
        suppress: bool,
    },
    /// Permanent failure on our side of the conversation: the letter itself is fine.
    SenderRejected(SmtpFailure),
}
/// The step of a delivery attempt that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpStage {
    /// Refused before any connection: our own settings.
    Config,
    /// TCP connection, greeting or first EHLO.
    Connect,
    /// STARTTLS and certificate check.
    Tls,
    Auth,
    Mail,
    Rcpt,
    Data,
    /// The bound on the whole attempt ran out.
    Timeout,
}
impl SmtpStage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::Auth => "auth",
            Self::Mail => "mail",
            Self::Rcpt => "rcpt",
            Self::Data => "data",
            Self::Timeout => "timeout",
        }
    }
}
/// All that telemetry may learn about a failed attempt. It never carries the
/// error or reply text: both can hold addresses and credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmtpFailure {
    pub stage: SmtpStage,
    /// The SMTP reply code, when the server replied.
    pub code: Option<i16>,
}
impl SmtpFailure {
    const fn without_reply(stage: SmtpStage) -> Self {
        Self { stage, code: None }
    }
}
pub(super) async fn send(config: &MailConfig, recipient: &str, body: &[u8]) -> Outcome {
    match tokio::time::timeout(Duration::from_secs(10), send_inner(config, recipient, body)).await {
        Ok(result) => result,
        Err(_) => Outcome::Transient(SmtpFailure::without_reply(SmtpStage::Timeout)),
    }
}
/// Credentials never cross the network in plain text. Without STARTTLS they
/// go only to a loopback relay in an environment that allows it (4-14, D-3:
/// the stand's Mailpit). Decided before connecting, so a refused
/// configuration never opens a connection.
fn plain_auth_refused(config: &MailConfig) -> bool {
    config.credentials.is_some()
        && !config.starttls
        && !metrilark_core::deploy::plain_loopback_allowed(config.env, &config.host)
}
async fn send_inner(config: &MailConfig, recipient: &str, body: &[u8]) -> Outcome {
    if plain_auth_refused(config) {
        return sender_rejected(SmtpStage::Config);
    }
    let hello = ClientId::Domain("metrilark".into());
    let mut connection = match AsyncSmtpConnection::connect_tokio1(
        (config.host.as_str(), config.port),
        Some(Duration::from_secs(5)),
        &hello,
        None,
        None,
    )
    .await
    {
        Ok(c) => c,
        Err(error) => return classify(&error, SmtpStage::Connect),
    };
    if config.starttls {
        let tls = match TlsParameters::new(config.host.clone()) {
            Ok(t) => t,
            Err(_) => return sender_rejected(SmtpStage::Tls),
        };
        if let Err(error) = connection.starttls(tls, &hello).await {
            return classify(&error, SmtpStage::Tls);
        }
    }
    if let Some((username, password)) = &config.credentials {
        let credentials = Credentials::new(
            username.expose_secret().to_owned(),
            password.expose_secret().to_owned(),
        );
        if let Err(error) = connection
            .auth(&[Mechanism::Plain, Mechanism::Login], &credentials)
            .await
        {
            return classify(&error, SmtpStage::Auth);
        }
    }
    let sender = match config.from.parse::<lettre::message::Mailbox>() {
        Ok(s) => s.email,
        Err(_) => return sender_rejected(SmtpStage::Config),
    };
    let recipient = match recipient.parse() {
        Ok(r) => r,
        Err(_) => {
            return Outcome::Rejected {
                failure: SmtpFailure::without_reply(SmtpStage::Rcpt),
                suppress: false,
            };
        }
    };
    if let Err(error) = connection.command(Mail::new(Some(sender), vec![])).await {
        return classify(&error, SmtpStage::Mail);
    }
    if let Err(error) = connection.command(Rcpt::new(recipient, vec![])).await {
        return classify(&error, SmtpStage::Rcpt);
    }
    if let Err(error) = connection.command(Data).await {
        return classify(&error, SmtpStage::Data);
    }
    match connection.message(body).await {
        Ok(_) => Outcome::Sent,
        Err(error) => classify(&error, SmtpStage::Data),
    }
}
fn sender_rejected(stage: SmtpStage) -> Outcome {
    Outcome::SenderRejected(SmtpFailure::without_reply(stage))
}
fn classify(error: &lettre::transport::smtp::Error, stage: SmtpStage) -> Outcome {
    let failure = SmtpFailure {
        stage,
        code: error.status().map(|code| u16::from(code) as i16),
    };
    let before_mail = matches!(stage, SmtpStage::Connect | SmtpStage::Tls | SmtpStage::Auth);
    // Before MAIL FROM, a TLS failure or a client-side refusal (no STARTTLS, no
    // compatible AUTH mechanism) is our configuration, not a passing outage.
    if before_mail && (error.is_tls() || error.is_client()) {
        return Outcome::SenderRejected(failure);
    }
    if !error.is_permanent() {
        return Outcome::Transient(failure);
    }
    if before_mail || stage == SmtpStage::Mail {
        return Outcome::SenderRejected(failure);
    }
    // The bounded SMTP response is inspected only in memory and immediately dropped.
    // Never format the error into telemetry or a user-facing error.
    let suppress = stage == SmtpStage::Rcpt
        && error.source().is_some_and(|source| {
            let text = source.to_string();
            matches!(
                text.split_whitespace().next(),
                Some("5.1.1" | "5.1.10" | "5.2.1")
            )
        });
    Outcome::Rejected { failure, suppress }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrilark_core::deploy::DeployEnv;
    use metrilark_identity::SecretString;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    /// Serves one SMTP conversation; the handle yields the commands received.
    async fn fixture(
        rcpt: &'static str,
        data: &'static str,
    ) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("SMTP listener");
        let port = listener.local_addr().expect("address").port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut io = BufReader::new(stream);
            let mut commands = Vec::new();
            io.get_mut()
                .write_all(b"220 fixture ESMTP\r\n")
                .await
                .expect("greeting");
            loop {
                let mut line = String::new();
                if io.read_line(&mut line).await.expect("command") == 0 {
                    break;
                }
                commands.push(line.clone());
                let reply = if line.starts_with("EHLO") {
                    "250-fixture\r\n250-AUTH PLAIN LOGIN\r\n250 SIZE 100000\r\n"
                } else if line.starts_with("AUTH PLAIN ") {
                    "235 2.7.0 accepted\r\n"
                } else if line.starts_with("MAIL FROM") {
                    "250 2.1.0 accepted\r\n"
                } else if line.starts_with("RCPT TO") {
                    rcpt
                } else if line == "DATA\r\n" {
                    io.get_mut()
                        .write_all(b"354 send data\r\n")
                        .await
                        .expect("DATA");
                    loop {
                        let mut body = String::new();
                        io.read_line(&mut body).await.expect("body");
                        if body == ".\r\n" {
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
            commands
        });
        (port, server)
    }
    fn config(host: &str, port: u16, env: Option<DeployEnv>, user: Option<&str>) -> MailConfig {
        MailConfig {
            host: host.into(),
            port,
            from: "robot@example.test".into(),
            origin: "https://dashboard.example.test".into(),
            starttls: false,
            env,
            credentials: user.map(|user| {
                (
                    SecretString::from(user.to_owned()),
                    SecretString::from("fixture-password".to_owned()),
                )
            }),
            google: false,
        }
    }
    const LETTER: &[u8] = b"Subject: fixture\r\n\r\nfixture\r\n";
    /// D-3 (4-14): the stand's Mailpit takes AUTH in plain text on loopback.
    #[tokio::test]
    async fn plain_auth_reaches_a_loopback_relay_where_the_environment_allows_it() {
        for env in [
            DeployEnv::StagingLocal,
            DeployEnv::Test,
            DeployEnv::Development,
        ] {
            let (port, server) = fixture("250 recipient accepted\r\n", "250 accepted\r\n").await;
            let config = config("127.0.0.1", port, Some(env), Some("stand-user"));
            assert_eq!(
                send(&config, "reader@example.test", LETTER).await,
                Outcome::Sent,
                "{env:?}"
            );
            let commands = tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .expect("bounded SMTP fixture")
                .expect("server");
            let auth = commands.iter().position(|c| c.starts_with("AUTH PLAIN "));
            let mail = commands.iter().position(|c| c.starts_with("MAIL FROM"));
            assert!(auth.is_some() && auth < mail, "{env:?}: {commands:?}");
        }
    }
    /// Staging and production never send credentials without STARTTLS, not
    /// even to loopback, and staging-local never off loopback. The refusal
    /// comes before any connection.
    #[tokio::test]
    async fn plain_auth_is_refused_before_connecting_everywhere_else() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("SMTP listener");
        let port = listener.local_addr().expect("address").port();
        for (env, host) in [
            (Some(DeployEnv::Staging), "127.0.0.1"),
            (Some(DeployEnv::Production), "127.0.0.1"),
            (Some(DeployEnv::Production), "localhost"),
            (None, "127.0.0.1"),
            (Some(DeployEnv::StagingLocal), "smtp.example.test"),
            (Some(DeployEnv::StagingLocal), "10.0.0.1"),
            (Some(DeployEnv::Test), "smtp.example.test"),
        ] {
            let config = config(host, port, env, Some("stand-user"));
            assert_eq!(
                send(&config, "reader@example.test", LETTER).await,
                sender_rejected(SmtpStage::Config),
                "{env:?} {host}"
            );
        }
        let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(accepted.is_err(), "a refused configuration never connects");
    }
    #[tokio::test]
    async fn explicit_rcpt_and_data_stages_classify_exact_enhanced_codes() {
        use SmtpStage::{Data, Rcpt};
        for (rcpt, data, stage, suppress) in [
            ("550 5.1.1 missing\r\n", "250 accepted\r\n", Rcpt, true),
            ("550 5.1.10 null MX\r\n", "250 accepted\r\n", Rcpt, true),
            ("550 5.2.1 disabled\r\n", "250 accepted\r\n", Rcpt, true),
            (
                "550 recipient rejected\r\n",
                "250 accepted\r\n",
                Rcpt,
                false,
            ),
            ("550 5.7.1 policy\r\n", "250 accepted\r\n", Rcpt, false),
            (
                "250 recipient accepted\r\n",
                "550 5.1.1 content rejected\r\n",
                Data,
                false,
            ),
        ] {
            let (port, server) = fixture(rcpt, data).await;
            let config = MailConfig {
                host: "127.0.0.1".into(),
                port,
                from: "robot@example.test".into(),
                origin: "https://dashboard.example.test".into(),
                starttls: false,
                env: None,
                credentials: None,
                google: false,
            };
            assert_eq!(
                send(
                    &config,
                    "reader@example.test",
                    b"Subject: fixture\r\n\r\nfixture\r\n"
                )
                .await,
                Outcome::Rejected {
                    failure: SmtpFailure {
                        stage,
                        code: Some(550)
                    },
                    suppress
                }
            );
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .expect("bounded SMTP fixture")
                .expect("server");
        }
    }
    /// Answers each command with the next reply, the greeting first, then
    /// closes the connection.
    async fn scripted(replies: &'static [&'static str]) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("SMTP listener");
        let port = listener.local_addr().expect("address").port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut io = BufReader::new(stream);
            for (index, reply) in replies.iter().enumerate() {
                if index > 0 {
                    let mut line = String::new();
                    io.read_line(&mut line).await.expect("command");
                }
                io.get_mut()
                    .write_all(reply.as_bytes())
                    .await
                    .expect("reply");
            }
        });
        port
    }
    const GREETING: &str = "220 fixture ESMTP\r\n";
    const EHLO: &str = "250-fixture\r\n250 AUTH PLAIN LOGIN\r\n";
    fn failure(stage: SmtpStage, code: Option<i16>) -> SmtpFailure {
        SmtpFailure { stage, code }
    }
    async fn outcome(replies: &'static [&'static str], starttls: bool) -> Outcome {
        let port = scripted(replies).await;
        let user = (!starttls).then_some("stand-user");
        let mut config = config("127.0.0.1", port, Some(DeployEnv::Test), user);
        config.starttls = starttls;
        send(&config, "reader@example.test", LETTER).await
    }
    #[tokio::test]
    async fn each_stage_before_the_letter_is_told_apart() {
        use SmtpStage::{Auth, Connect, Mail, Tls};
        assert_eq!(
            outcome(&["421 busy\r\n"], false).await,
            Outcome::Transient(failure(Connect, Some(421)))
        );
        assert_eq!(
            outcome(&["554 no service\r\n"], false).await,
            Outcome::SenderRejected(failure(Connect, Some(554)))
        );
        // STARTTLS is not offered, then offered and refused for now.
        assert_eq!(
            outcome(&[GREETING, "250 fixture\r\n"], true).await,
            Outcome::SenderRejected(failure(Tls, None))
        );
        assert_eq!(
            outcome(
                &[GREETING, "250-fixture\r\n250 STARTTLS\r\n", "454 later\r\n"],
                true
            )
            .await,
            Outcome::Transient(failure(Tls, Some(454)))
        );
        assert_eq!(
            outcome(&[GREETING, EHLO, "535 5.7.8 refused\r\n"], false).await,
            Outcome::SenderRejected(failure(Auth, Some(535)))
        );
        assert_eq!(
            outcome(
                &[GREETING, EHLO, "235 accepted\r\n", "550 5.7.1 sender\r\n"],
                false
            )
            .await,
            Outcome::SenderRejected(failure(Mail, Some(550)))
        );
        assert_eq!(
            outcome(
                &[GREETING, EHLO, "235 accepted\r\n", "451 later\r\n"],
                false
            )
            .await,
            Outcome::Transient(failure(Mail, Some(451)))
        );
    }
    #[tokio::test]
    async fn a_closed_port_fails_at_connect_without_a_reply_code() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("SMTP listener");
        let port = listener.local_addr().expect("address").port();
        drop(listener);
        let config = config("127.0.0.1", port, None, None);
        assert_eq!(
            send(&config, "reader@example.test", LETTER).await,
            Outcome::Transient(failure(SmtpStage::Connect, None))
        );
    }
}
