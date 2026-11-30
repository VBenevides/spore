use super::{Record, Status, invalid, valid_id};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) fn live_base(root: &Path, id: &str) -> PathBuf {
    root.join("live").join(id)
}
pub(super) fn live_file(root: &Path, id: &str, stream: &str) -> PathBuf {
    root.join("live").join(format!("{id}.{stream}"))
}

pub(super) struct Store {
    root: PathBuf,
    _lock: File,
}
fn directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    if !path.exists() {
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir()
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid("job storage must be an owner-only directory"));
    }
    File::open(path)?.sync_all()?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}
impl Store {
    pub(super) fn open(state: &Path, session: &str) -> io::Result<(Self, Vec<Record>)> {
        if !valid_id(session, 80) {
            return Err(invalid("invalid job session identity"));
        }
        let parent = state.join("jobs");
        directory(&parent)?;
        let root = parent.join(session);
        directory(&root)?;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let lock = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("lock"))?;
        if !lock.metadata()?.is_file()
            || lock.metadata()?.permissions().mode() & 0o077 != 0
            || lock.metadata()?.uid() != unsafe { libc::geteuid() }
        {
            return Err(invalid("job lock is not private"));
        }
        // Session switches wait for the old job tasks, but their lock file can
        // be released a moment later under load. Retry briefly instead of
        // turning a transient switch overlap into a false storage failure.
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        directory(&root.join("live"))?;
        let store = Self { root, _lock: lock };
        let mut records = Vec::new();
        let mut sequences = BTreeSet::new();
        for (index, entry) in fs::read_dir(&store.root)?.enumerate() {
            if index >= 256 {
                return Err(invalid("job storage entry limit exceeded"));
            }
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            if records.len() >= 128 {
                return Err(invalid("job count exceeds 128"));
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            if !file.metadata()?.is_file()
                || file.metadata()?.len() > 1_048_576
                || file.metadata()?.permissions().mode() & 0o077 != 0
                || file.metadata()?.uid() != unsafe { libc::geteuid() }
            {
                return Err(invalid("job record must be a private bounded file"));
            }
            let mut bytes = Vec::new();
            file.take(1_048_577).read_to_end(&mut bytes)?;
            if bytes.len() > 1_048_576 {
                return Err(invalid("job record exceeds size limit"));
            }
            let record: Record = serde_json::from_slice(&bytes)
                .map_err(|_| invalid("invalid job record; contents were not logged"))?;
            record.validate()?;
            if record.sequence != 0 && !sequences.insert(record.sequence) {
                return Err(invalid("duplicate job completion sequence"));
            }
            if record.session_id != session
                || path.file_stem().and_then(|stem| stem.to_str()) != Some(&record.id)
            {
                return Err(invalid("job record identity mismatch"));
            }
            records.push(record);
        }
        File::open(&store.root)?.sync_all()?;
        Ok((store, records))
    }
    pub(super) fn save(&self, record: &Record) -> io::Result<()> {
        record.validate()?;
        let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
        if bytes.len() > 1_048_576 {
            return Err(invalid("job record exceeds size limit"));
        }
        let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(self.root.join(format!("{}.json", record.id)))
            .map_err(|error| error.error)?;
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }
    /// Base path for a running job's live output files.
    pub(super) fn live_base(&self, id: &str) -> PathBuf {
        live_base(&self.root, id)
    }
    /// Remove a job's live output once its final output is saved.
    pub(super) fn clear_live(&self, id: &str) {
        for stream in ["stdout", "stderr"] {
            let _ = fs::remove_file(live_file(&self.root, id, stream));
        }
    }
    /// Delete records of jobs that finished more than a day ago.
    pub(super) fn prune(&self, records: Vec<Record>, now: u64) -> io::Result<Vec<Record>> {
        let (expired, kept): (Vec<_>, Vec<_>) =
            records.into_iter().partition(|record| record.expired(now));
        for record in &expired {
            self.clear_live(&record.id);
            match fs::remove_file(self.root.join(format!("{}.json", record.id))) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        if !expired.is_empty() {
            File::open(&self.root)?.sync_all()?;
        }
        Ok(kept)
    }
    pub(super) fn restore(&self, records: &mut [Record]) -> io::Result<u64> {
        let mut sequence = records
            .iter()
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0);
        for record in records {
            if record.status == Status::Running {
                sequence += 1;
                record.sequence = sequence;
                record.status = Status::Interrupted;
                record.finished_at = super::unix_seconds();
                record.error =
                    Some("server stopped before a durable outcome; job was not replayed".into());
                self.save(record)?;
            }
        }
        Ok(sequence)
    }
}
