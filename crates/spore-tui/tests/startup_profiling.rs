use serde_json::json;
use spore_tui::{
    ClientState,
    commands::{Interaction, Mode, PickerKind},
    profiling::{self, Outcome, Startup, WARNING_AFTER},
};
use std::time::{Duration, Instant};

#[test]
fn profiling_shows_the_latest_attempt_and_its_safe_step_timings() {
    let start = Instant::now() - WARNING_AFTER - Duration::from_secs(1);
    let mut startup = Startup::new(start, None);
    assert!(startup.warn(Instant::now()));
    assert!(!startup.warn(Instant::now()));
    let profile = startup
        .finish(
            Outcome::Ready,
            &json!({"startup_steps": [["Provider setup", 1800], ["secret endpoint", 42]]}),
        )
        .unwrap();
    assert!(startup.finish(Outcome::Failed, &json!(null)).is_none());
    let mut interaction = Interaction::default();
    interaction.latest_startup = Some(profile);
    assert!(
        interaction
            .submit("/profiling", &mut ClientState::default())
            .unwrap()
            .is_none()
    );
    let Mode::Picker(picker) = &interaction.mode else {
        panic!("expected profiling picker")
    };
    assert!(picker.kind == PickerKind::Profiling);
    let details = picker.items[0].startup_details().unwrap().join("\n");
    assert!(details.contains("Ready after warning"));
    assert!(details.contains("Provider setup: 1.800 s"));
    assert!(!details.contains("secret endpoint"));
    assert!(interaction.choose().is_none());
    assert!(
        matches!(interaction.mode, Mode::Picker(ref picker) if picker.kind == PickerKind::ProfilingDetails)
    );
}

#[test]
fn history_keeps_twenty_attempts_and_records_failures() {
    let directory = tempfile::tempdir().unwrap();
    let now = Instant::now();
    for index in (0..25).rev() {
        let mut startup = Startup::new(
            now - Duration::from_secs(index),
            Some(directory.path().into()),
        );
        startup.save_outcome(if index == 0 {
            Outcome::Failed
        } else {
            Outcome::Cancelled
        });
    }
    let profiles = profiling::load(directory.path());
    assert_eq!(profiles.len(), 20);
    assert!(profiles[0].label().ends_with("Failed"));
    assert!(profiles[1].label().ends_with("Cancelled"));
    assert!(
        profiles[0]
            .details()
            .iter()
            .any(|line| line == "No server timings received")
    );
    assert_eq!(
        std::fs::read_dir(directory.path().join("startup-profiles"))
            .unwrap()
            .count(),
        20
    );
}
