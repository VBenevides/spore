//! Linux local transport and bounded, payload-free audit primitives.
//! These controls do not make same-user processes a security boundary.
use crate::*;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Instant,
};

fn denied() -> EngineError {
    EngineError::rejected(ErrorCode::PermissionDenied)
}
fn internal() -> EngineError {
    EngineError::rejected(ErrorCode::Internal)
}
fn io_error(_: io::Error) -> EngineError {
    denied()
}
fn uid() -> u32 {
    unsafe { libc::geteuid() }
}

/// Open one existing owner-only runtime directory without following its final link.
/// Retain its descriptor so later operations cannot follow a replaced root.
pub struct PrivateDirectory {
    directory: File,
}
impl PrivateDirectory {
    pub fn open(path: &Path) -> Result<Self, EngineError> {
        // Every component must be an actual directory, not a symlink.
        let mut current = PathBuf::new();
        for component in path.components() {
            if matches!(component, std::path::Component::ParentDir) {
                return Err(denied());
            }
            current.push(component);
            if fs::symlink_metadata(&current)
                .map_err(io_error)?
                .file_type()
                .is_symlink()
            {
                return Err(denied());
            }
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(io_error)?;
        let metadata = directory.metadata().map_err(io_error)?;
        validate_owner(metadata.uid(), metadata.permissions().mode() & 0o777)?;
        Ok(Self { directory })
    }
    fn path(&self, name: &str) -> Result<PathBuf, EngineError> {
        if name.is_empty()
            || name.len() > 80
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            || matches!(name, "." | "..")
        {
            return Err(denied());
        }
        Ok(PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd())).join(name))
    }
    /// No transport selector exists. This listener can only use a private Unix path.
    pub fn listen(&self, name: &str) -> Result<PrivateListener, EngineError> {
        let path = self.path(name)?;
        let directory = self.directory.try_clone().map_err(io_error)?;
        let path = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
            .join(path.file_name().ok_or_else(denied)?);
        let listener = UnixListener::bind(&path).map_err(io_error)?;
        let metadata = fs::symlink_metadata(&path).map_err(io_error)?;
        let owned = (metadata.dev(), metadata.ino());
        let result = PrivateListener {
            listener,
            directory,
            name: name.into(),
            owned,
        };
        fs::set_permissions(result.path(), fs::Permissions::from_mode(0o600)).map_err(io_error)?;
        Ok(result)
    }
    pub fn connect(&self, name: &str) -> Result<UnixStream, EngineError> {
        let path = self.path(name)?;
        let metadata = fs::symlink_metadata(&path).map_err(io_error)?;
        use std::os::unix::fs::FileTypeExt;
        if !metadata.file_type().is_socket()
            || metadata.uid() != uid()
            || metadata.mode() & 0o777 != 0o600
        {
            return Err(denied());
        }
        let stream = UnixStream::connect(path).map_err(io_error)?;
        validate_peer_uid(peer_uid(&stream)?, uid())?;
        Ok(stream)
    }
    /// Retention is off unless a trusted caller explicitly selects it.
    pub fn retain(
        &self,
        enabled: bool,
        bytes: &[u8],
        expires: Instant,
        now: Instant,
    ) -> Result<Option<Artifact>, EngineError> {
        if !enabled {
            return Ok(None);
        }
        if now >= expires || bytes.len() > MAX_FRAME_BYTES {
            return Err(denied());
        }
        let name = crate::ids::Epoch::new()?.issue(crate::ids::Kind::Frame)?;
        let directory = self.directory.try_clone().map_err(io_error)?;
        let path = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd())).join(&name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(io_error)?;
        let metadata = file.metadata().map_err(io_error)?;
        let artifact = Artifact {
            directory,
            name,
            owned: (metadata.dev(), metadata.ino()),
            expires,
        };
        use std::io::Write;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(io_error)?;
        Ok(Some(artifact))
    }
}

pub fn validate_owner(owner: u32, mode: u32) -> Result<(), EngineError> {
    if owner != uid() || mode != 0o700 {
        Err(denied())
    } else {
        Ok(())
    }
}
pub fn validate_peer_uid(actual: u32, expected: u32) -> Result<(), EngineError> {
    if actual == expected {
        Ok(())
    } else {
        Err(denied())
    }
}
fn peer_uid(stream: &UnixStream) -> Result<u32, EngineError> {
    let mut credential: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credential as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 || length as usize != std::mem::size_of::<libc::ucred>() {
        return Err(denied());
    }
    Ok(credential.uid)
}
fn remove_owned(path: &Path, owned: (u64, u64)) -> Result<(), EngineError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error(error)),
        Ok(metadata)
            if (metadata.dev(), metadata.ino()) == owned && !metadata.file_type().is_symlink() =>
        {
            fs::remove_file(path).map_err(io_error)
        }
        Ok(_) => Err(denied()),
    }
}

pub struct PrivateListener {
    listener: UnixListener,
    directory: File,
    name: String,
    owned: (u64, u64),
}
impl PrivateListener {
    fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd())).join(&self.name)
    }
    pub fn accept(&self) -> Result<UnixStream, EngineError> {
        let (stream, _) = self.listener.accept().map_err(io_error)?;
        validate_peer_uid(peer_uid(&stream)?, uid())?;
        Ok(stream)
    }
    pub fn cleanup(&self) -> Result<(), EngineError> {
        remove_owned(&self.path(), self.owned)
    }
}
impl Drop for PrivateListener {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

pub struct Artifact {
    directory: File,
    name: String,
    owned: (u64, u64),
    expires: Instant,
}
impl Artifact {
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd())).join(&self.name)
    }
    pub fn expire(&self, now: Instant) -> Result<bool, EngineError> {
        if now >= self.expires {
            self.cleanup()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub fn cleanup(&self) -> Result<(), EngineError> {
        remove_owned(&self.path(), self.owned)
    }
}
impl Drop for Artifact {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

#[derive(Clone, Copy, Default)]
pub struct CapturePolicy {
    pub local_capture: bool,
    pub remote_image_export: bool,
}
impl CapturePolicy {
    pub fn check(&self, call: &ValidatedCall, remote_capable: bool) -> Result<(), EngineError> {
        let screenshot = match call.request() {
            Request::Observe(ObserveRequest::State { include, .. }) => include.screenshot,
            Request::Execute(request) => request.observe_after.screenshot,
            _ => false,
        };
        if screenshot && (!self.local_capture || (remote_capable && !self.remote_image_export)) {
            return Err(denied());
        }
        Ok(())
    }
}

#[derive(Clone, Serialize)]
pub struct AuditRecord {
    pub request_hash: String,
    pub target_hash: String,
    pub allowed: bool,
    pub dispatched: Dispatched,
    pub status: Option<ErrorCode>,
    pub elapsed_micros: u64,
}
#[derive(Default, Serialize)]
pub struct Counters {
    pub actions_dispatched_total: u64,
    pub actions_confirmed_total: u64,
    pub actions_unconfirmed_total: u64,
    pub stale_refs_total: u64,
    pub policy_denied_total: u64,
    pub cancelled_total: u64,
    pub cleanup_failed_total: u64,
}
/// The bounded in-memory sink never calls an external logger or stores payloads.
/// Drain it from a trusted local controller. A full sink refuses new mutations.
pub struct Audit {
    records: VecDeque<AuditRecord>,
    capacity: usize,
    pub counters: Counters,
}
fn hash(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
impl Audit {
    pub fn new(capacity: usize) -> Result<Self, EngineError> {
        if !(1..=256).contains(&capacity) {
            return Err(internal());
        }
        Ok(Self {
            records: VecDeque::new(),
            capacity,
            counters: Counters::default(),
        })
    }
    pub fn drain(&mut self) -> impl Iterator<Item = AuditRecord> + '_ {
        self.records.drain(..)
    }
    pub fn execute<T>(
        &mut self,
        request_id: &str,
        target_id: &str,
        allowed: bool,
        operation: impl FnOnce() -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        if self.records.len() >= self.capacity || request_id.len() > 128 || target_id.len() > 128 {
            return Err(internal());
        }
        let started = Instant::now();
        // Reserve evidence before any effect. A panic leaves an unknown outcome.
        self.records.push_back(AuditRecord {
            request_hash: hash(request_id),
            target_hash: hash(target_id),
            allowed,
            dispatched: if allowed {
                Dispatched::Unknown(Unknown::Outcome)
            } else {
                Dispatched::Known(false)
            },
            status: Some(ErrorCode::OutcomeUnknown),
            elapsed_micros: 0,
        });
        let result = if allowed { operation() } else { Err(denied()) };
        let (dispatched, status) = match &result {
            Ok(_) => (Dispatched::Unknown(Unknown::Outcome), None),
            Err(error) => (error.dispatched, Some(error.code)),
        };
        if dispatched != Dispatched::Known(false) {
            self.counters.actions_unconfirmed_total =
                self.counters.actions_unconfirmed_total.saturating_add(1);
        }
        if dispatched == Dispatched::Known(true) {
            self.counters.actions_dispatched_total =
                self.counters.actions_dispatched_total.saturating_add(1);
        }
        if !allowed {
            self.counters.policy_denied_total = self.counters.policy_denied_total.saturating_add(1);
        }
        if status == Some(ErrorCode::Cancelled) {
            self.counters.cancelled_total = self.counters.cancelled_total.saturating_add(1);
        }
        if matches!(
            status,
            Some(ErrorCode::StaleFrame | ErrorCode::StaleSnapshot)
        ) {
            self.counters.stale_refs_total = self.counters.stale_refs_total.saturating_add(1);
        }
        let record = self
            .records
            .back_mut()
            .expect("audit slot reserved before dispatch");
        record.dispatched = dispatched;
        record.status = status;
        record.elapsed_micros = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        result
    }
}
