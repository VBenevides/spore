use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;
use spore_protocol::{Event, EventKind, Page};
use spore_tui::{ClientState, Editor, sections::Kind};
#[test]
fn timer_follows_the_answer_once_without_becoming_a_model_message() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session":"one","messages":[],"page_count":0}));
    state.submitted("prompt");
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::PageState {
                page: Page {
                    index: 0,
                    prompt_id: 2,
                    archived: Some(false),
                    favorite: false,
                    detached: false,
                },
                total: 1,
            },
        ),
        (
            3,
            EventKind::TurnFinished {
                text: "answer".into(),
                status: "completed".into(),
                prompt_id: Some(2),
                elapsed_ms: Some(3_661_999),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    let sections = state.sections();
    assert_eq!(sections.iter().filter(|s| s.kind == Kind::Timer).count(), 1);
    assert_eq!(sections.last().unwrap().kind, Kind::Timer);
    assert!(sections[sections.len() - 2].text.contains("answer"));
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|f| spore_tui::ui::draw(f, &state, &Editor::default(), 0))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect::<String>();
    assert_eq!(text.matches("[request-timer]").count(), 1);
    assert_eq!(text.matches("Elapsed - 01h 01m 01s").count(), 1);
    assert!(!text.contains("Time taken:"));
}
#[test]
fn bounded_live_history_retains_the_terminal_timer_instead_of_the_first_blocks() {
    let mut state = ClientState::default();
    for _ in 0..200 {
        state.entries.push(spore_tui::Entry {
            role: "tool".into(),
            text: "tool output".into(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
    }
    state.entries.push(spore_tui::Entry {
        role: "timer".into(),
        text: "Elapsed - 00h 00m 01s".into(),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    let sections = state.sections();
    assert_eq!(sections.len(), 128);
    assert_eq!(sections.last().unwrap().kind, Kind::Timer);
}
#[test]
fn live_clock_uses_server_samples_without_rewinding_or_restarting_after_finish() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut activity = spore_tui::activity::Activity::default();
    activity.start(now);
    activity.sample(Duration::from_secs(5), now + Duration::from_secs(1));
    assert_eq!(
        activity.elapsed(now + Duration::from_secs(2)),
        Duration::from_secs(6)
    );
    activity.sample(Duration::from_secs(4), now + Duration::from_secs(2));
    activity.finish(now + Duration::from_secs(2));
    activity.sample(Duration::from_secs(99), now + Duration::from_secs(3));
    assert_eq!(
        activity.elapsed(now + Duration::from_secs(10)),
        Duration::from_secs(6)
    );
}
#[test]
fn legacy_duration_is_absent_and_model_captions_do_not_mint_metadata() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session":"one","messages":[{"role":"assistant","text":"[request-timer] model caption"}]}));
    assert!(!state.sections().iter().any(|s| s.kind == Kind::Timer));
    let legacy = json!({"event":"turn_finished","data":{"text":"done","status":"completed"}});
    assert!(matches!(
        serde_json::from_value::<EventKind>(legacy).unwrap(),
        EventKind::TurnFinished {
            elapsed_ms: None,
            ..
        }
    ));
}
#[test]
fn timer_carries_output_tokens_and_context_growth() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({
        "session":"one",
        "messages":[],
        "page_count":0,
        "context_used":10_000,
    }));
    state.submitted("prompt");
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::PageState {
                page: Page {
                    index: 0,
                    prompt_id: 1,
                    archived: Some(false),
                    favorite: false,
                    detached: false,
                },
                total: 1,
            },
        ),
        (
            3,
            EventKind::Usage {
                input_tokens: 10_000,
                output_tokens: 1_200,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
        ),
        (
            4,
            EventKind::Usage {
                input_tokens: 12_000,
                output_tokens: 1_200,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
        ),
        (
            5,
            EventKind::TurnFinished {
                text: "answer".into(),
                status: "completed".into(),
                prompt_id: Some(1),
                elapsed_ms: Some(105_000),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    let timer = state
        .sections()
        .into_iter()
        .find(|section| section.kind == Kind::Timer)
        .unwrap();
    assert_eq!(
        timer.text,
        "Elapsed - 00h 01m 45s · 2.4k output tokens (+2k context tokens)"
    );
}
#[test]
fn timer_without_usage_keeps_the_elapsed_line_alone() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session":"one","messages":[],"page_count":0}));
    state.submitted("prompt");
    for (sequence, kind) in [
        (1, EventKind::TurnStarted),
        (
            2,
            EventKind::PageState {
                page: Page {
                    index: 0,
                    prompt_id: 1,
                    archived: Some(false),
                    favorite: false,
                    detached: false,
                },
                total: 1,
            },
        ),
        (
            3,
            EventKind::TurnFinished {
                text: "answer".into(),
                status: "completed".into(),
                prompt_id: Some(1),
                elapsed_ms: Some(105_000),
            },
        ),
    ] {
        state
            .apply(Event {
                sequence,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    let timer = state
        .sections()
        .into_iter()
        .find(|section| section.kind == Kind::Timer)
        .unwrap();
    assert_eq!(timer.text, "Elapsed - 00h 01m 45s");
}
