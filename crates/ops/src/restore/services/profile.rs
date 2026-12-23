//! The one-shot service's complete installation vocabulary. A launch
//! specifies one program, never an arbitrary database role or secret path.
use super::{Program, SESSION_USER};

pub const LEDGER_WRITER: &str = "ledger_writer";
const MODES: [(&str, Program); 6] = [
    ("worker-seal", Program::WorkerSeal),
    ("worker-actuals", Program::WorkerActuals),
    ("worker-hours", Program::WorkerHours),
    ("journal-hold", Program::JournalHold),
    ("journal-confirm", Program::JournalConfirm),
    ("journal-hours", Program::JournalHours),
];

pub fn program(mode: &str) -> Option<Program> {
    MODES
        .iter()
        .find(|(name, _)| *name == mode)
        .map(|(_, entry)| *entry)
}

pub(crate) fn mode(program: Program) -> Option<&'static str> {
    MODES
        .iter()
        .find(|(_, entry)| *entry == program)
        .map(|(name, _)| *name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Login {
    Ledger,
    Sampler,
}

impl Login {
    pub fn for_program(program: Program) -> Option<Self> {
        match program {
            Program::WorkerSeal | Program::WorkerActuals | Program::WorkerHours => {
                Some(Self::Ledger)
            }
            Program::JournalHold | Program::JournalConfirm | Program::JournalHours => {
                Some(Self::Sampler)
            }
        }
    }

    pub fn user(self) -> &'static str {
        match self {
            Self::Ledger => LEDGER_WRITER,
            Self::Sampler => SESSION_USER,
        }
    }

    pub fn section(self) -> &'static str {
        match self {
            Self::Ledger => "ledger_db",
            Self::Sampler => "journal_sampler_db",
        }
    }

    pub fn password_file(self) -> &'static str {
        match self {
            Self::Ledger => "/run/secrets/control-pg-ledger-writer",
            Self::Sampler => "/run/secrets/journal-budget-sampler",
        }
    }
}

/// Non-secret installation data. The supervisor can check the entire
/// configuration before it starts an actor or a producer. The producer
/// checks the very same constraints before loading its own credential.
#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    pub login: Login,
    pub host: String,
    pub port: u16,
    pub database: String,
}

impl std::fmt::Debug for Profile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Profile")
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

fn host_valid(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
        || (host.len() <= 253
            && host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }))
}

impl Profile {
    /// Only a single selected database is permitted. The process must be
    /// started with a cleared environment, including PGOPTIONS and PGSERVICE.
    pub fn parse(
        program: Program,
        fields: impl IntoIterator<Item = (String, String)>,
    ) -> Option<Self> {
        let login = Login::for_program(program)?;
        let prefix = format!("METRILARK__{}__", login.section().to_ascii_uppercase());
        let mut host = None;
        let mut port = None;
        let mut database = None;
        for (key, value) in fields {
            match key.strip_prefix(&prefix)? {
                "HOST" if host.is_none() && host_valid(&value) => host = Some(value),
                "PORT" if port.is_none() && value.bytes().all(|c| c.is_ascii_digit()) => {
                    port = Some(value.parse::<std::num::NonZeroU16>().ok()?.get());
                }
                "DATABASE"
                    if database.is_none()
                        && (1..=63).contains(&value.len())
                        && value
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) =>
                {
                    database = Some(value)
                }
                _ => return None,
            }
        }
        Some(Self {
            login,
            host: host?,
            port: port?,
            database: database?,
        })
    }
}
