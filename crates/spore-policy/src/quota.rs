//! Honest resource-limit contract. Requested limits are enforced or refused, never ignored.
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

pub const MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct QuotaRequest {
    /// Concurrent operations owned by one environment, including managed jobs.
    pub max_processes: Option<u32>,
    /// Memory limit for each concurrent operation.
    pub memory_bytes: Option<u64>,
    /// CPU allowance in milliseconds per second for each concurrent operation.
    pub cpu_millis: Option<u32>,
    /// Writable temporary storage for each operation.
    pub tmp_bytes: Option<u64>,
}

impl QuotaRequest {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    pub fn validate(&self) -> Result<(), String> {
        if self
            .max_processes
            .is_some_and(|value| !(1..=16).contains(&value))
        {
            return Err("quota max_processes must be 1 through 16".into());
        }
        if self
            .memory_bytes
            .is_some_and(|value| !(16 * MIB..=16 * 1024 * MIB).contains(&value))
        {
            return Err("quota memory_bytes must be 16 MiB through 16 GiB".into());
        }
        if self
            .cpu_millis
            .is_some_and(|value| !(50..=8000).contains(&value))
        {
            return Err("quota cpu_millis must be 50 through 8000".into());
        }
        if self
            .tmp_bytes
            .is_some_and(|value| !(MIB..=4096 * MIB).contains(&value))
        {
            return Err("quota tmp_bytes must be 1 MiB through 4 GiB".into());
        }
        Ok(())
    }
    fn unsupported(&self, capabilities: QuotaCapabilities, backend: &str) -> Result<(), String> {
        let mut missing = Vec::new();
        if self.max_processes.is_some() && !capabilities.aggregate_processes {
            missing.push("max_processes");
        }
        if self.memory_bytes.is_some() && !capabilities.memory {
            missing.push("memory_bytes");
        }
        if self.cpu_millis.is_some() && !capabilities.cpu {
            missing.push("cpu_millis");
        }
        if self.tmp_bytes.is_some() && !capabilities.tmp {
            missing.push("tmp_bytes");
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "backend {backend} cannot enforce requested quota {}; select a backend that enforces it or remove the limit",
                missing.join(", ")
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct QuotaCapabilities {
    pub aggregate_processes: bool,
    pub memory: bool,
    pub cpu: bool,
    pub tmp: bool,
}

/// What the selected backend enforces after admission.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotaReport {
    pub backend: String,
    pub request: QuotaRequest,
    /// Bounds across all concurrent operations, not one operation.
    pub aggregate_processes: Option<u32>,
    /// Bounds for each concurrent operation.
    pub per_operation_memory_bytes: Option<u64>,
    pub per_operation_cpu_millis: Option<u32>,
    pub per_operation_tmp_bytes: Option<u64>,
    /// Worst-case total memory from enforced per-operation bounds.
    pub aggregate_memory_bytes: Option<u64>,
    pub notes: String,
}

impl QuotaReport {
    pub fn refuse(
        request: QuotaRequest,
        backend: &str,
        capabilities: QuotaCapabilities,
    ) -> Result<Self, String> {
        request.validate()?;
        request.unsupported(capabilities, backend)?;
        let aggregate_memory_bytes = match (request.max_processes, request.memory_bytes) {
            (Some(processes), Some(memory)) => Some(u64::from(processes).saturating_mul(memory)),
            _ => None,
        };
        Ok(Self {
            backend: backend.into(),
            request,
            aggregate_processes: request.max_processes,
            per_operation_memory_bytes: request.memory_bytes,
            per_operation_cpu_millis: request.cpu_millis,
            per_operation_tmp_bytes: request.tmp_bytes,
            aggregate_memory_bytes,
            notes: "per-operation limits bound each concurrent operation; aggregate bounds apply to the environment".into(),
        })
    }
}

#[derive(Debug)]
pub struct QuotaPermit {
    ledger: Arc<QuotaLedger>,
    count: u64,
}
impl Drop for QuotaPermit {
    fn drop(&mut self) {
        self.ledger.active.fetch_sub(self.count, Ordering::AcqRel);
    }
}

/// Counts admitted operations. An abandoned permit is released on drop.
#[derive(Debug, Default)]
pub struct QuotaLedger {
    active: AtomicU64,
}
impl QuotaLedger {
    pub fn active(&self) -> u64 {
        self.active.load(Ordering::Acquire)
    }
    pub fn acquire(
        self: &Arc<Self>,
        limit: Option<u32>,
    ) -> Result<QuotaPermit, crate::ExecutionError> {
        let Some(limit) = limit else {
            return Ok(QuotaPermit {
                ledger: self.clone(),
                count: 0,
            });
        };
        let limit = u64::from(limit);
        loop {
            let active = self.active.load(Ordering::Acquire);
            if active >= limit {
                return Err(crate::ExecutionError::Denied(format!(
                    "execution quota reached: {active} of {limit} concurrent operations are active"
                )));
            }
            if self
                .active
                .compare_exchange_weak(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(QuotaPermit {
                    ledger: self.clone(),
                    count: 1,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requested_limits_are_rejected_when_a_backend_cannot_enforce_them() {
        let request = QuotaRequest {
            memory_bytes: Some(64 * MIB),
            ..Default::default()
        };
        assert!(QuotaReport::refuse(request, "bubblewrap", QuotaCapabilities::default()).is_err());
        assert!(
            QuotaReport::refuse(
                request,
                "docker",
                QuotaCapabilities {
                    memory: true,
                    ..Default::default()
                }
            )
            .is_ok()
        );
        let all = QuotaCapabilities {
            aggregate_processes: true,
            memory: true,
            cpu: true,
            tmp: true,
        };
        assert!(
            QuotaReport::refuse(
                QuotaRequest {
                    max_processes: Some(0),
                    ..Default::default()
                },
                "docker",
                all
            )
            .is_err()
        );
        assert!(
            QuotaReport::refuse(
                QuotaRequest {
                    max_processes: Some(17),
                    ..Default::default()
                },
                "docker",
                all
            )
            .is_err()
        );
        assert!(
            QuotaReport::refuse(
                QuotaRequest {
                    cpu_millis: Some(10),
                    ..Default::default()
                },
                "docker",
                all
            )
            .is_err()
        );
        assert!(QuotaRequest::default().is_empty());
    }
    #[test]
    fn ledger_admits_up_to_the_aggregate_limit_and_releases_permits() {
        let ledger = Arc::new(QuotaLedger::default());
        let first = ledger.acquire(Some(2)).unwrap();
        let second = ledger.acquire(Some(2)).unwrap();
        assert!(ledger.acquire(Some(2)).is_err());
        assert_eq!(ledger.active(), 2);
        drop(first);
        let third = ledger.acquire(Some(2)).unwrap();
        drop((second, third));
        assert_eq!(ledger.active(), 0);
        assert!(ledger.acquire(None).is_ok());
    }
    #[test]
    fn aggregate_memory_is_reported_only_when_both_bounds_are_enforced() {
        let capabilities = QuotaCapabilities {
            aggregate_processes: true,
            memory: true,
            ..Default::default()
        };
        let report = QuotaReport::refuse(
            QuotaRequest {
                max_processes: Some(4),
                memory_bytes: Some(64 * MIB),
                ..Default::default()
            },
            "docker",
            capabilities,
        )
        .unwrap();
        assert_eq!(report.aggregate_memory_bytes, Some(256 * MIB));
        let report = QuotaReport::refuse(
            QuotaRequest {
                memory_bytes: Some(64 * MIB),
                ..Default::default()
            },
            "docker",
            capabilities,
        )
        .unwrap();
        assert_eq!(report.aggregate_memory_bytes, None);
    }
}
