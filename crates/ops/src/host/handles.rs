//! File operations root does where another account may race it (review of
//! S19d, blocker 1). The journal slot directory belongs to the slot's
//! Postgres account, so anything in it may be swapped for a link, a FIFO
//! or a device between a check and a use. Everything here works through
//! directory handles: a directory is opened once without following a link
//! at its last component, checked on the handle (`fstat`), and every
//! later open, read or unlink is relative to that handle, never to a path
//! resolved again through the slot directory.

use std::ffi::CStr;
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Instant;

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, Stat, fstat, fsync, openat, renameat, statat,
    unlinkat,
};
use rustix::io::Errno;

/// A wipe never descends deeper than this; PGDATA is a few levels deep,
/// and a deeper tree is someone's attempt to exhaust the stack.
const MAX_DEPTH: usize = 32;

/// Why a handle operation stopped.
#[derive(Debug)]
pub enum HandleError {
    /// The object is not what root may touch: a link, another type, the
    /// wrong owner, another file system, too large or too deep. Never retried.
    Unsafe(&'static str),
    /// The file system failed; a retry may succeed.
    Io(io::Error),
}

impl std::fmt::Display for HandleError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsafe(code) => formatter.write_str(code),
            Self::Io(error) => std::fmt::Display::fmt(error, formatter),
        }
    }
}

impl From<Errno> for HandleError {
    fn from(errno: Errno) -> Self {
        match errno {
            // O_NOFOLLOW met a link, or O_DIRECTORY met something else.
            Errno::LOOP | Errno::NOTDIR | Errno::MLINK => Self::Unsafe("path_is_a_link"),
            errno => Self::Io(errno.into()),
        }
    }
}

impl From<io::Error> for HandleError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// An open directory and the facts checked on its handle.
#[derive(Debug)]
pub struct Directory {
    fd: OwnedFd,
}

impl Directory {
    /// `path` itself must be a real directory owned by `owner`.
    pub fn open(path: &Path, owner: u32) -> Result<Self, HandleError> {
        let fd = openat(CWD, path, directory_flags(), Mode::empty())?;
        Self::checked(fd, owner)
    }

    /// `name` inside this directory: a real directory of `owner` on the
    /// same file system (a mount point is never crossed).
    pub fn child(&self, name: &str, owner: u32) -> Result<Self, HandleError> {
        let fd = openat(&self.fd, name, directory_flags(), Mode::empty())?;
        let child = Self::checked(fd, owner)?;
        if child.stat()?.st_dev != self.stat()?.st_dev {
            return Err(HandleError::Unsafe("directory_on_another_device"));
        }
        Ok(child)
    }

    fn checked(fd: OwnedFd, owner: u32) -> Result<Self, HandleError> {
        let stat = fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            return Err(HandleError::Unsafe("path_is_not_a_directory"));
        }
        if stat.st_uid != owner {
            return Err(HandleError::Unsafe("directory_of_another_owner"));
        }
        Ok(Self { fd })
    }

    fn stat(&self) -> Result<Stat, HandleError> {
        Ok(fstat(&self.fd)?)
    }

    /// The account that owns the opened directory.
    pub fn owner(&self) -> Result<u32, HandleError> {
        Ok(self.stat()?.st_uid)
    }

    /// Pin exactly this slot's socket. The extra stat on the handle is
    /// authoritative if the slot account races the directory lookup.
    pub fn pin_socket(&self, name: &str, owner: u32) -> Result<OwnedFd, HandleError> {
        let check = |stat: Stat| {
            if FileType::from_raw_mode(stat.st_mode) != FileType::Socket
                || stat.st_uid != owner
                || stat.st_dev != self.stat()?.st_dev
            {
                return Err(HandleError::Unsafe("journal_socket_untrusted"));
            }
            Ok(())
        };
        check(statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)?)?;
        #[cfg(target_os = "linux")]
        {
            let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let socket = openat(&self.fd, name, flags, Mode::empty())?;
            check(fstat(&socket)?)?;
            Ok(socket)
        }
        // Production nodes are Linux. Do not fall back to following a
        // mutable socket pathname on systems without O_PATH and procfs.
        #[cfg(not(target_os = "linux"))]
        Err(HandleError::Unsafe("journal_socket_pinning_unsupported"))
    }

    /// Nothing but `.` and `..` in it.
    pub fn is_empty(&self) -> Result<bool, HandleError> {
        Ok(self.entries()?.is_empty())
    }

    /// Removes everything inside, the directory itself kept. A link is
    /// removed, never followed; a directory on another device is refused.
    /// Stops with a timed-out I/O error once `deadline` has passed, looked
    /// at before every entry, so the caller's lock outlives the work.
    pub fn empty(&self, deadline: Instant) -> Result<(), HandleError> {
        self.empty_below(0, deadline)
    }

    fn empty_below(&self, depth: usize, deadline: Instant) -> Result<(), HandleError> {
        if depth >= MAX_DEPTH {
            return Err(HandleError::Unsafe("directory_too_deep"));
        }
        let device = self.stat()?.st_dev;
        for name in self.entries()? {
            if Instant::now() >= deadline {
                return Err(HandleError::Io(io::ErrorKind::TimedOut.into()));
            }
            let stat = statat(&self.fd, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(stat.st_mode) == FileType::Directory {
                if stat.st_dev != device {
                    return Err(HandleError::Unsafe("directory_on_another_device"));
                }
                let child = Self {
                    fd: openat(&self.fd, name.as_c_str(), directory_flags(), Mode::empty())?,
                };
                // The name may have been swapped since the statat: check
                // the handle that was actually opened.
                if child.stat()?.st_dev != device {
                    return Err(HandleError::Unsafe("directory_on_another_device"));
                }
                child.empty_below(depth + 1, deadline)?;
                unlinkat(&self.fd, name.as_c_str(), AtFlags::REMOVEDIR)?;
            } else {
                unlinkat(&self.fd, name.as_c_str(), AtFlags::empty())?;
            }
        }
        Ok(())
    }

    /// The names first, then the work: removing while reading may skip entries.
    fn entries(&self) -> Result<Vec<std::ffi::CString>, HandleError> {
        let mut names = Vec::new();
        for entry in Dir::read_from(&self.fd)? {
            let name = entry?.file_name().to_owned();
            if !is_dot(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// The UTF-8 names in this directory; other names are left out.
    pub fn file_names(&self) -> Result<Vec<String>, HandleError> {
        Ok(self
            .entries()?
            .into_iter()
            .filter_map(|name| name.into_string().ok())
            .collect())
    }

    /// The regular file `name` in this directory, at most `cap` bytes;
    /// `None` when it does not exist. Opened relative to the handle
    /// without following a link, checked on the opened descriptor.
    pub fn read_file(&self, name: &str, cap: usize) -> Result<Option<Vec<u8>>, HandleError> {
        let fd = match openat(&self.fd, name, read_flags(), Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(errno) => return Err(errno.into()),
        };
        read_checked(fd, cap, None).map(Some)
    }

    /// Removes the entry `name` (not a directory); absent counts as removed.
    pub fn remove(&self, name: &str) -> Result<(), HandleError> {
        match unlinkat(&self.fd, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => Ok(()),
            Err(errno) => Err(errno.into()),
        }
    }

    /// `name` replaced with `bytes`, durable before it returns: a fresh
    /// temporary file (never an existing one, never through a link),
    /// fsync, rename, fsync of the directory.
    pub fn write_atomically(&self, name: &str, bytes: &[u8]) -> Result<(), HandleError> {
        let temporary = format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple());
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW;
        let fd = openat(
            &self.fd,
            temporary.as_str(),
            flags | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?;
        let mut file = File::from(fd);
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        if let Err(error) = written {
            // The temporary is ours and useless now; the write error is the one to report.
            let _ = unlinkat(&self.fd, temporary.as_str(), AtFlags::empty());
            return Err(error.into());
        }
        renameat(&self.fd, temporary.as_str(), &self.fd, name)?;
        self.sync()
    }

    pub fn sync(&self) -> Result<(), HandleError> {
        Ok(fsync(&self.fd)?)
    }
}

/// The contents of the regular file at `path`, at most `cap` bytes; `None`
/// when it does not exist. A link, a FIFO, a device or a larger file is
/// refused before anything is read.
pub fn read_regular(path: &Path, cap: usize) -> Result<Option<Vec<u8>>, HandleError> {
    read_path(path, cap, None)
}

/// [`read_regular`], and the opened descriptor must also belong to `owner`,
/// have exactly one name, and be writable by nobody else (review of the node program, item 1):
/// the checks hold for the file that is read, not for a path looked up
/// again.
pub fn read_owned(path: &Path, cap: usize, owner: u32) -> Result<Option<Vec<u8>>, HandleError> {
    read_path(path, cap, Some(owner))
}

fn read_path(path: &Path, cap: usize, owner: Option<u32>) -> Result<Option<Vec<u8>>, HandleError> {
    let fd = match openat(CWD, path, read_flags(), Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(errno) => return Err(errno.into()),
    };
    read_checked(fd, cap, owner).map(Some)
}

fn read_checked(fd: OwnedFd, cap: usize, owner: Option<u32>) -> Result<Vec<u8>, HandleError> {
    let stat = fstat(&fd)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(HandleError::Unsafe("path_is_not_a_regular_file"));
    }
    // One name only: a hard link elsewhere to a root-owned file must not
    // pass for it where `fs.protected_hardlinks` is off (round 2, F2).
    if let Some(owner) = owner
        && (stat.st_uid != owner || stat.st_mode & 0o022 != 0 || stat.st_nlink != 1)
    {
        return Err(HandleError::Unsafe("file_not_owned"));
    }
    let cap_bytes = u64::try_from(cap).unwrap_or(u64::MAX);
    if u64::try_from(stat.st_size).map_or(true, |size| size > cap_bytes) {
        return Err(HandleError::Unsafe("file_too_large"));
    }
    let mut bytes = Vec::new();
    // One byte over the cap tells a file that grew after the fstat.
    File::from(fd)
        .take(cap_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(HandleError::Unsafe("file_too_large"));
    }
    Ok(bytes)
}

fn read_flags() -> OFlags {
    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC
}

fn directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn is_dot(name: &CStr) -> bool {
    matches!(name.to_bytes(), b"." | b"..")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use super::{HandleError, read_owned};
    use crate::fencing::fake::Scratch;

    fn refusal(result: Result<Option<Vec<u8>>, HandleError>) -> Option<&'static str> {
        match result {
            Err(HandleError::Unsafe(code)) => Some(code),
            _ => None,
        }
    }

    /// Each part of the descriptor check refuses on its own: another
    /// owner, a group-writable mode, a second name (round 2, F1 and F2).
    #[test]
    fn an_owned_read_refuses_another_owner_a_loose_mode_or_a_second_name() {
        let scratch = Scratch::new("read-owned");
        let path = scratch.0.join("gate");
        fs::write(&path, "test\n").expect("file");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("mode");
        let me = rustix::process::geteuid().as_raw();
        assert_eq!(
            read_owned(&path, 64, me).expect("read"),
            Some(b"test\n".to_vec())
        );
        assert_eq!(
            refusal(read_owned(&path, 64, me.wrapping_add(1))),
            Some("file_not_owned")
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).expect("mode");
        assert_eq!(refusal(read_owned(&path, 64, me)), Some("file_not_owned"));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("mode");
        let other = scratch.0.join("other-name");
        fs::hard_link(&path, &other).expect("hard link");
        for name in [&path, &other] {
            assert_eq!(refusal(read_owned(name, 64, me)), Some("file_not_owned"));
        }
        fs::remove_file(&other).expect("unlink");
        assert!(read_owned(&path, 64, me).is_ok());
    }
}
