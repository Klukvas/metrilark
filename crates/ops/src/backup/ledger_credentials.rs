//! Hold metadata handles only. A DB-free readback pins the programs alone.
//! A scheduled job also pins all three inputs, but each service can open
//! for reading only its own files, after verifying the installed image.
use super::{
    CLOSED, File, Identity, Installation, ManifestWriteError, Mode, OFlags, Pinned, Program, READ,
    Read, directory, openat,
};
use crate::restore::services::profile::LEDGER_WRITER;
use metrilark_ingestion::actor_socket::WORKER_UID;
use metrilark_storage::postgres::LoginCredential;
use rustix::process::{getegid, geteuid, getgroups};

pub const PUBLISHER_UID: u32 = 22004;
const MAX_PASSWORD: u64 = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArchiveLogin {
    Writer,
    ControlObserver,
    JournalObserver,
}

impl ArchiveLogin {
    pub fn file(self) -> &'static str {
        match self {
            Self::Writer => "control-pg-ledger-writer",
            Self::ControlObserver => "control-archive-observer",
            Self::JournalObserver => "journal-archive-observer",
        }
    }

    pub fn user(self) -> &'static str {
        match self {
            Self::Writer => LEDGER_WRITER,
            Self::ControlObserver | Self::JournalObserver => "archive_observer",
        }
    }

    pub fn uid(self) -> u32 {
        match self {
            Self::Writer => WORKER_UID,
            Self::ControlObserver | Self::JournalObserver => PUBLISHER_UID,
        }
    }

    fn program(self) -> Program {
        match self {
            Self::Writer => Program::Writer,
            Self::ControlObserver | Self::JournalObserver => Program::Publisher,
        }
    }

    fn open(self, root: &File, flags: OFlags) -> Result<Pinned, ManifestWriteError> {
        let handle =
            File::from(openat(root, self.file(), flags, Mode::empty()).map_err(|_| CLOSED)?);
        let m = handle.metadata().map_err(|_| CLOSED)?;
        if !m.is_file() {
            return Err(CLOSED);
        }
        let identity = Identity::from(m);
        if identity.uid != self.uid()
            || identity.gid != self.uid()
            || identity.mode & 0o7777 != 0o400
            || identity.links != 1
            || !(1..=MAX_PASSWORD).contains(&identity.bytes)
        {
            return Err(CLOSED);
        }
        Ok(Pinned { handle, identity })
    }

    #[cfg(target_os = "linux")]
    fn pin(self, root: &File) -> Result<Pinned, ManifestWriteError> {
        self.open(root, OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW)
    }

    #[cfg(not(target_os = "linux"))]
    fn pin(self, _root: &File) -> Result<Pinned, ManifestWriteError> {
        Err(CLOSED)
    }
}

#[derive(Debug)]
pub(super) struct Credentials {
    changes: super::Changes,
    root: File,
    original: Identity,
    entries: [(ArchiveLogin, Pinned); 3],
}

impl Credentials {
    fn pin() -> Result<Self, ManifestWriteError> {
        let root = directory("run")?;
        let changes = super::Changes::watch(&root)?;
        let original = root.metadata().map_err(|_| CLOSED)?.into();
        let entry = |login: ArchiveLogin| login.pin(&root).map(|p| (login, p));
        let entries = [
            entry(ArchiveLogin::Writer)?,
            entry(ArchiveLogin::ControlObserver)?,
            entry(ArchiveLogin::JournalObserver)?,
        ];
        Ok(Self {
            changes,
            root,
            original,
            entries,
        })
    }

    pub(super) fn check(&self) -> Result<(), ManifestWriteError> {
        let current = directory("run")?;
        if Identity::from(current.metadata().map_err(|_| CLOSED)?) != self.original {
            return Err(CLOSED);
        }
        for (login, pin) in &self.entries {
            if login.pin(&current)?.identity != pin.identity
                || Identity::from(pin.handle.metadata().map_err(|_| CLOSED)?) != pin.identity
            {
                return Err(CLOSED);
            }
        }
        self.changes.check()
    }
}

impl Installation {
    /// Upgrade once, before spawning either child. A stale job cannot re-pin.
    pub fn with_credentials(mut self) -> Result<Self, ManifestWriteError> {
        if self.credentials.is_some() {
            return Err(CLOSED);
        }
        self.credentials = Some(Box::new(Credentials::pin()?));
        self.check_job()?;
        Ok(self)
    }

    pub(in super::super) fn check_job(&self) -> Result<(), ManifestWriteError> {
        self.credentials.as_ref().ok_or(CLOSED)?;
        self.check()
    }

    /// Only this login's own pinned file. The caller applies the result to
    /// its registered endpoint with `metrilark_storage::postgres::with_login`.
    pub fn authenticate(&self, login: ArchiveLogin) -> Result<LoginCredential, ManifestWriteError> {
        if geteuid().as_raw() != login.uid()
            || getegid().as_raw() != login.uid()
            || !getgroups().map_err(|_| CLOSED)?.is_empty()
        {
            return Err(CLOSED);
        }
        self.verify_process(login.program())?;
        let credentials = self.credentials.as_ref().ok_or(CLOSED)?;
        let (_, expected) = credentials
            .entries
            .iter()
            .find(|(role, _)| *role == login)
            .ok_or(CLOSED)?;
        let opened = login.open(&credentials.root, READ)?;
        if opened.identity != expected.identity {
            return Err(CLOSED);
        }
        let mut password = String::new();
        opened
            .handle
            .take(MAX_PASSWORD + 1)
            .read_to_string(&mut password)
            .map_err(|_| CLOSED)?;
        if password.len() as u64 != expected.identity.bytes
            || !password.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(CLOSED);
        }
        self.check_job()?;
        Ok(LoginCredential::new(login.user(), password))
    }
}
