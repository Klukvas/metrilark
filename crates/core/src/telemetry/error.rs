//! Error codes and schema paths, never a library error's Display/Debug.

#[derive(Debug, Clone, Copy)]
pub enum SchemaField {
    ControlDb,
    JournalDb,
    Clickhouse,
    Password,
    PasswordFile,
    Properties,
}

impl SchemaField {
    fn name(self) -> &'static str {
        match self {
            Self::ControlDb => "control_db",
            Self::JournalDb => "journal_db",
            Self::Clickhouse => "clickhouse",
            Self::Password => "password",
            Self::PasswordFile => "password_file",
            Self::Properties => "properties",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SchemaSegment {
    Field(SchemaField),
    /// No argument: the caller cannot accidentally pass a property name.
    DynamicKey,
}

#[derive(Debug, Clone)]
pub struct SafeLogError(String);

impl SafeLogError {
    pub fn new(code: &'static str, path: &[SchemaSegment]) -> Option<Self> {
        if code.is_empty()
            || code.len() > 64
            || !code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.".contains(&b))
        {
            return None;
        }
        let mut text = code.to_owned();
        if !path.is_empty() {
            text.push(':');
            for segment in path {
                text.push('/');
                text.push_str(match segment {
                    SchemaSegment::Field(field) => field.name(),
                    SchemaSegment::DynamicKey => "[key]",
                });
            }
        }
        if text
            .split_once(':')
            .is_some_and(|(_, path)| path.len() > 201)
        {
            return None;
        }
        Some(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
