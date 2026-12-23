//! Secrets given either inline or as a path to a file (`*_FILE`, ADR-0009).

use std::fs;
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use thiserror::Error;

/// Why a secret could not be resolved. Never carries the secret value.
#[derive(Debug, Error)]
pub enum SecretError {
    #[error("{field}: set either `{field}` or `{field}_file`, not both")]
    Ambiguous { field: String },
    #[error("{field}: missing, set `{field}_file` (or `{field}` for local development)")]
    Missing { field: String },
    #[error("{field}_file: cannot read {path}: {source}")]
    Unreadable {
        field: String,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{field}_file: {path} is empty")]
    Empty { field: String, path: PathBuf },
}

/// Picks the secret from exactly one of the two sources.
///
/// `field` is the dotted config path used in error messages, for example
/// `control_db.password`. A trailing newline in the file is dropped because
/// most tools that write secret files add one. An empty value counts as not
/// set: `.env.example` ships `KEY=` lines, and an unfilled one must stop the
/// process rather than try an empty password.
pub fn resolve(
    field: &str,
    inline: Option<&SecretString>,
    file: Option<&Path>,
) -> Result<SecretString, SecretError> {
    match (given_secret(inline), given_path(file)) {
        (Some(_), Some(_)) => Err(SecretError::Ambiguous {
            field: field.to_owned(),
        }),
        (Some(value), None) => Ok(value.clone()),
        (None, Some(path)) => read_file(field, path),
        (None, None) => Err(SecretError::Missing {
            field: field.to_owned(),
        }),
    }
}

/// The inline value, unless it is empty or whitespace.
pub fn given_secret(value: Option<&SecretString>) -> Option<&SecretString> {
    value.filter(|secret| !secret.expose_secret().trim().is_empty())
}

/// The file path, unless it is empty.
pub fn given_path(path: Option<&Path>) -> Option<&Path> {
    path.filter(|path| !path.as_os_str().is_empty())
}

fn read_file(field: &str, path: &Path) -> Result<SecretString, SecretError> {
    let raw = fs::read_to_string(path).map_err(|source| SecretError::Unreadable {
        field: field.to_owned(),
        path: path.to_owned(),
        source,
    })?;
    let value = raw.strip_suffix('\n').unwrap_or(&raw);
    let value = value.strip_suffix('\r').unwrap_or(value);
    if value.is_empty() {
        return Err(SecretError::Empty {
            field: field.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(SecretString::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);

    struct TempFile(PathBuf);

    impl TempFile {
        fn with(contents: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "metrilark-secret-{}-{}",
                std::process::id(),
                NEXT_FILE.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = fs::File::create(&path).expect("create temp secret file");
            file.write_all(contents.as_bytes())
                .expect("write temp secret file");
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn inline_value_is_used() {
        let inline = SecretString::from("s3cret");
        let got = resolve("db.password", Some(&inline), None).expect("resolves");
        assert_eq!(got.expose_secret(), "s3cret");
    }

    #[test]
    fn file_value_drops_one_trailing_newline() {
        let file = TempFile::with("from-file\n");
        let got = resolve("db.password", None, Some(&file.0)).expect("resolves");
        assert_eq!(got.expose_secret(), "from-file");
    }

    #[test]
    fn both_sources_are_rejected() {
        let file = TempFile::with("x\r\n");
        let inline = SecretString::from("y");
        let err = resolve("db.password", Some(&inline), Some(&file.0)).unwrap_err();
        assert!(matches!(err, SecretError::Ambiguous { .. }));
    }

    #[test]
    fn empty_inline_value_counts_as_missing() {
        let inline = SecretString::from("  ");
        let err = resolve("db.password", Some(&inline), None).unwrap_err();
        assert!(matches!(err, SecretError::Missing { .. }));
    }

    #[test]
    fn empty_inline_value_next_to_a_file_uses_the_file() {
        let file = TempFile::with("from-file");
        let inline = SecretString::from("");
        let got = resolve("db.password", Some(&inline), Some(&file.0)).expect("resolves");
        assert_eq!(got.expose_secret(), "from-file");
    }

    #[test]
    fn empty_file_path_counts_as_missing() {
        let err = resolve("db.password", None, Some(Path::new(""))).unwrap_err();
        assert!(matches!(err, SecretError::Missing { .. }));
    }

    #[test]
    fn missing_secret_names_the_field() {
        let err = resolve("journal_db.password", None, None).unwrap_err();
        assert!(err.to_string().contains("journal_db.password_file"));
    }

    #[test]
    fn empty_file_is_rejected() {
        let file = TempFile::with("\n");
        let err = resolve("db.password", None, Some(&file.0)).unwrap_err();
        assert!(matches!(err, SecretError::Empty { .. }));
    }

    #[test]
    fn unreadable_file_reports_path_without_value() {
        let path = PathBuf::from("/nonexistent/metrilark/secret");
        let err = resolve("db.password", None, Some(&path)).unwrap_err();
        assert!(err.to_string().contains("/nonexistent/metrilark/secret"));
    }
}
