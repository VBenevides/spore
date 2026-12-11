//! Trusted policy state is not a public request or a serializable approval token.
//! A live runtime must supply verified evidence, never model arguments.
use crate::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TargetClass {
    Normal,
    Sensitive,
    LockScreen,
    Elevation,
}

/// Supplied only by a trusted target resolver after current backend inspection.
/// This is not deserializable through the public tools.
#[derive(Clone)]
pub struct TargetEvidence {
    pub owner: u32,
    pub session_id: String,
    pub generation: u64,
    pub window_id: String,
    pub app_id: String,
    pub state_digest: [u8; 32],
    pub verified: bool,
    pub class: TargetClass,
    pub capability_supported: bool,
}

/// Kept by a trusted controller outside the model-facing request channel.
/// Moving this value grants authority. Never expose it through an adapter.
pub struct Controller {
    seal: [u8; 32],
}
struct Approval {
    digest: [u8; 32],
    expires: Instant,
}

/// One session's policy state. It starts read-only, even if write was requested.
pub struct Guard {
    seal: [u8; 32],
    enabled: bool,
    owner: u32,
    session_id: String,
    generation: u64,
    access: Access,
    allowed_apps: BTreeSet<String>,
    allow_takeover: bool,
    approval: Option<Approval>,
}
fn reject(code: ErrorCode) -> EngineError {
    EngineError::rejected(code)
}
impl Guard {
    /// Create only from trusted startup configuration, not tool arguments.
    pub fn new(
        enabled: bool,
        owner: u32,
        session_id: String,
        generation: u64,
        allowed_apps: impl IntoIterator<Item = String>,
    ) -> Result<(Self, Controller), EngineError> {
        use rand::RngCore;
        if session_id.is_empty() || session_id.len() > 128 || generation == 0 {
            return Err(reject(ErrorCode::InvalidRequest));
        }
        let mut seal = [0; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut seal)
            .map_err(|_| reject(ErrorCode::Internal))?;
        Ok((
            Self {
                seal,
                enabled,
                owner,
                session_id,
                generation,
                access: Access::ReadOnly,
                allowed_apps: allowed_apps.into_iter().collect(),
                allow_takeover: false,
                approval: None,
            },
            Controller { seal },
        ))
    }
    pub fn discover(&self) -> Vec<Tool> {
        if self.enabled {
            vec![Tool::Session, Tool::Observe, Tool::Execute]
        } else {
            vec![]
        }
    }
    pub fn access(&self) -> Access {
        self.access
    }
    fn controller(&self, controller: &Controller) -> Result<(), EngineError> {
        if controller.seal == self.seal {
            Ok(())
        } else {
            Err(reject(ErrorCode::PermissionDenied))
        }
    }
    /// Call only after local user confirmation. This function does not show UI.
    pub fn set_access(
        &mut self,
        controller: &Controller,
        access: Access,
        allow_takeover: bool,
    ) -> Result<(), EngineError> {
        self.controller(controller)?;
        self.access = access;
        self.allow_takeover = allow_takeover;
        self.approval = None;
        Ok(())
    }
    pub fn restart(&mut self, controller: &Controller, generation: u64) -> Result<(), EngineError> {
        self.controller(controller)?;
        if generation <= self.generation {
            return Err(reject(ErrorCode::InvalidRequest));
        }
        self.generation = generation;
        self.access = Access::ReadOnly;
        self.allow_takeover = false;
        self.approval = None;
        Ok(())
    }
    fn scope(
        &self,
        request: &ExecuteRequest,
        evidence: &TargetEvidence,
    ) -> Result<(), EngineError> {
        if !self.enabled || self.access != Access::ReadWrite {
            return Err(reject(ErrorCode::PermissionDenied));
        }
        if evidence.owner != self.owner
            || evidence.session_id != self.session_id
            || request.session_id != self.session_id
            || evidence.generation != self.generation
        {
            return Err(reject(ErrorCode::PermissionDenied));
        }
        if !evidence.verified || evidence.window_id != request.target.window_id {
            return Err(reject(ErrorCode::TargetChanged));
        }
        if !self.allowed_apps.contains(&evidence.app_id) || evidence.class != TargetClass::Normal {
            return Err(reject(ErrorCode::PermissionDenied));
        }
        if request.delivery == Delivery::Background {
            return Err(reject(ErrorCode::BackgroundUnavailable));
        }
        if !self.allow_takeover {
            return Err(reject(ErrorCode::PermissionDenied));
        }
        if !evidence.capability_supported {
            return Err(reject(ErrorCode::Unsupported));
        }
        Ok(())
    }
    fn digest(
        &self,
        request: &ExecuteRequest,
        evidence: &TargetEvidence,
    ) -> Result<[u8; 32], EngineError> {
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(request).map_err(|_| reject(ErrorCode::InvalidRequest))?);
        hash.update(evidence.owner.to_be_bytes());
        hash.update(evidence.generation.to_be_bytes());
        hash.update((evidence.app_id.len() as u64).to_be_bytes());
        hash.update(evidence.app_id.as_bytes());
        hash.update(evidence.state_digest);
        Ok(hash.finalize().into())
    }
    /// Approve an exact validated request through the separate trusted controller.
    /// No token or secret is returned to the model.
    pub fn approve(
        &mut self,
        controller: &Controller,
        call: &ValidatedCall,
        evidence: &TargetEvidence,
        now: Instant,
        expires: Instant,
    ) -> Result<(), EngineError> {
        self.controller(controller)?;
        let Request::Execute(request) = call.request() else {
            return Err(reject(ErrorCode::InvalidRequest));
        };
        self.scope(request, evidence)?;
        if now >= expires || expires > now + Duration::from_secs(30) || expires > call.deadline() {
            return Err(reject(ErrorCode::PermissionDenied));
        }
        self.approval = Some(Approval {
            digest: self.digest(request, evidence)?,
            expires,
        });
        Ok(())
    }
    /// Consume approval before dispatch, including a backend failure or panic.
    /// The backend still owns leases, focus, reference, and deadline revalidation.
    pub fn execute<T>(
        &mut self,
        call: &ValidatedCall,
        evidence: &TargetEvidence,
        now: Instant,
        operation: impl FnOnce() -> Result<T, EngineError>,
    ) -> Result<T, EngineError> {
        let Request::Execute(request) = call.request() else {
            return Err(reject(ErrorCode::InvalidRequest));
        };
        self.scope(request, evidence)?;
        if now >= call.deadline() {
            self.approval = None;
            return Err(reject(ErrorCode::Timeout));
        }
        let approval = self
            .approval
            .take()
            .ok_or_else(|| reject(ErrorCode::ApprovalRequired))?;
        if now >= approval.expires || approval.digest != self.digest(request, evidence)? {
            return Err(reject(ErrorCode::ApprovalRequired));
        }
        operation().map_err(|mut error| {
            if error.request_id.is_none() {
                error.request_id = Some(request.request_id.clone());
            }
            error
        })
    }
}
