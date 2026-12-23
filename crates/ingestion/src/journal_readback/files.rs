//! Native file access of the actor: every directory is opened component by
//! component with `O_NOFOLLOW | O_DIRECTORY`, every observation is `lstat`
//! relative to an open directory (`AT_SYMLINK_NOFOLLOW`). A symlink, a
//! non-regular file or any error other than ENOENT is never an absence.
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode};
use rustix::io::Errno;
use std::collections::BTreeSet;
use std::path::{Component, Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{code}")]
pub struct FileError {
    pub code: &'static str,
    pub errno: Option<i32>,
}

impl FileError {
    fn new(code: &'static str, errno: Errno) -> Self {
        Self {
            code,
            errno: Some(errno.raw_os_error()),
        }
    }

    pub const fn plain(code: &'static str) -> Self {
        Self { code, errno: None }
    }

    pub fn is_no_space(&self) -> bool {
        self.errno.is_some_and(|errno| {
            errno == Errno::NOSPC.raw_os_error() || errno == Errno::DQUOT.raw_os_error()
        })
    }
}

/// One `lstat` observation of a computed path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    Absent,
    File {
        size: u64,
        blocks: u64,
        inode: u64,
    },
    /// Symlink, directory, device: never a relation file.
    NotRegular,
}

impl Observation {
    pub fn size_blocks(self) -> Option<(u64, u64)> {
        match self {
            Self::File { size, blocks, .. } => Some((size, blocks)),
            _ => None,
        }
    }
}

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// Opens an absolute directory without following any symlink component.
pub fn open_directory(path: &Path) -> Result<OwnedFd, FileError> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(FileError::plain("path_not_absolute"));
    }
    let mut current = rustix::fs::open("/", DIRECTORY, Mode::empty())
        .map_err(|e| FileError::new("path_open", e))?;
    for component in components {
        let Component::Normal(part) = component else {
            return Err(FileError::plain("path_component"));
        };
        current = open_child_directory(&current, part)?;
    }
    Ok(current)
}

pub fn open_child_directory(
    parent: &impl AsFd,
    name: impl rustix::path::Arg,
) -> Result<OwnedFd, FileError> {
    rustix::fs::openat(parent, name, DIRECTORY, Mode::empty()).map_err(|errno| {
        if errno == Errno::LOOP || errno == Errno::NOTDIR {
            FileError::new("path_symlink_or_not_directory", errno)
        } else {
            FileError::new("path_open", errno)
        }
    })
}

/// Owner and mode of an open directory (PGDATA: 0700 or 0750). The mode
/// keeps the platform's `mode_t` width (16 bits on macOS, 32 on Linux).
pub fn directory_owner_mode(fd: &impl AsFd) -> Result<(u32, RawMode), FileError> {
    let stat = rustix::fs::fstat(fd).map_err(|e| FileError::new("path_stat", e))?;
    Ok((stat.st_uid, stat.st_mode & 0o7777))
}

pub fn observe(directory: &impl AsFd, name: &str) -> Result<Observation, FileError> {
    match rustix::fs::statat(directory, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => {
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                return Ok(Observation::NotRegular);
            }
            Ok(Observation::File {
                size: u64::try_from(stat.st_size).map_err(|_| FileError::plain("stat_size"))?,
                blocks: u64::try_from(stat.st_blocks)
                    .map_err(|_| FileError::plain("stat_blocks"))?,
                inode: stat.st_ino,
            })
        }
        Err(Errno::NOENT) => Ok(Observation::Absent),
        Err(errno) => Err(FileError::new("stat_error", errno)),
    }
}

/// Names in the directory that `keep` accepts (relation files of the inventory).
pub fn list(
    directory: &impl AsFd,
    keep: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>, FileError> {
    let fd = rustix::fs::openat(directory, ".", DIRECTORY, Mode::empty())
        .map_err(|e| FileError::new("dir_open", e))?;
    let mut dir = rustix::fs::Dir::read_from(&fd).map_err(|e| FileError::new("dir_read", e))?;
    let mut names = BTreeSet::new();
    while let Some(entry) = dir.read() {
        let entry = entry.map_err(|e| FileError::new("dir_read", e))?;
        let Ok(name) = entry.file_name().to_str() else {
            continue;
        };
        if keep(name) {
            names.insert(name.to_owned());
        }
    }
    Ok(names)
}

/// Reads at most `limit` bytes of an open file; more is an error.
pub fn read_all(fd: &impl AsFd, limit: usize) -> Result<Vec<u8>, FileError> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = rustix::io::read(fd, &mut buffer).map_err(|e| FileError::new("read", e))?;
        if read == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buffer[..read]);
        if out.len() > limit {
            return Err(FileError::plain("read_too_large"));
        }
    }
}

/// A regular file inside an open directory, never through a symlink.
pub fn read_child(directory: &impl AsFd, name: &str, limit: usize) -> Result<Vec<u8>, FileError> {
    let fd = rustix::fs::openat(
        directory,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| FileError::new("read_open", e))?;
    let stat = rustix::fs::fstat(&fd).map_err(|e| FileError::new("read_open", e))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(FileError::plain("read_not_regular"));
    }
    read_all(&fd, limit)
}

/// Create-once publication: the final name appears only with the whole
/// content behind it. The bytes go to a temporary sibling first
/// (`O_CREAT | O_EXCL | O_NOFOLLOW`, mode 0400, full write, fsync); a hard
/// link then publishes it under `name`, which fails if the name exists, so
/// a receipt is never replaced; the temporary name is removed and the
/// directory synced. An actor killed on its timeout (SIGKILL) leaves at most
/// a temporary file, never a truncated receipt under the final name (that
/// would be `receipt_conflict` on every retry); the next publication sweeps
/// such leftovers first. Any error before the link removes this attempt's
/// temporary file before it is reported. Once the link succeeded the receipt
/// is published: a temporary file that cannot be removed then is a leftover
/// like a killed run's (the actor has no channel but its receipt), swept by
/// the next publication in the directory, and the directory is still synced.
pub fn create_once(directory: &impl AsFd, name: &str, bytes: &[u8]) -> Result<(), FileError> {
    sweep_partials(directory, name)?;
    if observe(directory, name)? != Observation::Absent {
        return Err(FileError::new("exists", Errno::EXIST));
    }
    let partial = partial_name(name, std::process::id());
    let published = write_partial(directory, &partial, bytes).and_then(|()| {
        rustix::fs::linkat(directory, &partial, directory, name, AtFlags::empty()).map_err(
            |errno| {
                if errno == Errno::EXIST {
                    FileError::new("exists", errno)
                } else {
                    FileError::new("publish", errno)
                }
            },
        )
    });
    let removed = remove_partial(directory, &partial);
    published?;
    // Published already: a temporary file that could not be removed is a
    // leftover the next publication sweeps (see above), not a failure.
    let _ = removed;
    rustix::fs::fsync(directory).map_err(|e| FileError::new("fsync_dir", e))
}

/// Prefix of the temporary names of `name`; hidden, and never a relation
/// file or receipt name.
fn partial_prefix(name: &str) -> String {
    format!(".{name}.partial.")
}

fn partial_name(name: &str, pid: u32) -> String {
    format!("{}{pid}", partial_prefix(name))
}

fn write_partial(directory: &impl AsFd, partial: &str, bytes: &[u8]) -> Result<(), FileError> {
    let fd = rustix::fs::openat(
        directory,
        partial,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR,
    )
    .map_err(|errno| FileError::new("create", errno))?;
    write_all(&fd, bytes)
        .and_then(|()| rustix::fs::fsync(&fd).map_err(|e| FileError::new("fsync", e)))
}

/// Removes a temporary file of this attempt; absent is fine (it was never
/// created, or a newer attempt swept it).
fn remove_partial(directory: &impl AsFd, partial: &str) -> Result<(), FileError> {
    match rustix::fs::unlinkat(directory, partial, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(errno) => Err(FileError::new("remove_partial", errno)),
    }
}

/// Temporary files left by earlier attempts: those of `name` (a run killed
/// on its timeout never resumes, the lifecycle leader runs one actor per node
/// and round step at a time), and those of any name already published (its
/// run linked it and only failed to remove it). A leftover holds space on a
/// small receipts volume and is never published: only its own run links it.
fn sweep_partials(directory: &impl AsFd, name: &str) -> Result<(), FileError> {
    let prefix = partial_prefix(name);
    let leftovers = list(directory, |entry| {
        entry.starts_with('.') && entry.contains(".partial.")
    })?;
    for leftover in leftovers {
        let of_name = leftover.starts_with(&prefix);
        if of_name || published_name(&leftover).is_some_and(|final_name| {
            matches!(observe(directory, final_name), Ok(observed) if observed != Observation::Absent)
        }) {
            remove_partial(directory, &leftover)?;
        }
    }
    Ok(())
}

/// The final name a temporary file publishes (`.{name}.partial.{pid}`).
fn published_name(partial: &str) -> Option<&str> {
    let inner = partial.strip_prefix('.')?;
    let (name, pid) = inner.rsplit_once(".partial.")?;
    (!name.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit())).then_some(name)
}

fn write_all(fd: &impl AsFd, mut bytes: &[u8]) -> Result<(), FileError> {
    while !bytes.is_empty() {
        let written = rustix::io::write(fd, bytes).map_err(|e| FileError::new("write", e))?;
        if written == 0 {
            return Err(FileError::plain("write_zero"));
        }
        bytes = &bytes[written..];
    }
    Ok(())
}

#[cfg(test)]
mod tests;
