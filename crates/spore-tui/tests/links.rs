use ratatui::{Terminal, backend::TestBackend, style::Modifier};
use serde_json::json;
use spore_tui::{
    ClientState, Editor, Entry,
    sections::{Kind, Section, render_with_images},
};
use std::path::Path;

fn render(text: &str, width: usize) -> spore_tui::sections::RenderOutput {
    render_with_images(
        &Section {
            kind: Kind::Assistant,
            text: text.into(),
            images: Vec::new(),
        },
        width,
        true,
        true,
        Some(Path::new("/workspace/project")),
        None,
        false,
    )
}

#[test]
fn bold_citation_with_code_label_renders_an_absolute_copy_target() {
    let output = render(
        "Created **[`.agent-work/CODE_ANALYSIS-2.md`](.agent-work/CODE_ANALYSIS-2.md)**.",
        160,
    );
    let text = output
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains(
            ".agent-work/CODE_ANALYSIS-2.md (/workspace/project/.agent-work/CODE_ANALYSIS-2.md)"
        ),
        "{text}"
    );
    assert!(!text.contains("**") && !text.contains("`]("), "{text}");
    assert!(
        output
            .lines
            .iter()
            .flat_map(|l| &l.spans)
            .any(|s| s.content.contains("CODE_ANALYSIS-2.md")
                && s.style.add_modifier.contains(Modifier::UNDERLINED))
    );
    assert!(!output.links.is_empty());
    assert!(
        output
            .links
            .iter()
            .all(|l| l.target == "/workspace/project/.agent-work/CODE_ANALYSIS-2.md")
    );
}

#[test]
fn paths_with_parentheses_and_fragments_are_preserved_and_normalized() {
    let output = render("[report](./docs/../report(2).md#results)", 160);
    assert!(
        output
            .links
            .iter()
            .all(|l| l.target == "/workspace/project/report(2).md#results")
    );
    assert!(!output.links.is_empty());
    assert!(output.lines.iter().any(|l| {
        l.to_string()
            .contains("report (/workspace/project/report(2).md#results)")
    }));
}

#[test]
fn url_destinations_are_not_rewritten_and_code_is_not_clickable() {
    let url = "https://example.com/report?q=1#part";
    let output = render(
        &format!("[web]({url})\n`[literal](file.md)`\n```md\n[code](other.md)\n```"),
        160,
    );
    assert!(!output.links.is_empty());
    assert!(output.links.iter().all(|l| l.target == url));
    assert!(
        output
            .lines
            .iter()
            .any(|l| l.to_string().contains("[literal](file.md)"))
    );
    assert!(
        output
            .lines
            .iter()
            .any(|l| l.to_string().contains("[code](other.md)"))
    );
}

#[test]
fn wrapped_unicode_link_ranges_match_the_visible_cells() {
    let output = render("Prefix [界界](./文件/report.md) suffix", 18);
    assert!(output.links.len() >= 2);
    for link in &output.links {
        assert_eq!(link.target, "/workspace/project/文件/report.md");
        assert!(link.column >= 2);
        assert!(link.column + link.width <= 18);
        assert!(link.line < output.lines.len());
        assert!(link.width > 0);
    }
}

#[test]
fn visible_link_hits_follow_scrolling_and_clear_on_the_next_frame() {
    let mut state = ClientState::default();
    state.snapshot = json!({"workspace":"/workspace/project", "session":"test"});
    state.entries.push(Entry {
        role: "assistant".into(),
        text: "[report](./report.md)\n".to_owned() + &"later line\n".repeat(45),
        turn: None,
        tool_id: None,
        images: Vec::new(),
    });
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let editor = Editor::default();
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
        .unwrap();
    let targets = |state: &ClientState| -> Vec<(u16, u16, String)> {
        (0..24)
            .flat_map(|y| {
                (0..80).filter_map(move |x| state.link_target_at(x, y).map(|target| (x, y, target)))
            })
            .collect()
    };
    assert!(
        targets(&state).is_empty(),
        "offscreen links must not be clickable"
    );
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, u16::MAX))
        .unwrap();
    let hits = targets(&state);
    assert!(!hits.is_empty(), "the link should be visible at the top");
    assert!(
        hits.iter()
            .all(|(_, _, target)| target == "/workspace/project/report.md")
    );
    let buffer = terminal.backend().buffer();
    assert!(
        hits.iter()
            .any(|(x, y, _)| buffer[(*x, *y)].symbol() == "r"),
        "hits must align with rendered link cells"
    );
    terminal
        .draw(|frame| spore_tui::ui::draw(frame, &state, &editor, 0))
        .unwrap();
    assert!(
        targets(&state).is_empty(),
        "old hits must be cleared after scrolling"
    );
}
