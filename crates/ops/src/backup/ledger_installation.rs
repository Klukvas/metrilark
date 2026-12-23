//! Identity of the registered archive pair. Keep the original inodes
//! alive until the job finishes. No paths or modes come from a job.
use super::{CLOSED, ManifestWriteError};
use rustix::fs::{CWD, Mode, OFlags, openat};
use std::{
    fs::{File, Metadata},
    io::Read,
    os::unix::fs::MetadataExt,
};

#[path = "ledger_credentials.rs"]
mod credentials;
use credentials::Credentials;
pub use credentials::{ArchiveLogin, PUBLISHER_UID};

const LIMIT: u64 = 2048;
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

/// Programs have distinct inodes even when installed from one build.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Program {
    Writer,
    Publisher,
}

#[derive(Debug, Eq, PartialEq)]
struct Identity {
    device: u64,
    inode: u64,
    bytes: u64,
    changed: (i64, i64),
    mode: u32,
    links: u64,
    uid: u32,
    gid: u32,
}

impl From<Metadata> for Identity {
    fn from(m: Metadata) -> Self {
        Self {
            device: m.dev(),
            inode: m.ino(),
            bytes: m.len(),
            changed: (m.ctime(), m.ctime_nsec()),
            mode: m.mode(),
            links: m.nlink(),
            uid: m.uid(),
            gid: m.gid(),
        }
    }
}

fn directory(base: &str) -> Result<File, ManifestWriteError> {
    let flags = READ | OFlags::DIRECTORY;
    let mut parent = File::from(openat(CWD, "/", flags, Mode::empty()).map_err(|_| CLOSED)?);
    for name in [base, "metrilark-archive"] {
        parent = File::from(openat(&parent, name, flags, Mode::empty()).map_err(|_| CLOSED)?);
        let m = parent.metadata().map_err(|_| CLOSED)?;
        if m.uid() != 0 || m.gid() != 0 || m.mode() & 0o7022 != 0 {
            return Err(CLOSED);
        }
    }
    Ok(parent)
}

#[derive(Debug)]
struct Pinned {
    handle: File,
    identity: Identity,
}

impl Pinned {
    fn open(root: &File, name: &str, mode: u32) -> Result<Self, ManifestWriteError> {
        let handle = File::from(openat(root, name, READ, Mode::empty()).map_err(|_| CLOSED)?);
        let m = handle.metadata().map_err(|_| CLOSED)?;
        if !m.is_file()
            || m.uid() != 0
            || m.gid() != 0
            || m.mode() & 0o7777 != mode
            || m.nlink() != 1
            || m.len() == 0
        {
            return Err(CLOSED);
        }
        Ok(Self {
            handle,
            identity: m.into(),
        })
    }

    fn current(&self, root: &File, name: &str) -> bool {
        Self::open(root, name, self.identity.mode & 0o7777)
            .is_ok_and(|p| p.identity == self.identity)
            && self
                .handle
                .metadata()
                .is_ok_and(|m| Identity::from(m) == self.identity)
    }
}

// Two changes can share a filesystem timestamp. Watch the opened directory
// before taking the snapshot, including renames and short-lived mode changes.
// An event, a lost watch, overflow or any read failure invalidates this job
// permanently, even if a concurrent check has already consumed the event.
#[derive(Debug)]
struct Changes(std::sync::Mutex<Option<File>>);

impl Changes {
    #[cfg(target_os = "linux")]
    fn watch(directory: &File) -> Result<Self, ManifestWriteError> {
        use rustix::fs::inotify::{self, CreateFlags, WatchFlags as W};
        use std::os::fd::AsRawFd;
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).map_err(|_| CLOSED)?;
        let path = format!("/proc/self/fd/{}", directory.as_raw_fd());
        let changes = W::ALL_EVENTS - (W::OPEN | W::ACCESS | W::CLOSE_NOWRITE);
        inotify::add_watch(&fd, path, changes).map_err(|_| CLOSED)?;
        Ok(Self(std::sync::Mutex::new(Some(File::from(fd)))))
    }

    #[cfg(not(target_os = "linux"))]
    fn watch(_: &File) -> Result<Self, ManifestWriteError> {
        Err(CLOSED)
    }

    fn check(&self) -> Result<(), ManifestWriteError> {
        let mut watch = self.0.lock().map_err(|_| CLOSED)?;
        let handle = watch.as_ref().ok_or(CLOSED)?;
        if rustix::io::read(handle, &mut [0u8; 512]) == Err(rustix::io::Errno::WOULDBLOCK) {
            return Ok(());
        }
        *watch = None;
        Err(CLOSED)
    }
}

/// One snapshot per job. A fresh lookup can reject this snapshot,
/// never renew it. The shared profile is public and contains no logins.
#[derive(Debug)]
pub struct Installation {
    changes: Changes,
    root: File,
    directory: Identity,
    profile: Pinned,
    writer: Pinned,
    publisher: Pinned,
    credentials: Option<Box<Credentials>>,
}

impl Installation {
    pub fn pin(expected_profile: &[u8]) -> Result<Self, ManifestWriteError> {
        if !cfg!(target_os = "linux")
            || expected_profile.is_empty()
            || expected_profile.len() as u64 > LIMIT
        {
            return Err(CLOSED);
        }
        let root = directory("opt")?;
        let changes = Changes::watch(&root)?;
        let directory = root.metadata().map_err(|_| CLOSED)?.into();
        let profile = Pinned::open(&root, "profile", 0o444)?;
        let mut bytes = Vec::new();
        (&profile.handle)
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CLOSED)?;
        if bytes != expected_profile {
            return Err(CLOSED);
        }
        let writer = Pinned::open(&root, "writer", 0o555)?;
        let publisher = Pinned::open(&root, "publisher", 0o555)?;
        let hold = Self {
            changes,
            root,
            directory,
            profile,
            writer,
            publisher,
            credentials: None,
        };
        hold.check()?;
        Ok(hold)
    }

    pub fn check(&self) -> Result<(), ManifestWriteError> {
        if let Some(credentials) = &self.credentials {
            credentials.check()?;
        }
        if !self.profile.current(&self.root, "profile")
            || !self.writer.current(&self.root, "writer")
            || !self.publisher.current(&self.root, "publisher")
            || Identity::from(directory("opt")?.metadata().map_err(|_| CLOSED)?) != self.directory
        {
            return Err(CLOSED);
        }
        self.changes.check()
    }

    fn file(&self, role: Program) -> &Pinned {
        match role {
            Program::Writer => &self.writer,
            Program::Publisher => &self.publisher,
        }
    }

    /// Keep this borrow alive through spawn. The descriptor closes on exec.
    pub fn executable(&self, role: Program) -> Result<&File, ManifestWriteError> {
        self.check()?;
        Ok(&self.file(role).handle)
    }

    pub fn verify_process(&self, role: Program) -> Result<(), ManifestWriteError> {
        let active = std::fs::metadata("/proc/self/exe").map_err(|_| CLOSED)?;
        if Identity::from(active) != self.file(role).identity {
            return Err(CLOSED);
        }
        self.check()
    }
}
