use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use spore_protocol::ApprovalRequest;
use spore_tui::components::{approval_choice_at, approval_choice_rect, draw_approval};
use spore_tui::theme::Theme;
use spore_tui::{APPROVAL_CHOICES, approval_decision};

fn request(arguments: serde_json::Value) -> ApprovalRequest {
    serde_json::from_value(serde_json::json!({
        "session": "S1",
        "id": "call-1",
        "digest": "abc",
        "name": "bash",
        "arguments": arguments,
    }))
    .unwrap()
}

fn render(cursor: usize, request: &ApprovalRequest, width: u16, height: u16) -> (String, Rect) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let mut rect = Rect::default();
    terminal
        .draw(|frame| rect = draw_approval(frame, request, cursor, Theme::current(true)))
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    let rows = (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (rows, rect)
}

#[test]
fn the_modal_names_the_tool_arguments_and_every_choice() {
    let (rows, _) = render(
        0,
        &request(serde_json::json!({"command": "cargo test"})),
        100,
        30,
    );
    for expected in ["Approval required", "bash", "Arguments", "cargo test"] {
        assert!(rows.contains(expected), "{expected}: {rows}");
    }
    for choice in APPROVAL_CHOICES {
        assert!(rows.contains(choice), "{choice}: {rows}");
    }
}

#[test]
fn arguments_show_lines_and_hide_sensitive_fields() {
    let (rows, _) = render(
        0,
        &request(serde_json::json!({
            "command": "echo \"one\"\necho two",
            "content": "abc",
            "api_token": "private-value",
        })),
        80,
        30,
    );
    assert!(rows.contains("command: echo \"one\""));
    assert!(
        rows.lines()
            .any(|line| line.contains("echo two") && !line.contains("echo \"one\""))
    );
    assert!(rows.contains("content: 3 bytes"));
    assert!(rows.contains("api_token: [redacted]"));
    assert!(!rows.contains("private-value"));
}

#[test]
fn the_highlight_moves_with_the_cursor() {
    for (cursor, expected) in APPROVAL_CHOICES.iter().enumerate() {
        let (rows, _) = render(cursor, &request(serde_json::json!({})), 100, 30);
        assert_eq!(rows.matches('▸').count(), 1, "one highlight: {rows}");
        let marked = rows.lines().find(|row| row.contains('▸')).unwrap();
        assert!(marked.contains(expected), "cursor {cursor}: {rows}");
    }
}

#[test]
fn long_arguments_wrap_and_clip_inside_the_modal() {
    let long = "x".repeat(2000);
    let (rows, rect) = render(0, &request(serde_json::json!({"command": long})), 80, 30);
    assert!(rows.contains('…'), "{rows}");
    assert!(rect.bottom() <= 30 && rect.right() <= 80);
    for choice in APPROVAL_CHOICES {
        assert!(rows.contains(choice), "choices stay visible: {rows}");
    }
}

#[test]
fn a_small_terminal_does_not_panic() {
    for (width, height) in [(1, 1), (10, 4), (20, 8), (40, 10)] {
        render(
            1,
            &request(serde_json::json!({"command": "ls -la"})),
            width,
            height,
        );
    }
}

#[test]
fn a_click_selects_the_choice_row_under_the_pointer() {
    let (_, rect) = render(0, &request(serde_json::json!({"command": "ls"})), 100, 30);
    for index in 0..APPROVAL_CHOICES.len() {
        let row = approval_choice_rect(rect, index).unwrap();
        assert_eq!(approval_choice_at(rect, row.x, row.y), Some(index));
        assert_eq!(
            approval_choice_at(rect, row.right() - 1, row.y),
            Some(index)
        );
    }
    let first = approval_choice_rect(rect, 0).unwrap();
    assert_eq!(approval_choice_at(rect, first.x, first.y - 1), None);
    assert_eq!(
        approval_choice_at(rect, rect.x.saturating_sub(1), first.y),
        None
    );
    assert_eq!(approval_choice_at(rect, rect.right(), first.y), None);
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
