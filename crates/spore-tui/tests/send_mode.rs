//! Send-mode behavior: the deferred queue by default and immediate steering.

use serde_json::json;
use spore_protocol::Command;
use spore_tui::{
    ClientState,
    commands::{Interaction, SendMode},
};

fn busy_state() -> ClientState {
    let mut state = ClientState::default();
    state.ready = true;
    state.busy = true;
    state.active_turn = Some("turn-1".into());
    state.snapshot = json!({"session": "session-1"});
    state
}

fn idle_state() -> ClientState {
    let mut state = ClientState::default();
    state.ready = true;
    state.snapshot = json!({"session": "session-1"});
    state
}

#[test]
fn enter_queues_the_message_while_a_turn_runs() {
    let mut state = busy_state();
    let mut interaction = Interaction::default();
    assert_eq!(interaction.send_mode(), SendMode::Queue);
    let action = interaction
        .submit("run the tests", &mut state)
        .expect("queueing must be accepted");
    assert!(action.is_none(), "queue mode must not send a command");
    assert_eq!(
        state
            .queued
            .iter()
            .map(|queued| queued.text.as_str())
            .collect::<Vec<_>>(),
        ["run the tests"]
    );
    assert!(
        !state.entries.iter().any(|entry| entry.role == "steering"),
        "queued text must not show up as a steering entry"
    );
}

#[test]
fn alt_enter_steers_immediately_while_a_turn_runs() {
    let mut state = busy_state();
    let mut interaction = Interaction::default();
    let action = interaction
        .submit_steer("be brief", &mut state)
        .expect("steering must be accepted")
        .expect("steering must send a command now");
    match action.command {
        Command::Steer(input) => {
            assert_eq!(input.text, "be brief");
            assert_eq!(input.turn_id, "turn-1");
            assert_eq!(input.session, "session-1");
            state
                .apply(spore_protocol::Event {
                    sequence: 1,
                    turn_id: Some("turn-1".into()),
                    kind: spore_protocol::EventKind::SteeringApplied {
                        id: input.id,
                        text: "be brief".into(),
                        prompt_id: 1,
                    },
                })
                .unwrap();
        }
        other => panic!("expected steer, got {other:?}"),
    }
    assert!(state.queued.is_empty(), "steering must not queue");
    let shown: Vec<_> = state
        .entries
        .iter()
        .filter(|entry| entry.role == "steering")
        .collect();
    assert_eq!(
        shown.len(),
        1,
        "steering shows once, before and after the ack"
    );
    assert_eq!(shown[0].text, "be brief");
}

#[test]
fn queue_mode_holds_the_message_until_the_turn_finishes() {
    let mut state = busy_state();
    let mut interaction = Interaction::default();

    let action = interaction.submit("run the tests", &mut state).unwrap();
    assert!(action.is_none(), "queue mode must not send a command");
    assert_eq!(
        state
            .queued
            .iter()
            .map(|queued| queued.text.as_str())
            .collect::<Vec<_>>(),
        ["run the tests"]
    );

    // The queued text is sent as a new prompt once the turn finishes.
    state.busy = false;
    let action = interaction
        .submit(&state.queued.pop_front().unwrap().text, &mut state)
        .unwrap()
        .expect("an idle submission must send a prompt");
    assert!(matches!(action.command, Command::Prompt { .. }));
}

#[test]
fn queue_mode_sends_immediately_when_idle() {
    let mut state = idle_state();
    let mut interaction = Interaction::default();
    assert_eq!(interaction.send_mode(), SendMode::Queue);
    let action = interaction
        .submit("plain prompt", &mut state)
        .unwrap()
        .expect("idle submission must send a prompt");
    assert!(matches!(action.command, Command::Prompt { .. }));
    assert!(state.queued.is_empty());
}

#[test]
fn steer_mode_is_opt_in_and_still_sends_while_busy() {
    let mut state = busy_state();
    let mut interaction = Interaction::default();
    interaction
        .submit("/send-steer always", &mut state)
        .unwrap();
    assert_eq!(interaction.send_mode(), SendMode::Steer);
    let action = interaction
        .submit("steer now", &mut state)
        .unwrap()
        .expect("steer mode must send immediately");
    assert!(matches!(action.command, Command::Steer(_)));
    assert!(state.queued.is_empty());

    interaction
        .submit("/send-queue always", &mut state)
        .unwrap();
    assert_eq!(interaction.send_mode(), SendMode::Queue);
    assert!(
        interaction
            .submit("back to queue", &mut state)
            .unwrap()
            .is_none()
    );
    assert_eq!(state.queued.len(), 1);
}

#[test]
fn steering_mode_falls_back_to_a_prompt_when_idle() {
    let mut state = idle_state();
    let mut interaction = Interaction::default();
    interaction
        .submit("/send-steer always", &mut state)
        .unwrap();
    let action = interaction
        .submit("plain prompt", &mut state)
        .unwrap()
        .expect("idle submission must send a prompt");
    assert!(matches!(action.command, Command::Prompt { .. }));
}
