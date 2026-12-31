//! Local-only cleanup. No repository trait or remote client is involved.

use std::{io, path::PathBuf};

use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{AtFlags, Dir, FileType, Mode, open, openat, statat, unlinkat},
    io::Errno,
};

use crate::{
    BLOB_PATH, MANIFEST_PATH, PUBLICATION_PATH,
    coordination::{RepositoryLock, directory_flags},
};

/// File counts and logical file bytes removed (or eligible in a dry run).
///
/// Symlinks count as files but contribute no reclaimed bytes. Filesystem block
/// allocation, compression and hard links may change actual physical space freed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub files: u64,
    pub bytes: u64,
}

/// Cleans legacy blobs/manifests and transactional publications, preserving the root.
///
/// This module never creates a missing repository or contacts a remote.
/// Callers are responsible for confirmation and warning users that unpushed
/// artifacts may be permanently lost. Destructive cleanup refuses open repository
/// users, including outstanding background storage work. Dry-run is an unlocked,
/// best-effort preview and can change while repository users are active.
/// Coordination is advisory and assumes a stable, trusted root and lock file;
/// external filesystem/SQLite clients must not bypass it.
pub struct LocalCleanup {
    root: PathBuf,
}

impl LocalCleanup {
    #[must_use]
    pub const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Checks that destructive cleanup could acquire exclusive access right now.
    ///
    /// Never traverses or deletes artifacts, and does not create a missing root.
    /// The check releases access before returning; it does not authorize later
    /// deletion without reacquiring exclusive access. An existing root may gain
    /// its persistent coordination file.
    ///
    /// # Errors
    /// Returns filesystem errors or [`io::ErrorKind::WouldBlock`] for active users.
    pub fn check_idle(&self) -> io::Result<()> {
        if let Some(root) = self.open_root()? {
            let _repository_lock = RepositoryLock::exclusive(&root, &self.root)?;
        }
        Ok(())
    }

    fn open_root(&self) -> io::Result<Option<OwnedFd>> {
        match open(&self.root, directory_flags(), Mode::empty()) {
            Ok(root) => Ok(Some(root)),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Removes managed artifacts, or reports them without mutation in a dry run.
    ///
    /// This is a blocking filesystem operation. Async callers should use a
    /// blocking task. Directory traversal is anchored to open directory handles;
    /// symlinks are never opened, including symlinks at managed directory roots.
    ///
    /// # Errors
    /// Returns filesystem errors, including a symlink used as repository root,
    /// or [`io::ErrorKind::WouldBlock`] if destructive cleanup finds active users.
    pub fn clean(&self, dry_run: bool) -> io::Result<CleanupReport> {
        tracing::debug!(path = %self.root.display(), dry_run, "Scanning managed artifact storage");
        let Some(root) = self.open_root()? else {
            tracing::debug!(path = %self.root.display(), "Artifact repository does not exist; nothing to clean");
            return Ok(CleanupReport::default());
        };
        // Acquire before scanning, and retain ownership through the complete
        // traversal. A preview deliberately does not exclude repository users.
        let _repository_lock = if dry_run {
            None
        } else {
            Some(RepositoryLock::exclusive(&root, &self.root)?)
        };
        let mut report = CleanupReport::default();
        for name in [BLOB_PATH, MANIFEST_PATH, PUBLICATION_PATH] {
            clean_entry(&root, name, dry_run, &mut report)?;
        }
        if dry_run {
            tracing::debug!(
                files = report.files,
                bytes = report.bytes,
                "Local cleanup preview completed"
            );
        } else {
            tracing::info!(
                files = report.files,
                bytes = report.bytes,
                "Local artifact cleanup completed"
            );
        }
        Ok(report)
    }
}

fn clean_entry<F: AsFd, P: rustix::path::Arg + Copy>(
    parent: F,
    name: P,
    dry_run: bool,
    report: &mut CleanupReport,
) -> io::Result<()> {
    let stat = match statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let kind = FileType::from_raw_mode(stat.st_mode);
    if kind == FileType::Directory {
        let directory = openat(&parent, name, directory_flags(), Mode::empty())?;
        for entry in Dir::read_from(&directory)? {
            let entry = entry?;
            let child = entry.file_name();
            if child.to_bytes() != b"." && child.to_bytes() != b".." {
                clean_entry(&directory, child, dry_run, report)?;
            }
        }
        if !dry_run {
            unlinkat(&parent, name, AtFlags::REMOVEDIR)?;
        }
    } else {
        if !dry_run {
            // unlinkat removes the entry itself, never a symlink's target.
            unlinkat(&parent, name, AtFlags::empty())?;
        }
        report.files = report.files.saturating_add(1);
        if kind == FileType::RegularFile {
            report.bytes = report.bytes.saturating_add(stat.st_size.cast_unsigned());
        }
    }
    Ok(())
}
