//! The HTTP client behind every S3 client of this crate.
//!
//! The SDK builds the whole TLS stack, native root certificates included,
//! when a client is configured, even if the endpoint is plain http. If that
//! read fails, debug and test builds panic (a `debug_assert!`); a release
//! build caches an empty trust store for the life of the process and only
//! logs a warning, so every TLS call then fails certificate verification
//! until restart. A plain http loopback endpoint never starts TLS, so it gets
//! a connector without TLS; every other endpoint keeps the Rustls connector
//! as before.
use aws_sdk_s3::config::SharedHttpClient;
use aws_smithy_http_client::tls;
use metrilark_core::deploy::is_loopback_host;

pub(crate) fn http_client(endpoint: &str) -> SharedHttpClient {
    // Unit tests of this crate construct clients for endpoints they never
    // call (https names that only exercise validation); they need no TLS.
    if cfg!(test) || is_plain_loopback(endpoint) {
        return aws_smithy_http_client::Builder::new().build_http();
    }
    aws_smithy_http_client::Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https()
}

/// `http://` plus a loopback host (literal address or `localhost`). Anything
/// unusual, such as credentials in the URL, is not plain loopback and keeps
/// the TLS connector; the callers' own rules decide whether it is accepted.
fn is_plain_loopback(endpoint: &str) -> bool {
    let Some(rest) = endpoint.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(inner) => match inner.split_once(']') {
            Some((ip, tail)) => (format!("[{ip}]"), tail.strip_prefix(':').unwrap_or(tail)),
            None => return false,
        },
        None => {
            let (name, port) = authority.split_once(':').unwrap_or((authority, ""));
            (name.to_owned(), port)
        }
    };
    (port.is_empty() || is_port(port)) && is_loopback_host(&host)
}

fn is_port(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::is_plain_loopback;

    /// Only a plain http loopback endpoint skips the TLS connector.
    #[test]
    fn only_plain_http_loopback_skips_tls() {
        for endpoint in [
            "http://127.0.0.1:3900",
            "http://127.0.0.1",
            "http://localhost:9000/",
            "http://LOCALHOST:9000/bucket",
            "http://[::1]:3900",
            "http://[::1]/x",
        ] {
            assert!(is_plain_loopback(endpoint), "{endpoint}");
        }
        for endpoint in [
            "https://127.0.0.1:3900",
            "http://s3.example.com",
            "http://127.0.0.1.example.com:3900",
            "http://user:pass@127.0.0.1:3900",
            "http://127.0.0.1@s3.example.com",
            "http://127.0.0.1:port",
            "http://10.0.0.1:3900",
            "http://[::2]:3900",
            "http://",
            "127.0.0.1:3900",
            "",
        ] {
            assert!(!is_plain_loopback(endpoint), "{endpoint}");
        }
    }
}
