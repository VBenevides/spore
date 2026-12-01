use spore_protocol::ApprovalRequest;
use spore_tui::components::approval_prompt;
use spore_tui::theme::Theme;
use spore_tui::{APPROVAL_CHOICES, approval_decision};

fn request() -> ApprovalRequest {
    serde_json::from_value(serde_json::json!({
        "session": "S1",
        "id": "call-1",
        "digest": "abc",
        "name": "bash",
        "arguments": {"command": "cargo test"},
    }))
    .unwrap()
}

fn text(cursor: usize) -> String {
    approval_prompt(&request(), cursor, 120, Theme::current(true))
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_prompt_names_the_tool_and_shows_three_choices() {
    let rendered = text(0);
    assert!(rendered.contains("Approve bash?"), "{rendered}");
    assert!(rendered.contains("cargo test"), "{rendered}");
    for choice in APPROVAL_CHOICES {
        assert!(rendered.contains(choice), "{rendered}");
    }
}

#[test]
fn the_highlight_moves_with_the_cursor() {
    for (cursor, expected) in APPROVAL_CHOICES.iter().enumerate() {
        let rendered = text(cursor);
        assert!(
            rendered.contains(&format!("▶ [{expected}]")),
            "cursor {cursor}: {rendered}"
        );
        assert_eq!(
            rendered.matches('▶').count(),
            1,
            "one highlight: {rendered}"
        );
    }
}

#[test]
fn a_click_column_selects_the_choice_under_the_pointer() {
    use spore_tui::components::approval_choice_at;

    // Widths follow the rendered row: "▶ [Allow once]  [Allow and remember]  [Deny]".
    assert_eq!(
        approval_choice_at(0, 0),
        Some(0),
        "the marker column belongs to the first choice"
    );
    assert_eq!(approval_choice_at(6, 0), Some(0));
    let second = 2 + "Allow once".len() + 2 + 2;
    assert_eq!(approval_choice_at(second as u16, 0), Some(1));
    let third = second + "Allow and remember".len() + 2 + 2;
    assert_eq!(approval_choice_at(third as u16, 0), Some(2));
    assert_eq!(
        approval_choice_at(200, 0),
        None,
        "the gap and the edge select nothing"
    );
    assert_eq!(
        approval_choice_at(second as u16, 1),
        Some(1),
        "the marker shifts the widths"
    );
}

#[test]
fn choices_map_to_the_approve_flags_and_an_unknown_position_denies() {
    assert_eq!(approval_decision(0), (true, false));
    assert_eq!(approval_decision(1), (true, true));
    assert_eq!(approval_decision(2), (false, false));
    assert_eq!(
        approval_decision(9),
        (false, false),
        "a stale cursor denies instead of allowing"
    );
}
