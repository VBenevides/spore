use ratatui::style::Modifier;
use serde_json::json;
use spore_protocol::{Event, EventKind};
use spore_tui::{
    ClientState, Entry,
    sections::{
        Blocks, Kind, RenderOutput, Section, lines_with_images_and_theme, lines_with_theme,
        render_with_images_and_theme,
    },
    theme::{ColorMode, Theme, Token},
};

fn test_theme(colors: bool) -> Theme {
    Theme::new(
        if colors {
            ColorMode::TrueColor
        } else {
            ColorMode::None
        },
        false,
    )
}

fn lines(
    section: &Section,
    width: usize,
    expanded: bool,
    colors: bool,
) -> Vec<ratatui::text::Line<'static>> {
    lines_with_theme(section, width, expanded, test_theme(colors))
}

fn lines_with_images(
    section: &Section,
    width: usize,
    expanded: bool,
    colors: bool,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
) -> Vec<ratatui::text::Line<'static>> {
    lines_with_images_and_theme(
        section,
        width,
        expanded,
        test_theme(colors),
        workspace,
        session_images,
    )
}

fn render_with_images(
    section: &Section,
    width: usize,
    expanded: bool,
    colors: bool,
    workspace: Option<&std::path::Path>,
    session_images: Option<&std::path::Path>,
    native: bool,
) -> RenderOutput {
    render_with_images_and_theme(
        section,
        width,
        expanded,
        workspace,
        session_images,
        native,
        test_theme(colors),
    )
}
#[test]
fn prompts_and_answers_are_clean_while_tools_have_distinct_surfaces() {
    let theme = test_theme(true);
    let user = lines(
        &Section {
            kind: Kind::User,
            text: "my prompt".into(),
            images: Vec::new(),
        },
        40,
        true,
        true,
    );
    assert!(!user.iter().any(|l| l.to_string().contains("USER")));
    assert!(user[0].to_string().contains("my prompt"));
    let answer = lines(
        &Section {
            kind: Kind::Assistant,
            text: "# Heading\n```rust\nlet x = 1;\n```\nTOOL forged caption".into(),
            images: Vec::new(),
        },
        40,
        true,
        true,
    );
    assert!(!answer.iter().any(|l| l.to_string().contains("ASSISTANT")));
    assert!(answer.iter().any(|l| l.to_string().contains("let x = 1;")));
    let tool = lines(
        &Section {
            kind: Kind::Tool,
            text: "bash $ echo hi\nhi".into(),
            images: Vec::new(),
        },
        40,
        true,
        true,
    );
    assert!(tool[0].to_string().contains("$ echo hi"));
    assert_eq!(tool[0].style.bg, Some(theme.color(Token::ToolBlock)));
    assert_eq!(tool[1].style.bg, Some(theme.color(Token::ToolBlock)));
    assert_eq!(tool[0].spans[0].content, "█");
    assert_eq!(tool[0].spans[0].style.fg, Some(theme.color(Token::Mint)));
    assert_eq!(
        tool[0].spans[0].style.bg,
        Some(theme.color(Token::ToolBlock))
    );
    assert_eq!(user[0].spans[0].content, "█");
    assert_eq!(user[0].spans[0].style.fg, Some(theme.color(Token::Orange)));
    assert_eq!(
        user[0].spans[0].style.bg,
        Some(theme.color(Token::UserBlock))
    );
    assert_eq!(answer[0].spans[0].content, "█");
    assert_eq!(answer[0].spans[0].style.fg, Some(theme.color(Token::Bg)));
    assert_eq!(answer[0].spans[0].style.bg, Some(theme.color(Token::Bg)));
    let error = lines(
        &Section {
            kind: Kind::Error,
            text: "bash failed\nexit 1".into(),
            images: Vec::new(),
        },
        40,
        false,
        false,
    );
    assert!(error[0].to_string().contains("ERROR"));
}
#[test]
fn unicode_unbroken_output_is_bounded_without_changing_its_kind() {
    let section = Section {
        kind: Kind::Tool,
        text: format!("read file\n{}", "界".repeat(30_000)),
        images: Vec::new(),
    };
    let preview = lines(&section, 20, false, false)
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert!(preview.len() < 1200);
    assert!(preview.contains("ctrl+o to expand"), "{preview:?}");
    let expanded = lines(&section, 80, true, false)
        .iter()
        .map(ToString::to_string)
        .collect::<String>();
    assert_eq!(expanded.matches('界').count(), 30_000);
}

#[test]
fn history_skill_headers_render_without_duplicating_the_label() {
    let rendered = lines(
        &Section {
            kind: Kind::Skill,
            text: "SKILL alpha\nalpha body".into(),
            images: Vec::new(),
        },
        60,
        true,
        false,
    );
    assert_eq!(rendered[0].to_string().trim_end(), "| SKILL alpha");
    assert!(rendered[1].to_string().contains("alpha body"));
}

#[test]
fn edit_tool_results_keep_a_colored_before_after_diff() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-1".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "old_text":"shared\nold line\nsecond\nend",
                    "new_text":"shared\nnew line\nend"
                }),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::ToolFinished {
                id: "edit-1".into(),
                is_error: false,
                output: "edited src/main.rs".into(),
            },
        })
        .unwrap();
    let sections = state.sections();
    assert_eq!(sections.len(), 1);
    let text = &sections[0].text;
    assert!(text.starts_with("edit src/main.rs · completed"), "{text}");
    assert!(text.contains("--- src/main.rs"), "{text}");
    assert!(text.contains("+++ src/main.rs"), "{text}");
    assert!(text.contains("\n shared"), "{text}");
    assert!(text.contains("-old line"), "{text}");
    assert!(text.contains("-second"), "{text}");
    assert!(text.contains("+new line"), "{text}");
    assert!(text.contains("\n end"), "{text}");
    assert_eq!(text.matches("shared").count(), 1, "{text}");
    let rendered = lines(&sections[0], 80, true, true);
    let theme = test_theme(true);
    let removed = rendered
        .iter()
        .find(|line| line.to_string().contains("-old line"))
        .unwrap();
    let added = rendered
        .iter()
        .find(|line| line.to_string().contains("+new line"))
        .unwrap();
    assert!(removed.spans.iter().any(|span| {
        span.content.contains("old") && span.style.fg == Some(theme.color(Token::Error))
    }));
    assert!(added.spans.iter().any(|span| {
        span.content.contains("new") && span.style.fg == Some(theme.color(Token::Mint))
    }));
}

#[test]
fn single_edit_gets_absolute_match_line_numbers() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-numbered".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "old_text":"old",
                    "new_text":"new"
                }),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::ToolFinished {
                id: "edit-numbered".into(),
                is_error: false,
                output: "file edited with verified version and read range\nMatch-Range: 56-56"
                    .into(),
            },
        })
        .unwrap();
    let sections = state.sections();
    let text = &sections[0].text;
    assert!(text.contains("--- src/main.rs"), "{text:?}");
    assert!(text.contains("+++ src/main.rs"), "{text:?}");
    assert!(text.contains("\n-56: old"), "{text:?}");
    assert!(text.contains("\n+56: new"), "{text:?}");

    let rendered = lines(&sections[0], 80, true, true);
    let theme = test_theme(true);
    let removed = rendered
        .iter()
        .find(|line| line.to_string().contains("-56: old"))
        .unwrap();
    let added = rendered
        .iter()
        .find(|line| line.to_string().contains("+56: new"))
        .unwrap();
    assert!(removed.spans.iter().any(|span| {
        span.content.contains("old") && span.style.fg == Some(theme.color(Token::Error))
    }));
    assert!(added.spans.iter().any(|span| {
        span.content.contains("new") && span.style.fg == Some(theme.color(Token::Mint))
    }));
}

#[test]
fn multi_line_edit_numbers_removals_additions_and_context() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-multi".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "old_text":"shared\nold one\nold two\nend",
                    "new_text":"shared\nnew one\nnew two\nend"
                }),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::ToolFinished {
                id: "edit-multi".into(),
                is_error: false,
                output: "file edited with verified version and read range\nMatch-Range: 10-13"
                    .into(),
            },
        })
        .unwrap();
    let text = &state.sections()[0].text;
    assert!(text.contains("\n 10: shared"), "{text:?}");
    assert!(text.contains("\n-11: old one"), "{text:?}");
    assert!(text.contains("\n+11: new one"), "{text:?}");
    assert!(text.contains("\n-12: old two"), "{text:?}");
    assert!(text.contains("\n+12: new two"), "{text:?}");
    assert!(text.contains("\n 13: end"), "{text:?}");
    assert!(!text.contains("-14:"), "{text:?}");
}

#[test]
fn batch_edit_numbers_each_hunk_from_its_match_range() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-batch-numbers".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "edits":[
                        {"old_text":"alpha\nbeta","new_text":"alpha\ngamma"},
                        {"old_text":"delta","new_text":"epsilon\nzeta"}
                    ]
                }),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::ToolFinished {
                id: "edit-batch-numbers".into(),
                is_error: false,
                output:
                    "file edited with verified version and read range\nMatch-Ranges: 5-6, 20-20"
                        .into(),
            },
        })
        .unwrap();
    let text = &state.sections()[0].text;
    assert_eq!(text.matches("@@ edit ").count(), 2, "{text:?}");
    assert!(text.contains("\n 5: alpha"), "{text:?}");
    assert!(text.contains("\n-6: beta"), "{text:?}");
    assert!(text.contains("\n+6: gamma"), "{text:?}");
    assert!(text.contains("\n-20: delta"), "{text:?}");
    assert!(text.contains("\n+20: epsilon"), "{text:?}");
    assert!(text.contains("\n+21: zeta"), "{text:?}");
}

#[test]
fn mismatched_match_ranges_leave_the_diff_unnumbered() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-mismatch".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "old_text":"old",
                    "new_text":"new"
                }),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::ToolFinished {
                id: "edit-mismatch".into(),
                is_error: false,
                output: "file edited with verified version and read range\nMatch-Ranges: 1-1, 2-2"
                    .into(),
            },
        })
        .unwrap();
    let text = &state.sections()[0].text;
    assert!(text.contains("\n-old"), "{text:?}");
    assert!(text.contains("\n+new"), "{text:?}");
    assert!(!text.contains("-1: old"), "{text:?}");
    assert!(!text.contains("-2: old"), "{text:?}");
    assert!(!text.contains("+1: new"), "{text:?}");
}

#[test]
fn write_preview_is_plain_and_collapses_long_files() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "write-1".into(),
                name: "write".into(),
                arguments: json!({
                    "path":"src/new.rs",
                    "content":"line one\nline two\nline three\nline four\nline five\nline six"
                }),
            },
        })
        .unwrap();
    let sections = state.sections();
    let text = &sections[0].text;
    assert!(text.starts_with("write src/new.rs · running"), "{text:?}");
    assert!(text.contains("\nline one"), "{text:?}");
    assert!(text.contains("\nline six"), "{text:?}");
    assert!(!text.contains("+++"), "{text:?}");
    assert!(
        !text
            .lines()
            .skip(1)
            .any(|line| line.starts_with('+') || line.starts_with('-')),
        "write content must be plain: {text:?}"
    );

    let collapsed = lines(&sections[0], 80, false, true)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        collapsed.to_lowercase().contains("ctrl+o to expand"),
        "{collapsed:?}"
    );
    assert!(!collapsed.contains("line six"), "{collapsed:?}");

    let expanded = lines(&sections[0], 80, true, true)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(expanded.contains("line six"), "{expanded:?}");
}

#[test]
fn oversized_write_preview_stays_bounded() {
    let content = (0..5_000)
        .map(|index| format!("line {index:04}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "write-big".into(),
                name: "write".into(),
                arguments: json!({"path":"src/big.rs", "content": content}),
            },
        })
        .unwrap();
    let text = &state.sections()[0].text;
    assert!(text.starts_with("write src/big.rs · running"), "{text:?}");
    assert!(text.contains("\nline 0000"), "preview is not header-only");
    assert!(text.contains("… write preview truncated"), "{text:?}");
    assert!(!text.contains("line 4999"), "preview leaked past the bound");
    assert!(
        text.lines().count() <= 202,
        "{} lines",
        text.lines().count()
    );
    assert!(text.len() < 40_000, "{} bytes", text.len());
}

#[test]
fn batch_edits_show_one_numbered_hunk_each() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-batch".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "edits":[
                        {"old_text":"alpha\nbeta","new_text":"alpha\ngamma"},
                        {"old_text":"delta","new_text":"epsilon\nzeta"}
                    ]
                }),
            },
        })
        .unwrap();
    let text = &state.sections()[0].text;
    assert!(text.starts_with("edit src/main.rs · running"), "{text:?}");
    assert!(text.contains("@@ edit 1 @@"), "{text:?}");
    assert!(text.contains("@@ edit 2 @@"), "{text:?}");
    assert_eq!(text.matches("@@ edit ").count(), 2, "{text:?}");
    assert!(!text.contains("--- src/main.rs"), "{text:?}");
    assert!(!text.contains("+++ src/main.rs"), "{text:?}");
    assert!(text.contains("\n alpha"), "{text:?}");
    assert!(text.contains("-beta"), "{text:?}");
    assert!(text.contains("+gamma"), "{text:?}");
    assert!(text.contains("-delta"), "{text:?}");
    assert!(text.contains("+epsilon"), "{text:?}");
    assert!(text.contains("+zeta"), "{text:?}");
}

#[test]
fn failed_edit_keeps_the_preview_and_appends_the_error() {
    let mut state = ClientState::default();
    state
        .apply(Event {
            sequence: 1,
            turn_id: None,
            kind: EventKind::ToolStarted {
                id: "edit-failed".into(),
                name: "edit".into(),
                arguments: json!({
                    "path":"src/main.rs",
                    "old_text":"shared\nold line\nend",
                    "new_text":"shared\nnew line\nend"
                }),
            },
        })
        .unwrap();
    state
        .apply(Event {
            sequence: 2,
            turn_id: None,
            kind: EventKind::ToolFinished {
                id: "edit-failed".into(),
                is_error: true,
                output: "permission denied".into(),
            },
        })
        .unwrap();
    let sections = state.sections();
    assert_eq!(sections[0].kind, Kind::Error);
    let text = &sections[0].text;
    assert!(text.starts_with("edit src/main.rs · failed"), "{text:?}");
    assert!(!text.contains("· running"), "{text:?}");
    assert!(text.contains("--- src/main.rs"), "{text:?}");
    assert!(text.contains("+++ src/main.rs"), "{text:?}");
    assert!(text.contains("-old line"), "{text:?}");
    assert!(text.contains("+new line"), "{text:?}");
    assert!(text.ends_with("permission denied"), "{text:?}");
}

#[test]
fn pasted_images_render_as_a_caption_and_bounded_thumbnail() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shot.png");
    let image = image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
    });
    image.save(&path).unwrap();

    let mut state = ClientState::default();
    state.submitted_with("look at this", &["shot.png".into()]);
    let sections = state.sections();
    let user = sections.iter().find(|s| s.kind == Kind::User).unwrap();
    assert_eq!(user.images, vec!["shot.png"]);

    let rendered = lines_with_images(user, 60, true, true, Some(directory.path()), None);
    let text = rendered
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("[Image 1] shot.png"), "{text}");
    assert!(
        rendered
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|span| span.content.contains('▀') && span.style.bg.is_some()),
        "thumbnail cells carry a background color"
    );
    // The thumbnail is bounded at ten image rows plus the prompt, caption, and
    // block separator, even when the terminal is wide enough for 96 columns.
    let thumbnail_rows = rendered
        .iter()
        .filter(|line| line.to_string().contains('▀'))
        .count();
    assert_eq!(thumbnail_rows, 10, "{} lines", rendered.len());
    assert!(rendered.len() <= 13, "{} lines", rendered.len());

    let missing = lines_with_images(user, 60, true, true, None, None);
    let missing = missing
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(missing.contains("[Image 1] shot.png"));
}

#[test]
fn session_images_render_from_the_current_session_directory() {
    let directory = tempfile::tempdir().unwrap();
    let session = "session-a";
    let images = directory
        .path()
        .join("sessions")
        .join(session)
        .join("images");
    std::fs::create_dir_all(&images).unwrap();
    let name = "shot.png";
    image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
    })
    .save(images.join(name))
    .unwrap();
    let section = Section {
        kind: Kind::User,
        text: "look at this".into(),
        images: vec![format!("spore-session://{session}/{name}")],
    };

    let rendered = lines_with_images(&section, 60, true, true, None, Some(&images));
    let text = rendered
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains(&format!("[Image 1] {name}")), "{text}");
    assert!(
        rendered
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|span| span.content.contains('▀') && span.style.bg.is_some()),
        "session thumbnail cells carry a background color"
    );

    let without_session = lines_with_images(&section, 60, true, true, None, None);
    let text = without_session
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains(&format!("[Image 1] {name}")), "{text}");
    assert!(
        !text.contains('▀'),
        "a session label without its images directory stays textual: {text}"
    );
}

#[test]
fn native_attachment_reserves_blank_rows_and_keeps_the_caption() {
    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
    })
    .save(directory.path().join("shot.png"))
    .unwrap();
    let section = Section {
        kind: Kind::User,
        text: "look".into(),
        images: vec!["shot.png".into()],
    };

    let output = render_with_images(&section, 60, true, true, Some(directory.path()), None, true);
    assert_eq!(output.attachments.len(), 1);
    let attachment = &output.attachments[0];
    assert_eq!(
        attachment.key,
        format!("shot.png:{}x{}", attachment.width, attachment.height)
    );
    assert!(attachment.columns > 0 && attachment.rows > 0);
    assert_eq!(
        attachment.rgba.len(),
        attachment.width as usize * attachment.height as usize * 4
    );
    assert!(
        !output
            .lines
            .iter()
            .any(|line| line.to_string().contains('▀')),
        "native cells are blank instead of half blocks: {:#?}",
        output.lines
    );
    assert!(
        output
            .lines
            .iter()
            .any(|line| line.to_string().contains("[Image 1] shot.png"))
    );
}

#[test]
fn portable_attachment_preview_has_no_native_attachment() {
    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
    })
    .save(directory.path().join("shot.png"))
    .unwrap();
    let section = Section {
        kind: Kind::User,
        text: "look".into(),
        images: vec!["shot.png".into()],
    };

    let output = render_with_images(
        &section,
        60,
        true,
        true,
        Some(directory.path()),
        None,
        false,
    );
    assert!(output.attachments.is_empty());
    let text = output
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("[Image 1] shot.png"), "{text}");
    assert!(
        text.contains('▀'),
        "the portable preview keeps half blocks: {text}"
    );
}

#[test]
fn native_attachment_line_indices_are_relative_to_the_block() {
    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255])
    })
    .save(directory.path().join("shot.png"))
    .unwrap();
    let section = Section {
        kind: Kind::User,
        text: "look".into(),
        images: vec!["shot.png".into()],
    };
    let blocks = spore_tui::sections::blocks(std::slice::from_ref(&section));
    let block = &blocks[0];
    let renderer = Blocks::default();
    let output = renderer.render(
        block,
        60,
        true,
        true,
        false,
        Some(directory.path()),
        None,
        true,
    );
    let cached = renderer.render(
        block,
        60,
        true,
        true,
        false,
        Some(directory.path()),
        None,
        true,
    );
    assert!(
        std::rc::Rc::ptr_eq(&output, &cached),
        "cache hits share text and RGBA buffers"
    );
    let resized = renderer.render(
        block,
        40,
        true,
        true,
        false,
        Some(directory.path()),
        None,
        true,
    );
    assert!(
        !std::rc::Rc::ptr_eq(&output, &resized),
        "layout changes invalidate the cached output"
    );
    let attachment = output.attachments.first().expect("native attachment");
    assert!(
        attachment.key.starts_with(&format!("{}:", block.id)),
        "the block id prefixes the attachment key: {}",
        attachment.key
    );
    // The prompt occupies the first line; reserved blank rows follow it.
    assert_eq!(attachment.line, 1);
    let rows = attachment.rows as usize;
    for (index, line) in output
        .lines
        .iter()
        .enumerate()
        .skip(attachment.line)
        .take(rows)
    {
        assert_eq!(
            line.width(),
            attachment.columns as usize + 2,
            "gutter plus {} reserved columns",
            attachment.columns
        );
        let text = line.to_string();
        assert!(
            text.chars().skip(2).all(|character| character == ' '),
            "reserved row {index} is blank after the gutter: {text:?}"
        );
    }
    assert!(
        output.lines[attachment.line + rows]
            .to_string()
            .contains("[Image 1] shot.png"),
        "the caption follows the reserved rows"
    );
}

#[test]
fn transcript_attachment_previews_stop_at_ninety_six_columns() {
    let directory = tempfile::tempdir().unwrap();
    image::RgbaImage::from_fn(1000, 100, |x, y| {
        image::Rgba([(x % 255) as u8, (y % 255) as u8, 70, 255])
    })
    .save(directory.path().join("wide.png"))
    .unwrap();
    let section = Section {
        kind: Kind::User,
        text: "wide".into(),
        images: vec!["wide.png".into()],
    };
    let rendered = lines_with_images(&section, 200, true, true, Some(directory.path()), None);
    let preview: Vec<_> = rendered
        .iter()
        .filter(|line| line.to_string().contains('▀'))
        .collect();
    assert_eq!(preview.len(), 5, "1000x100 fits in five image rows");
    assert!(
        preview.iter().all(|line| line.width() == 98),
        "the gutter plus a 96-column thumbnail: {:?}",
        preview.iter().map(|line| line.width()).collect::<Vec<_>>()
    );
}

#[test]
fn snapshots_keep_attachment_labels_on_the_user_entry() {
    let mut state = ClientState::default();
    state.accept_snapshot(serde_json::json!({
        "session":"s",
        "workspace":"/workspace",
        "messages":[
            {"role":"user","text":"look","images":["shots/a.png","/abs.png","../x.png"]},
            {"role":"assistant","text":"done","images":[]}
        ]
    }));
    let sections = state.sections();
    let user = sections.iter().find(|s| s.kind == Kind::User).unwrap();
    assert_eq!(user.images, vec!["shots/a.png"]);
    let assistant = sections.iter().find(|s| s.kind == Kind::Assistant).unwrap();
    assert!(assistant.images.is_empty());
}

#[test]
fn ctrl_o_toggle_targets_the_focused_block() {
    let mut state = ClientState::default();
    state.entries = vec![
        Entry {
            role: "tool".into(),
            text: "bash $ one · completed\none".into(),
            turn: None,
            tool_id: Some("tool-a".into()),
            images: Vec::new(),
        },
        Entry {
            role: "tool".into(),
            text: "bash $ two · completed\ntwo".into(),
            turn: None,
            tool_id: Some("tool-b".into()),
            images: Vec::new(),
        },
    ];
    let blocks = state.section_blocks();
    let first = blocks[0].id.clone();
    let second = blocks[1].id.clone();
    state.blocks.set_hits(vec![
        spore_tui::sections::BlockHit {
            id: first.clone(),
            rect: ratatui::layout::Rect::new(0, 0, 20, 1),
            expanded: false,
        },
        spore_tui::sections::BlockHit {
            id: second.clone(),
            rect: ratatui::layout::Rect::new(0, 2, 20, 1),
            expanded: false,
        },
    ]);
    assert!(state.focus_block_at(4, 0));
    assert_eq!(state.blocks.focused().as_deref(), Some(first.as_str()));
    assert_eq!(state.toggle_focused_block(), Some(true));
    assert!(state.blocks.expanded(&first, false));
    assert!(!state.blocks.expanded(&second, false));
    assert_eq!(state.toggle_focused_block(), Some(false));
    assert!(!state.blocks.expanded(&first, false));

    state.blocks.clear_focus();
    assert!(state.toggle_last_block());
    assert_eq!(state.blocks.focused().as_deref(), Some(second.as_str()));
    assert!(state.blocks.expanded(&second, false));
}

#[test]
fn eight_attachments_are_visible_even_when_previews_are_unavailable() {
    let labels: Vec<String> = (1..=8).map(|index| format!("shot-{index}.png")).collect();
    let mut state = ClientState::default();
    state.submitted_with("look", &labels);
    let user = state
        .sections()
        .into_iter()
        .find(|section| section.kind == Kind::User)
        .unwrap();
    let rendered = lines_with_images(&user, 60, true, true, None, None);
    let text = rendered
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for index in 1..=8 {
        assert!(
            text.contains(&format!("[Image {index}] shot-{index}.png")),
            "{text}"
        );
    }
}

#[test]
fn thinking_streams_all_grey_lines_without_a_surface() {
    let theme = test_theme(true);
    let text = (0..20)
        .map(|line| format!("thought {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    // Reasoning folds by default, because one turn can stream hundreds of
    // kilobytes of it. The header keeps the block visible.
    let folded = lines(
        &Section {
            kind: Kind::Thinking,
            text: text.clone(),
            images: Vec::new(),
        },
        60,
        false,
        true,
    );
    let shown = folded
        .iter()
        .filter(|line| line.to_string().contains("thought "))
        .count();
    assert!(shown <= 5, "{shown}");
    assert!(
        folded
            .iter()
            .any(|line| line.to_string().contains("more lines"))
    );
    let expanded = lines(
        &Section {
            kind: Kind::Thinking,
            text,
            images: Vec::new(),
        },
        60,
        true,
        true,
    );
    let rendered = expanded;
    let body = rendered
        .iter()
        .filter(|line| line.to_string().contains("thought "))
        .collect::<Vec<_>>();
    assert_eq!(body.len(), 20);
    assert!(
        body.iter()
            .all(|line| line.style.bg == Some(theme.color(Token::Bg)))
    );
    assert!(body.iter().all(|line| {
        line.spans
            .iter()
            .any(|span| span.style.fg == Some(theme.color(Token::Grey)))
    }));
    assert!(
        !rendered
            .iter()
            .any(|line| line.to_string().contains("THINKING"))
    );
}

#[test]
fn assistant_markdown_renders_inline_emphasis_and_tables() {
    let theme = test_theme(true);
    let rendered = lines(
        &Section {
            kind: Kind::Assistant,
            text: "**bold** *italic* <u>under</u> ~~gone~~ `code`\n\n| Name | Value |\n| --- | --- |\n| alpha | 1 |\n| beta | 22 |".into(),
            images: Vec::new(),
        },
        60,
        true,
        true,
    );
    let flat = rendered
        .iter()
        .flat_map(|line| line.spans.iter())
        .collect::<Vec<_>>();
    assert!(
        flat.iter()
            .any(|span| span.content == "bold" && span.style.add_modifier.contains(Modifier::BOLD))
    );
    assert!(
        flat.iter()
            .any(|span| span.content == "italic"
                && span.style.add_modifier.contains(Modifier::ITALIC))
    );
    assert!(
        flat.iter().any(|span| span.content == "under"
            && span.style.add_modifier.contains(Modifier::UNDERLINED))
    );
    assert!(
        flat.iter().any(|span| span.content == "gone"
            && span.style.add_modifier.contains(Modifier::CROSSED_OUT))
    );
    assert!(
        flat.iter()
            .any(|span| span.content == "code" && span.style.fg == Some(theme.color(Token::Mint)))
    );
    let text = rendered
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("| Name"), "{text}");
    assert!(text.contains("| alpha"), "{text}");
    assert!(text.contains("| beta"), "{text}");
    assert!(!text.contains("**bold**"), "{text}");
    assert!(!text.contains("<u>"), "{text}");
}

#[test]
fn wrapped_lines_repeat_the_gutter_for_every_visual_row() {
    let rendered = lines(
        &Section {
            kind: Kind::Assistant,
            text: "word ".repeat(40),
            images: Vec::new(),
        },
        24,
        true,
        true,
    );
    let body = rendered
        .iter()
        .filter(|line| line.to_string().contains("word"))
        .collect::<Vec<_>>();
    assert!(body.len() > 1, "fixture must wrap");
    assert!(
        body.iter().all(|line| line.to_string().starts_with("█ ")),
        "{:?}",
        body.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
}

#[test]
fn wide_tables_wrap_cells_without_breaking_pipe_rows() {
    let rendered = lines(
        &Section {
            kind: Kind::Assistant,
            text: "| Crate | LOC | Responsibility |\n| --- | --- | --- |\n| spore-protocol | 2.7k | wire contract only, versioned JSON-RPC framing and bounded schemas |\n| spore-agent | 4.7k | provider-agnostic tool loop and hooks |".into(),
            images: Vec::new(),
        },
        48,
        true,
        true,
    );
    let table = rendered
        .iter()
        .filter(|line| line.to_string().contains('|'))
        .collect::<Vec<_>>();
    assert!(
        table.len() > 5,
        "{:?}",
        rendered.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    assert!(
        table.iter().all(|line| line.to_string().starts_with("█ |")),
        "{:?}",
        table.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    assert!(
        table
            .iter()
            .all(|line| line.to_string().chars().count() <= 48),
        "{:?}",
        table.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    assert!(
        table
            .iter()
            .any(|line| line.to_string().contains("spore-protocol"))
    );
    assert!(
        table
            .iter()
            .any(|line| line.to_string().contains("wire contract"))
    );
}
