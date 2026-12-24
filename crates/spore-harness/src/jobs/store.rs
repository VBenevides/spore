use super::{Delivery, Record, Status, invalid, valid_id};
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
/// Whether an open file is private to this user.
fn private_file(file: &File, limit: Option<u64>) -> io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let metadata = file.metadata()?;
    Ok(metadata.is_file()
        && limit.is_none_or(|limit| metadata.len() <= limit)
        && metadata.permissions().mode() & 0o077 == 0
        && metadata.uid() == unsafe { libc::geteuid() })
}

/// Open and lock the private lock file of a session. Session switches wait for
/// the old job tasks, but their lock file can be released a moment later under
/// load. Retry briefly instead of turning a transient switch overlap into a
/// false storage failure.
fn private_lock(root: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join("lock"))?;
    if !private_file(&lock, None)? {
        return Err(invalid("job lock is not private"));
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(io::Error::other(error)),
        }
    }
}

/// Read one private, bounded job record file.
fn read_record(path: &Path) -> io::Result<Record> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !private_file(&file, Some(1_048_576))? {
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
    Ok(record)
}

/// Read every job record of a session directory within the storage limits.
fn read_records(root: &Path, session: &str) -> io::Result<Vec<Record>> {
    let mut records = Vec::new();
    let mut sequences = BTreeSet::new();
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index >= 256 {
            return Err(invalid("job storage entry limit exceeded"));
        }
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        // The entry bound above also caps this. A store above the admission limit is
        // pruned of reclaimable records when it opens.
        if records.len() >= 255 {
            return Err(invalid("job count exceeds the storage limit"));
        }
        let record = read_record(&path)?;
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
    Ok(records)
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
        let lock = private_lock(&root)?;
        directory(&root.join("live"))?;
        let store = Self { root, _lock: lock };
        let records = read_records(&store.root, session)?;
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
    /// The recorded group id and start time of a running job.
    pub(super) fn recorded_group(&self, id: &str) -> Option<(u32, Option<u64>)> {
        let live = self.live_base(id);
        let pid = fs::read_to_string(live.with_file_name(format!("{id}.pid"))).ok()?;
        let pid: u32 = pid.trim().parse().ok()?;
        let start = fs::read_to_string(live.with_file_name(format!("{id}.start")))
            .ok()
            .and_then(|text| text.trim().parse().ok());
        Some((pid, start))
    }
    /// Time since the live output of a job last changed.
    pub(super) fn output_idle(&self, id: &str) -> Option<std::time::Duration> {
        let live = self.live_base(id);
        let mut newest: Option<std::time::SystemTime> = None;
        for stream in ["stdout", "stderr"] {
            let path = live.with_file_name(format!("{id}.{stream}"));
            let Ok(modified) = fs::metadata(path).and_then(|meta| meta.modified()) else {
                continue;
            };
            newest = Some(newest.map_or(modified, |current| current.max(modified)));
        }
        newest.and_then(|newest| std::time::SystemTime::now().duration_since(newest).ok())
    }
    /// TCP ports that the job group held in a listening state when it stopped.
    pub(super) fn recorded_ports(&self, id: &str) -> Vec<u16> {
        let path = self.live_base(id).with_file_name(format!("{id}.ports"));
        fs::read_to_string(path)
            .map(|text| {
                text.split(',')
                    .filter_map(|port| port.trim().parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    }
    /// Remove a job's live output once its final output is saved.
    pub(super) fn clear_live(&self, id: &str) {
        for stream in ["stdout", "stderr", "ports"] {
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
    /// Remove one record and its live output.
    pub(super) fn remove(&self, id: &str) -> io::Result<()> {
        self.clear_live(id);
        match fs::remove_file(self.root.join(format!("{id}.json"))) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        File::open(&self.root)?.sync_all()
    }
    /// Bring a reopened store within the admission limit by evicting the oldest
    /// reclaimable records. Active and unconsumed records stay, and an over-full store of
    /// those fails with a named error.
    pub(super) fn make_room(&self, mut records: Vec<Record>) -> io::Result<Vec<Record>> {
        while records.len() > super::MAX_JOB_RECORDS {
            let Some(index) = records
                .iter()
                .enumerate()
                .filter(|(_, record)| record.reclaimable())
                .min_by_key(|(_, record)| (record.finished_at, record.sequence))
                .map(|(index, _)| index)
            else {
                return Err(invalid("job count exceeds 128"));
            };
            let victim = records.remove(index);
            self.remove(&victim.id)?;
        }
        Ok(records)
    }
    pub(super) fn restore(&self, records: &mut [Record]) -> io::Result<u64> {
        let mut sequence = records
            .iter()
            .map(|record| record.sequence)
            .max()
            .unwrap_or(0);
        for record in records {
            if record.status == Status::Running {
                sequence = sequence.saturating_add(1);
                record.sequence = sequence;
                record.status = Status::Interrupted;
                record.finished_at = super::unix_seconds();
                record.error =
                    Some("server stopped before a durable outcome; job was not replayed".into());
                self.save(record)?;
                // The server that started this group is gone. Stop the group it
                // recorded, so an orphan cannot keep a port or a database open.
                let live = self.live_base(&record.id);
                let pid_file = live.with_file_name(format!("{}.pid", record.id));
                if let Ok(pid) = std::fs::read_to_string(pid_file)
                    && let Ok(pid) = pid.trim().parse::<u32>()
                {
                    spore_policy::stop_group(pid);
                }
            } else if record.delivery == Delivery::Claimed {
                // A claim is not an acknowledgment. The process stopped before
                // the follow-up ran, so the one logical event is deliverable
                // again.
                record.delivery = Delivery::Pending;
                self.save(record)?;
            }
        }
        Ok(sequence)
    }
}
