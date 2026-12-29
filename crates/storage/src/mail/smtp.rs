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
    Transient(Option<i16>),
    Rejected {
        code: Option<i16>,
        suppress: bool,
    },
    /// Permanent failure on our side of the conversation: the letter itself is fine.
    SenderRejected,
}
#[derive(Clone, Copy)]
enum Stage {
    Connect,
    Mail,
    Rcpt,
    Data,
}
pub(super) async fn send(config: &MailConfig, recipient: &str, body: &[u8]) -> Outcome {
    match tokio::time::timeout(Duration::from_secs(10), send_inner(config, recipient, body)).await {
        Ok(result) => result,
        Err(_) => Outcome::Transient(None),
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
        return Outcome::SenderRejected;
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
        Err(error) => return classify(&error, Stage::Connect),
    };
    if config.starttls {
        let tls = match TlsParameters::new(config.host.clone()) {
            Ok(t) => t,
            Err(_) => return Outcome::SenderRejected,
        };
        if let Err(error) = connection.starttls(tls, &hello).await {
            return classify(&error, Stage::Connect);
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
            return classify(&error, Stage::Connect);
        }
    }
    let sender = match config.from.parse::<lettre::message::Mailbox>() {
        Ok(s) => s.email,
        Err(_) => return Outcome::SenderRejected,
    };
    let recipient = match recipient.parse() {
        Ok(r) => r,
        Err(_) => {
            return Outcome::Rejected {
                code: None,
                suppress: false,
            };
        }
    };
    if let Err(error) = connection.command(Mail::new(Some(sender), vec![])).await {
        return classify(&error, Stage::Mail);
    }
    if let Err(error) = connection.command(Rcpt::new(recipient, vec![])).await {
        return classify(&error, Stage::Rcpt);
    }
    if let Err(error) = connection.command(Data).await {
        return classify(&error, Stage::Data);
    }
    match connection.message(body).await {
        Ok(_) => Outcome::Sent,
        Err(error) => classify(&error, Stage::Data),
    }
}
fn classify(error: &lettre::transport::smtp::Error, stage: Stage) -> Outcome {
    let code = error.status().map(|code| u16::from(code) as i16);
    // Before MAIL FROM, a TLS failure or a client-side refusal (no STARTTLS, no
    // compatible AUTH mechanism) is our configuration, not a passing outage.
    if matches!(stage, Stage::Connect) && (error.is_tls() || error.is_client()) {
        return Outcome::SenderRejected;
    }
    if !error.is_permanent() {
        return Outcome::Transient(code);
    }
    if matches!(stage, Stage::Connect | Stage::Mail) {
        return Outcome::SenderRejected;
    }
    // The bounded SMTP response is inspected only in memory and immediately dropped.
    // Never format the error into telemetry or a user-facing error.
    let suppress = matches!(stage, Stage::Rcpt)
        && error.source().is_some_and(|source| {
            let text = source.to_string();
            matches!(
                text.split_whitespace().next(),
                Some("5.1.1" | "5.1.10" | "5.2.1")
            )
        });
    Outcome::Rejected { code, suppress }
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
                Outcome::SenderRejected,
                "{env:?} {host}"
            );
        }
        let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(accepted.is_err(), "a refused configuration never connects");
    }
    #[tokio::test]
    async fn explicit_rcpt_and_data_stages_classify_exact_enhanced_codes() {
        for (rcpt, data, suppress) in [
            ("550 5.1.1 missing\r\n", "250 accepted\r\n", true),
            ("550 5.1.10 null MX\r\n", "250 accepted\r\n", true),
            ("550 5.2.1 disabled\r\n", "250 accepted\r\n", true),
            ("550 recipient rejected\r\n", "250 accepted\r\n", false),
            ("550 5.7.1 policy\r\n", "250 accepted\r\n", false),
            (
                "250 recipient accepted\r\n",
                "550 5.1.1 content rejected\r\n",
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
                    code: Some(550),
                    suppress
                }
            );
            tokio::time::timeout(Duration::from_secs(2), server)
                .await
                .expect("bounded SMTP fixture")
                .expect("server");
        }
    }
}
