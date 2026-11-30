use spore_harness::config::Config;
use spore_policy::quota::{MIB, QuotaRequest};

fn with_quota(backend: &str, quota: QuotaRequest) -> Config {
    Config {
        backend: backend.into(),
        container_image: Some("local/runtime:reviewed".into()),
        delegation_enabled: false,
        quota,
        ..Default::default()
    }
}

#[test]
fn unenforceable_quota_dimensions_are_refused_before_launch() {
    let memory = QuotaRequest {
        memory_bytes: Some(64 * MIB),
        ..Default::default()
    };
    for backend in ["none", "bubblewrap"] {
        let error = with_quota(backend, memory)
            .validate()
            .expect_err("confined-memory quota needs a container backend");
        assert!(error.contains("memory_bytes"), "{backend}: {error}");
        assert!(error.contains(backend), "{backend}: {error}");
    }
    for backend in ["docker", "podman"] {
        with_quota(backend, memory).validate().unwrap();
    }
    let tmp = QuotaRequest {
        tmp_bytes: Some(2 * MIB),
        ..Default::default()
    };
    assert!(with_quota("bubblewrap", tmp).validate().is_err());
    assert!(with_quota("docker", tmp).validate().is_ok());
}

#[test]
fn quota_bounds_are_validated_and_defaults_stay_unset() {
    assert!(Config::default().quota.is_empty());
    let too_many = QuotaRequest {
        max_processes: Some(17),
        ..Default::default()
    };
    assert!(with_quota("none", too_many).validate().is_err());
    let zero_processes = QuotaRequest {
        max_processes: Some(0),
        ..Default::default()
    };
    assert!(with_quota("none", zero_processes).validate().is_err());
    let tiny_memory = QuotaRequest {
        memory_bytes: Some(MIB),
        ..Default::default()
    };
    assert!(with_quota("docker", tiny_memory).validate().is_err());
    let allowed = QuotaRequest {
        max_processes: Some(2),
        memory_bytes: Some(256 * MIB),
        cpu_millis: Some(500),
        tmp_bytes: Some(32 * MIB),
    };
    assert!(with_quota("docker", allowed).validate().is_ok());
    assert!(
        with_quota(
            "none",
            QuotaRequest {
                max_processes: Some(2),
                ..Default::default()
            }
        )
        .validate()
        .is_ok()
    );
    let restored: Config =
        serde_json::from_value(serde_json::to_value(with_quota("docker", allowed)).unwrap())
            .unwrap();
    assert_eq!(restored.quota, allowed);
}

#[test]
fn reported_quota_bounds_match_the_selected_backend() {
    let quota = QuotaRequest {
        max_processes: Some(3),
        memory_bytes: Some(128 * MIB),
        cpu_millis: Some(750),
        tmp_bytes: Some(16 * MIB),
    };
    let capabilities = spore_policy::quota::QuotaCapabilities {
        aggregate_processes: true,
        memory: true,
        cpu: true,
        tmp: true,
    };
    let report = spore_policy::quota::QuotaReport::refuse(quota, "docker", capabilities).unwrap();
    assert_eq!(report.aggregate_processes, Some(3));
    assert_eq!(report.aggregate_memory_bytes, Some(384 * MIB));
    assert_eq!(report.per_operation_cpu_millis, Some(750));
    assert_eq!(report.backend, "docker");
    let limited = spore_policy::quota::QuotaReport::refuse(
        QuotaRequest {
            max_processes: Some(2),
            ..Default::default()
        },
        "bubblewrap",
        spore_policy::quota::QuotaCapabilities {
            aggregate_processes: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(limited.aggregate_memory_bytes, None);
    assert_eq!(limited.per_operation_memory_bytes, None);
}
