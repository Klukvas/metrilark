//! Root-owned coverage objects. Hold the state directory lock throughout.
//! Every lookup after the lock uses one component and a pinned directory.
use super::{BODY, RECEIPT, refused};
use metrilark_metering::restore_position::MAX_PROOF_BODY_BYTES;
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;
use std::fs::File;
use std::io;
use uuid::Uuid;

const PROOFS: &str = "first-cuts";
const PINS: &str = "first-cut-pins";
const STORE_LIMIT: u64 = 1024 * 1024 * 1024;
const RESERVE: u64 = 2 * 1024 * 1024 * 1024;
const OVERHEAD: u64 = 64 * 1024;
const SAFE: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

pub(super) fn capacity(used: u64, pending: u64, free: u128) -> io::Result<()> {
    if used
        .checked_add(pending)
        .is_none_or(|total| total > STORE_LIMIT)
        || free < u128::from(RESERVE) + u128::from(pending) + u128::from(OVERHEAD)
    {
        return Err(io::Error::other("coverage space exhausted"));
    }
    Ok(())
}

pub(super) struct Directory {
    fd: File,
    uid: u32,
}

impl Directory {
    fn root(state: &File, uid: u32) -> io::Result<Self> {
        let stat = fs::fstat(state)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory
            || stat.st_uid != uid
            || stat.st_mode & 0o022 != 0
        {
            return Err(refused());
        }
        Ok(Self {
            fd: state.try_clone()?,
            uid,
        })
    }

    pub fn store(state: &File, uid: u32, create: bool) -> io::Result<(Self, Self)> {
        let state = Self::root(state, uid)?;
        if create {
            for name in [PROOFS, PINS] {
                match fs::mkdirat(&state.fd, name, Mode::from_raw_mode(0o700)) {
                    Ok(()) | Err(Errno::EXIST) => state.sync()?,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok((state.child(PROOFS)?, state.child(PINS)?))
    }

    pub(super) fn private(
        state: &File,
        uid: u32,
        name: &str,
        create: bool,
    ) -> io::Result<Option<Self>> {
        let root = Self::root(state, uid)?;
        if create {
            match fs::mkdirat(&root.fd, name, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(Errno::EXIST) => root.sync()?,
                Err(e) => return Err(e.into()),
            }
        }
        root.find(name)
    }

    pub(super) fn present(&self, name: &str) -> io::Result<bool> {
        match fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub(super) fn claimed(state: &File, uid: u32, name: &str) -> io::Result<bool> {
        for key in [PROOFS, PINS] {
            if let Some(dir) = Self::private(state, uid, key, false)?
                && (dir.present(name)? || dir.present(&format!(".{name}.partial"))?)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn small_object_space(&self, pending: u64) -> io::Result<()> {
        let mut size = 0u64;
        self.each(|name| {
            if !operation_name(name) {
                return Err(refused());
            }
            size = size
                .checked_add(self.regular(name)?.st_size as u64)
                .ok_or_else(refused)?;
            Ok(())
        })?;
        let stat = fs::fstatvfs(&self.fd)?;
        capacity(
            size,
            pending,
            u128::from(stat.f_bavail) * u128::from(stat.f_frsize),
        )
    }

    fn child(&self, name: &str) -> io::Result<Self> {
        let fd = File::from(fs::openat(
            &self.fd,
            name,
            SAFE | OFlags::DIRECTORY | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let s = fs::fstat(&fd)?;
        if s.st_uid != self.uid
            || s.st_mode & 0o7777 != 0o700
            || s.st_dev != fs::fstat(&self.fd)?.st_dev
        {
            return Err(refused());
        }
        Ok(Self { fd, uid: self.uid })
    }

    fn each(&self, mut check: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
        for entry in Dir::read_from(&self.fd)? {
            let item = entry?;
            let name = item.file_name().to_str().map_err(|_| refused())?;
            if !matches!(name, "." | "..") {
                check(name)?;
            }
        }
        Ok(())
    }

    fn regular(&self, name: &str) -> io::Result<Stat> {
        let stat = fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)?;
        let limit = match name {
            BODY => MAX_PROOF_BODY_BYTES,
            RECEIPT => 4096,
            _ if operation_name(name) => 4096,
            _ => return Err(refused()),
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_uid != self.uid
            || stat.st_nlink != 1
            || stat.st_mode & 0o7777 != 0o400
            || stat.st_dev != fs::fstat(&self.fd)?.st_dev
            || stat.st_size <= 0
            || stat.st_size as u64 > limit
        {
            return Err(refused());
        }
        Ok(stat)
    }

    pub fn read(&self, name: &str) -> io::Result<File> {
        let before = self.regular(name)?;
        let file = File::from(fs::openat(
            &self.fd,
            name,
            SAFE | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let after = fs::fstat(&file)?;
        if before.st_dev != after.st_dev
            || before.st_ino != after.st_ino
            || before.st_size != after.st_size
            || before.st_mode != after.st_mode
            || before.st_uid != after.st_uid
            || after.st_nlink != 1
        {
            return Err(refused());
        }
        Ok(file)
    }

    pub fn create(&self, name: &str) -> io::Result<File> {
        Ok(File::from(fs::openat(
            &self.fd,
            name,
            SAFE | OFlags::CREATE | OFlags::WRONLY | OFlags::EXCL,
            Mode::from_raw_mode(0o400),
        )?))
    }

    fn usage(&self, pins: &Self) -> io::Result<u64> {
        let mut size = 0u64;
        pins.each(|name| {
            if !operation_name(name) {
                return Err(refused());
            }
            size = size
                .checked_add(pins.regular(name)?.st_size as u64)
                .ok_or_else(refused)?;
            if size > STORE_LIMIT {
                return Err(refused());
            }
            Ok(())
        })?;
        self.each(|name| {
            if !operation_name(name) {
                return Err(refused());
            }
            pins.regular(name)?;
            let op = self.child(name)?;
            op.each(|entry| {
                if !matches!(entry, BODY | RECEIPT) {
                    return Err(refused());
                }
                Ok(())
            })?;
            for file in [BODY, RECEIPT] {
                size = size
                    .checked_add(op.regular(file)?.st_size as u64)
                    .ok_or_else(refused)?;
                if size > STORE_LIMIT {
                    return Err(refused());
                }
            }
            Ok(())
        })?;
        Ok(size)
    }

    pub fn space(&self, pins: &Self, pending: u64) -> io::Result<()> {
        let used = self.usage(pins)?;
        let stat = fs::fstatvfs(&self.fd)?;
        capacity(
            used,
            pending,
            u128::from(stat.f_bavail) * u128::from(stat.f_frsize),
        )
    }

    pub fn find(&self, name: &str) -> io::Result<Option<Self>> {
        match fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => self.child(name).map(Some),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn sync(&self) -> io::Result<()> {
        self.fd.sync_all()
    }

    /// Stale partial directories left by an interrupted process fail the
    /// inventory check. Only this call's own failed staging area is removed.
    pub fn install(
        &self,
        name: &str,
        write: impl FnOnce(&Self) -> io::Result<()>,
    ) -> io::Result<()> {
        let temp = format!(".{name}.partial");
        fs::mkdirat(&self.fd, temp.as_str(), Mode::from_raw_mode(0o700))?;
        let stage = self.child(&temp)?;
        let result = write(&stage).and_then(|()| stage.sync()).and_then(|()| {
            fs::renameat_with(
                &self.fd,
                temp.as_str(),
                &self.fd,
                name,
                RenameFlags::NOREPLACE,
            )?;
            Ok(())
        });
        if result.is_err() {
            for file in [BODY, RECEIPT] {
                let _ = fs::unlinkat(&stage.fd, file, AtFlags::empty());
            }
            let _ = fs::unlinkat(&self.fd, temp.as_str(), AtFlags::REMOVEDIR);
        }
        self.sync()?;
        result
    }
}

fn operation_name(name: &str) -> bool {
    Uuid::parse_str(name).is_ok_and(|id| !id.is_nil() && id.to_string() == name)
}
