use spore_tui::{
    sections::{Kind, Section, lines_with_theme},
    theme::{ColorMode, Theme, Token},
};

fn theme() -> Theme {
    Theme::new(ColorMode::TrueColor, false)
}

fn markdown(text: &str) -> Vec<ratatui::text::Line<'static>> {
    lines_with_theme(
        &Section {
            kind: Kind::Assistant,
            text: text.into(),
            images: Vec::new(),
        },
        72,
        true,
        theme(),
    )
}

#[test]
fn headings_lists_quotes_and_links_get_distinct_styles() {
    let rendered = markdown("# Plan\n- first\n- second\n> note\nSee [docs](https://example.com).");
    let text = rendered.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert!(text[0].contains("Plan") && !text[0].contains("# Plan"));
    assert!(text[1].contains("• first"));
    assert!(text[3].contains("note") && text[3].contains('▎'));
    let link = rendered
        .iter()
        .find(|line| line.to_string().contains("docs"))
        .unwrap();
    assert!(
        link.spans
            .iter()
            .any(|span| span.content.starts_with("See "))
    );
    assert!(link.spans.iter().any(|span| {
        span.content == "docs"
            && span
                .style
                .add_modifier
                .contains(ratatui::style::Modifier::UNDERLINED)
    }));
    assert!(link.to_string().contains("https://example.com"));
}

#[test]
fn fences_label_their_language_and_keep_signs_without_edit_colors() {
    let theme = theme();
    let rendered = markdown("```diff\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-old\n+new\n```");
    let text = rendered.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert!(text.iter().any(|line| line.contains("``` diff")));
    let removed = rendered
        .iter()
        .find(|line| line.to_string().trim_start_matches(['█', ' ']).trim() == "-old")
        .unwrap();
    let added = rendered
        .iter()
        .find(|line| line.to_string().trim_start_matches(['█', ' ']).trim() == "+new")
        .unwrap();
    assert_eq!(removed.style.fg, Some(theme.color(Token::Text)));
    assert_eq!(added.style.fg, Some(theme.color(Token::Text)));
    assert!(text.iter().any(|line| line.contains("@@ -1 +1 @@")));
    assert!(!text.iter().any(|line| line.contains("``` diff dif")));
}

#[test]
fn inline_code_is_highlighted_without_losing_surrounding_text() {
    let rendered = markdown("Run `cargo test` before you commit.");
    let line = &rendered[0];
    assert!(
        line.to_string()
            .contains("Run cargo test before you commit.")
    );
    assert!(
        line.spans
            .iter()
            .any(|span| { span.content == "cargo test" && span.style.bg.is_none() })
    );
}
