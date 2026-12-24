//! Opaque object namespaces. IDs are handles, not approval credentials.
use crate::{EngineError, ErrorCode};
use rand::{RngCore, rngs::OsRng};

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Session,
    Window,
    Observation,
    Snapshot,
    Frame,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Session => "ses",
            Self::Window => "win",
            Self::Observation => "obs",
            Self::Snapshot => "snap",
            Self::Frame => "frame",
        }
    }
}

pub struct Epoch {
    session_nonce: String,
    generation: u64,
}

fn nonce() -> Result<String, EngineError> {
    let mut bytes = [0; 16];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| EngineError::rejected(ErrorCode::Internal))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl Epoch {
    pub fn new() -> Result<Self, EngineError> {
        Ok(Self {
            session_nonce: nonce()?,
            generation: 1,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn restart(&mut self) -> Result<(), EngineError> {
        self.generation = self
            .generation
            .checked_add(1)
            .ok_or_else(|| EngineError::rejected(ErrorCode::Internal))?;
        Ok(())
    }

    fn prefix(&self, kind: Kind) -> String {
        format!(
            "{}_{}_{:016x}_",
            kind.prefix(),
            self.session_nonce,
            self.generation
        )
    }

    pub fn issue(&self, kind: Kind) -> Result<String, EngineError> {
        Ok(format!("{}{}", self.prefix(kind), nonce()?))
    }

    /// Also require retained-object membership and owner checks in the runtime.
    pub fn accepts(&self, kind: Kind, id: &str) -> bool {
        id.strip_prefix(&self.prefix(kind)).is_some_and(|suffix| {
            suffix.len() == 32
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_overflow_does_not_reuse_an_epoch() {
        let mut epoch = Epoch::new().unwrap();
        epoch.generation = u64::MAX;
        let old = epoch.issue(Kind::Window).unwrap();
        assert!(epoch.restart().is_err());
        assert_eq!(epoch.generation(), u64::MAX);
        assert!(epoch.accepts(Kind::Window, &old));
    }
}
