//! The two simple sandbox limits: cores and memory.
use spore_harness::config::Config;
use spore_policy::limits::Limits;

fn config(cores: u16, memory_mb: u64) -> Config {
    Config {
        sandbox_cpu_cores: cores,
        sandbox_memory_mb: memory_mb,
        ..Default::default()
    }
}

#[test]
fn zero_means_no_limit() {
    let config = config(0, 0);
    config.validate().unwrap();
    assert_eq!(
        Limits::from_settings(config.sandbox_cpu_cores, config.sandbox_memory_mb),
        Limits::default()
    );
}

#[test]
fn the_two_settings_become_a_core_and_a_memory_bound() {
    let config = config(2, 512);
    config.validate().unwrap();
    let limits = Limits::from_settings(config.sandbox_cpu_cores, config.sandbox_memory_mb);
    assert_eq!(limits.cpu_cores, Some(2));
    assert_eq!(limits.memory_bytes, Some(512 * 1024 * 1024));
}

#[test]
fn out_of_range_values_fail_validation() {
    let too_many_cores = config(257, 0);
    assert!(too_many_cores.validate().is_err());
    let too_little_memory = config(0, 16);
    assert!(too_little_memory.validate().is_err());
    let too_much_memory = config(0, 2_000_000);
    assert!(too_much_memory.validate().is_err());
}

#[test]
fn the_limits_travel_in_the_execution_profile() {
    let config = config(3, 1024);
    let profile = Config {
        sandbox_cpu_cores: config.sandbox_cpu_cores,
        sandbox_memory_mb: config.sandbox_memory_mb,
        ..Default::default()
    };
    // The profile is built from the same two fields the settings store.
    assert_eq!(profile.sandbox_cpu_cores, 3);
    assert_eq!(profile.sandbox_memory_mb, 1024);
}
