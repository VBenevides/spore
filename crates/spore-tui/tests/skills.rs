use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{
    ClientState,
    sections::{self, Kind},
    theme::{ColorMode, Theme, Token},
};

fn theme() -> Theme {
    Theme::new(ColorMode::TrueColor, false)
}

fn skill_output(name: &str, text: &str, kind: &str) -> String {
    json!({
        "name": name,
        "kind": kind,
        "sha256": "sha-leak-000000000000000000000000000000000000000000000000000000000000",
        "text": text,
        "frontmatter": {"name": name, "description": "frontmatter-leak"},
        "model_invocable": true,
        "invocation": "model",
        "untrusted_reference_text": true,
        "authority": "authority-leak"
    })
    .to_string()
}

fn started(sequence: u64, id: &str, name: &str) -> Event {
    Event {
        sequence,
        turn_id: Some("turn".into()),
        kind: EventKind::ToolStarted {
            id: id.into(),
            name: name.into(),
            arguments: json!({"action": "load", "name": "demo"}),
        },
    }
}

fn finished(sequence: u64, id: &str, output: &str, is_error: bool) -> Event {
    Event {
        sequence,
        turn_id: Some("turn".into()),
        kind: EventKind::ToolFinished {
            id: id.into(),
            output: output.into(),
            is_error,
        },
    }
}

fn run(kinds: Vec<EventKind>) -> ClientState {
    let mut state = ClientState::default();
    for (index, kind) in kinds.into_iter().enumerate() {
        state
            .apply(Event {
                sequence: index as u64 + 1,
                turn_id: Some("turn".into()),
                kind,
            })
            .unwrap();
    }
    state
}

fn applied(state: &mut ClientState, event: Event) {
    state.apply(event).unwrap();
}

#[test]
fn resources_skill_load_becomes_a_mint_skill_section() {
    let body = (0..40)
        .map(|index| format!("body line {index} 世界"))
        .collect::<Vec<_>>()
        .join("\n");
    let output = skill_output("demo", &body, "skill");
    let mut state = ClientState::default();
    applied(&mut state, started(1, "tool-1", "resources"));
    applied(&mut state, finished(2, "tool-1", &output, false));

    assert_eq!(state.entries.len(), 1);
    let entry = &state.entries[0];
    assert_eq!(entry.role, "skill");
    assert_eq!(entry.text, format!("demo\n{body}"));
    assert_eq!(entry.tool_id.as_deref(), Some("tool-1"));
    assert_eq!(state.status, "Skill loaded");
    assert_eq!(state.tracked_tools(), 0);
    for leaked in ["sha-leak", "authority-leak", "frontmatter-leak", "sha256"] {
        assert!(!entry.text.contains(leaked), "entry leaked {leaked}");
    }

    let sections = state.sections();
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].kind, Kind::Skill);
    assert_eq!(sections[0].text, entry.text);
    let blocks = state.section_blocks();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].id, "tool:tool-1");

    let theme = theme();
    let preview = sections::lines_with_theme(&sections[0], 40, false, theme);
    assert!(preview[0].to_string().starts_with("█ SKILL demo"));
    assert_eq!(preview[0].style.fg, Some(theme.color(Token::Violet)));
    assert_eq!(preview[0].style.bg, Some(theme.color(Token::SkillBlock)));
    assert_eq!(preview[0].spans[0].content, "█");
    assert_eq!(
        preview[0].spans[0].style.fg,
        Some(theme.color(Token::Violet))
    );
    assert_eq!(
        preview[0].spans[0].style.bg,
        Some(theme.color(Token::SkillBlock))
    );
    assert!(
        preview.len() <= 8,
        "collapsed preview is at most five body rows"
    );
    let preview_text = preview.iter().map(ToString::to_string).collect::<String>();
    for leaked in ["sha-leak", "authority-leak", "frontmatter-leak", "sha256"] {
        assert!(!preview_text.contains(leaked), "preview leaked {leaked}");
    }

    let expanded = sections::lines_with_theme(&sections[0], 80, true, theme);
    assert!(expanded.len() > preview.len());
    let expanded_text = expanded.iter().map(ToString::to_string).collect::<String>();
    assert!(expanded_text.contains("body line 39 世界"));
}

#[test]
fn sequential_skill_loads_keep_separate_sections_in_order() {
    let mut state = ClientState::default();
    applied(&mut state, started(1, "skill-a", "resources"));
    applied(
        &mut state,
        finished(
            2,
            "skill-a",
            &skill_output("alpha", "first body", "skill"),
            false,
        ),
    );
    applied(&mut state, started(3, "skill-b", "resources"));
    applied(
        &mut state,
        finished(
            4,
            "skill-b",
            &skill_output("beta", "second body", "skill"),
            false,
        ),
    );

    let roles: Vec<_> = state
        .entries
        .iter()
        .map(|entry| entry.role.as_str())
        .collect();
    assert_eq!(roles, ["skill", "skill"]);
    assert_eq!(state.entries[0].text, "alpha\nfirst body");
    assert_eq!(state.entries[1].text, "beta\nsecond body");
    let blocks = state.section_blocks();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].id, "tool:skill-a");
    assert_eq!(blocks[1].id, "tool:skill-b");
    assert!(blocks.iter().all(|block| block.section.kind == Kind::Skill));
    assert!(blocks[0].section.text.starts_with("alpha\n"));
    assert!(blocks[1].section.text.starts_with("beta\n"));
}

#[test]
fn prompt_resource_and_failed_loads_stay_tool_or_error_blocks() {
    for kind in ["prompt", "resource"] {
        let output = skill_output("demo", "template text", kind);
        let state = run(vec![
            started(1, "tool-1", "resources").kind,
            finished(2, "tool-1", &output, false).kind,
        ]);
        assert_eq!(state.entries[0].role, "tool", "{kind} stays a tool");
        assert_eq!(state.sections()[0].kind, Kind::Tool);
        // Successful resources results use the normal readable JSON formatter,
        // not the skill-only name/body projection or the raw wire JSON.
        let expected = format!(
            "authority: authority-leak\n\
             frontmatter\n    description: frontmatter-leak\n    name: demo\n\
             invocation: model\n\
             kind: {kind}\n\
             model_invocable: true\n\
             name: demo\n\
             sha256: sha-leak-000000000000000000000000000000000000000000000000000000000000\n\
             text: template text\n\
             untrusted_reference_text: true"
        );
        let (header, body) = state.entries[0].text.split_once('\n').unwrap();
        assert!(header.ends_with(" · completed"));
        assert_eq!(body, expected, "{kind} retains its normalized payload");
        assert_eq!(state.status, "Tool completed");
    }

    let output = skill_output("demo", "body", "skill");
    let state = run(vec![
        started(1, "tool-1", "resources").kind,
        finished(2, "tool-1", &output, true).kind,
    ]);
    assert_eq!(state.entries[0].role, "error");
    assert_eq!(state.sections()[0].kind, Kind::Error);
    assert_eq!(state.status, "Tool failed");
    let (header, body) = state.entries[0].text.split_once('\n').unwrap();
    assert!(header.ends_with(" · failed"));
    assert_eq!(body, output, "failed loads retain their raw error payload");
}

#[test]
fn another_tool_with_skill_shaped_output_stays_a_tool() {
    let output = skill_output("demo", "body", "skill");
    let state = run(vec![
        started(1, "tool-1", "read").kind,
        finished(2, "tool-1", &output, false).kind,
    ]);
    assert_eq!(state.entries[0].role, "tool");
    assert_eq!(state.sections()[0].kind, Kind::Tool);
    assert!(state.entries[0].text.contains("completed"));
    assert_eq!(state.status, "Tool completed");
}

#[test]
fn a_finish_without_a_start_still_creates_a_skill_entry() {
    let output = skill_output("late", "late body", "skill");
    let state = run(vec![finished(1, "orphan", &output, false).kind]);
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].role, "skill");
    assert_eq!(state.entries[0].text, "late\nlate body");
    assert_eq!(state.entries[0].tool_id.as_deref(), Some("orphan"));
    let blocks = state.section_blocks();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].section.kind, Kind::Skill);
    assert_eq!(blocks[0].id, "tool:orphan");
}

#[test]
fn skill_text_is_sanitized_and_bounded() {
    let output = skill_output("de\u{1b}mo", "hello\u{7} \u{1b}[31m世界", "skill");
    let state = run(vec![
        started(1, "tool-1", "resources").kind,
        finished(2, "tool-1", &output, false).kind,
    ]);
    assert_eq!(state.entries[0].role, "skill");
    assert_eq!(state.entries[0].text, "demo\nhello [31m世界");
    let section = &state.sections()[0];
    assert!(!section.text.contains('\u{1b}'));
    let rendered = sections::lines_with_theme(section, 80, true, theme())
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(!rendered.contains('\u{1b}'));

    let long_text = "x".repeat(16_001);
    let output = skill_output("demo", &long_text, "skill");
    assert!(output.len() < 24_000);
    let state = run(vec![
        started(1, "tool-1", "resources").kind,
        finished(2, "tool-1", &output, false).kind,
    ]);
    assert_eq!(
        state.entries[0].role, "tool",
        "text over 16,000 chars is ignored"
    );

    let padded = json!({
        "kind": "skill",
        "name": "demo",
        "text": "body",
        "padding": "x".repeat(30_000)
    })
    .to_string();
    let state = run(vec![
        started(1, "tool-1", "resources").kind,
        finished(2, "tool-1", &padded, false).kind,
    ]);
    assert_eq!(state.entries[0].role, "tool", "oversized output is ignored");

    let output = skill_output(&"n".repeat(65), "body", "skill");
    let state = run(vec![
        started(1, "tool-1", "resources").kind,
        finished(2, "tool-1", &output, false).kind,
    ]);
    assert_eq!(state.entries[0].role, "tool", "overlong name is ignored");
}

#[test]
fn tracked_tool_names_are_bounded_and_reset() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({"session": "s1"}));
    for index in 0..200u64 {
        applied(
            &mut state,
            Event {
                sequence: index + 1,
                turn_id: Some("turn".into()),
                kind: EventKind::ToolStarted {
                    id: format!("tool-{index:03}"),
                    name: if index == 199 { "resources" } else { "read" }.into(),
                    arguments: json!({}),
                },
            },
        );
    }
    assert_eq!(state.tracked_tools(), 128);

    state.submitted("next");
    assert_eq!(state.tracked_tools(), 0);

    applied(&mut state, started(201, "kept", "resources"));
    assert_eq!(state.tracked_tools(), 1);
    state.accept_snapshot(json!({"session": "s1"}));
    assert_eq!(
        state.tracked_tools(),
        1,
        "same session keeps in-flight tools"
    );
    state.accept_snapshot(json!({"session": "s2"}));
    assert_eq!(state.tracked_tools(), 0, "session change clears tools");

    applied(&mut state, started(202, "kept-again", "resources"));
    assert_eq!(state.tracked_tools(), 1);
    state.disconnected();
    assert_eq!(state.tracked_tools(), 0);
}

#[test]
fn snapshot_history_splits_skill_envelopes_into_sections() {
    let mut state = ClientState::default();
    state.accept_snapshot(serde_json::json!({
        "session": "skill-session",
        "messages": [
            {"role":"user","text":"<skill name=\"alpha\" location=\"skills/alpha/SKILL.md\">\nALPHA BODY\n</skill>\n\n<skill name=\"beta\" location=\"skills/beta/SKILL.md\">\nBETA BODY\n</skill>\n\nFix the bug"},
            {"role":"assistant","text":"done"}
        ],
        "delegation":{"enabled":false,"agents":[]},
        "usage":{}
    }));
    let roles: Vec<_> = state
        .entries
        .iter()
        .map(|entry| entry.role.as_str())
        .collect();
    assert_eq!(roles, ["skill", "skill", "user", "assistant"]);
    assert_eq!(state.entries[0].text, "alpha\nALPHA BODY");
    assert_eq!(state.entries[1].text, "beta\nBETA BODY");
    assert_eq!(state.entries[2].text, "Fix the bug");
    assert!(
        !state
            .entries
            .iter()
            .any(|entry| entry.text.contains("<skill"))
    );
}

#[test]
fn snapshot_skill_sections_are_used_without_envelope_text() {
    let mut state = ClientState::default();
    state.accept_snapshot(serde_json::json!({
        "session": "skill-session-2",
        "messages": [
            {"role":"user","text":"Fix the bug","skills":[
                {"name":"alpha","text":"ALPHA BODY"},
                {"name":"beta","text":"BETA BODY"}
            ]}
        ],
        "delegation":{"enabled":false,"agents":[]},
        "usage":{}
    }));
    let roles: Vec<_> = state
        .entries
        .iter()
        .map(|entry| entry.role.as_str())
        .collect();
    assert_eq!(roles, ["skill", "skill", "user"]);
    assert_eq!(state.entries[0].text, "alpha\nALPHA BODY");
    assert_eq!(state.entries[1].text, "beta\nBETA BODY");
    assert_eq!(state.entries[2].text, "Fix the bug");
}

#[test]
fn submitting_a_skill_message_returns_to_the_live_transcript_and_shows_the_section() {
    let mut state = ClientState::default();
    state.pages.text = Some("old page".into());
    state.pages.follow_latest = false;
    state.submitted("asdfad /skill:bug-analysis");
    assert!(!state.page_selected(), "a new turn must leave the old page");
    assert!(state.pages.follow_latest);
    assert!(state.pages.text.is_none());
    state
        .apply(spore_protocol::Event {
            sequence: 1,
            turn_id: None,
            kind: spore_protocol::EventKind::Skill {
                name: "bug-analysis".into(),
                content: "SKILL BODY".into(),
            },
        })
        .unwrap();
    let roles: Vec<_> = state
        .entries
        .iter()
        .map(|entry| entry.role.as_str())
        .collect();
    assert_eq!(roles, ["user", "skill"]);
    let blocks = state.section_blocks();
    assert_eq!(blocks[1].section.kind, spore_tui::sections::Kind::Skill);
    assert!(blocks[1].section.text.contains("SKILL BODY"));
}
