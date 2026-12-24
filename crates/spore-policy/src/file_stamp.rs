//! Lightweight file metadata stamps for parse caches.
//!
//! A stamp changes when a file is replaced, resized, rewritten, or has its
//! permissions changed. Callers still perform their normal path-safety checks
//! before trusting a cached parse, and only cache a result when the stamp is
//! unchanged before and after the read or write.

use std::fs::Metadata;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileStamp {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    mtime_sec: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime_sec: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(not(unix))]
    kind: (bool, bool, bool),
    #[cfg(not(unix))]
    modified_nanos: u128,
    len: u64,
}

impl FileStamp {
    pub(crate) fn from_metadata(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
                mode: metadata.mode(),
                mtime_sec: metadata.mtime(),
                mtime_nsec: metadata.mtime_nsec(),
                ctime_sec: metadata.ctime(),
                ctime_nsec: metadata.ctime_nsec(),
                len: metadata.len(),
            }
        }
        #[cfg(not(unix))]
        {
            let modified_nanos = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            Self {
                kind: (
                    metadata.is_file(),
                    metadata.is_dir(),
                    metadata.file_type().is_symlink(),
                ),
                modified_nanos,
                len: metadata.len(),
            }
        }
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn same_file(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.dev == other.dev && self.ino == other.ino
        }
        #[cfg(not(unix))]
        {
            self.kind == other.kind
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PathState {
    Missing,
    Present(FileStamp),
}

impl PathState {
    pub(crate) fn read(path: &Path) -> Result<Self, std::io::Error> {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) => Ok(Self::Present(FileStamp::from_metadata(&metadata))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::Missing),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn stamp(self) -> Option<FileStamp> {
        match self {
            Self::Missing => None,
            Self::Present(stamp) => Some(stamp),
        }
    }
}
