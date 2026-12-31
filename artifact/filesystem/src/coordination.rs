//! Advisory coordination for a stable, trusted repository root.
//!
//! All repository users must cooperate. External removal/replacement of the root
//! or lock file, and raw SQLite/filesystem clients, are outside this protection.
//! Keep the lock file outside managed artifact directories and never unlink it:
//! replacing its inode would let users acquire unrelated locks for the same root.

use std::{io, path::Path};

use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{FileType, FlockOperation, Mode, OFlags, flock, fstat, open, openat},
    io::Errno,
};

const LOCK_FILE: &str = ".repository.lock";

pub struct RepositoryLock {
    _file: OwnedFd,
}

impl RepositoryLock {
    pub(crate) fn shared(root: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(root)?;
        let directory = open(root, directory_flags(), Mode::empty())?;
        Self::acquire(&directory, root, false)
    }

    pub(crate) fn exclusive(directory: impl AsFd, root: &Path) -> io::Result<Self> {
        Self::acquire(directory, root, true)
    }

    fn acquire(directory: impl AsFd, root: &Path, exclusive: bool) -> io::Result<Self> {
        let file = openat(
            directory,
            LOCK_FILE,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|error| {
            io::Error::new(
                io::Error::from(error).kind(),
                format!(
                    "Cannot open repository coordination file at {}: {error}",
                    root.display()
                ),
            )
        })?;
        let stat = fstat(&file)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Repository coordination file at {} must be a regular file with exactly one link",
                    root.display()
                ),
            ));
        }
        let operation = if exclusive {
            FlockOperation::NonBlockingLockExclusive
        } else {
            FlockOperation::NonBlockingLockShared
        };
        flock(&file, operation).map_err(|error| {
            if error == Errno::WOULDBLOCK {
                let message = if exclusive {
                    "is in use; stop its users before retrying cleanup"
                } else {
                    "has cleanup in progress; retry when cleanup finishes"
                };
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("Repository {} {message}", root.display()),
                )
            } else {
                io::Error::new(
                    io::Error::from(error).kind(),
                    format!("Cannot coordinate repository {}: {error}", root.display()),
                )
            }
        })?;
        Ok(Self { _file: file })
    }
}

pub fn directory_flags() -> OFlags {
    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}
