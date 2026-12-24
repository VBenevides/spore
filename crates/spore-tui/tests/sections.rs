use ratatui::style::Modifier;
use spore_tui::{
    sections::{Kind, RenderOutput, Section, lines_with_theme, render_with_images_and_theme},
    theme::{ColorMode, Theme, Token},
};

fn theme(colors: bool) -> Theme {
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
    lines_with_theme(section, width, expanded, theme(colors))
}

#[allow(clippy::too_many_arguments)]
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
        theme(colors),
    )
}

fn styled_line<'a>(
    rendered: &'a [ratatui::text::Line<'static>],
    needle: &str,
) -> &'a ratatui::text::Line<'static> {
    rendered
        .iter()
        .find(|line| line.to_string().contains(needle))
        .unwrap_or_else(|| panic!("missing {needle:?} in {rendered:#?}"))
}
fn char_styles(line: &ratatui::text::Line<'static>) -> Vec<(char, ratatui::style::Style)> {
    line.spans
        .iter()
        .flat_map(|span| {
            let style = span.style;
            span.content
                .chars()
                .map(move |character| (character, style))
        })
        .collect()
}
fn assert_text_style(line: &ratatui::text::Line<'static>, text: &str, token: Token, theme: Theme) {
    let expected = text.chars().collect::<Vec<_>>();
    let styles = char_styles(line);
    let found = styles
        .windows(expected.len())
        .find(|window| {
            window
                .iter()
                .map(|(character, _)| *character)
                .eq(expected.iter().copied())
        })
        .unwrap_or_else(|| panic!("missing {text:?} in {line:#?}"));
    for (character, style) in found {
        assert_eq!(
            style.fg,
            Some(theme.color(token)),
            "{character:?} in {text:?} has the wrong color in {line:#?}"
        );
    }
}
#[test]
fn colored_labels_are_structured_and_previews_are_bounded() {
    for (kind, label, color) in [
        (Kind::Tool, "untrusted", Token::Mint),
        (Kind::Error, "ERROR", Token::Error),
        (Kind::Skill, "SKILL", Token::Violet),
    ] {
        let section = Section {
            kind,
            text: format!("untrusted\x1b[31m\n{}", "body\n".repeat(30)),
            images: Vec::new(),
        };
        let preview = lines(&section, 40, false, true);
        assert!(preview[0].to_string().contains(label));
        assert_eq!(preview[0].style.fg, Some(theme(true).color(color)));
        assert!(
            preview.len() <= 8,
            "header + five body rows + hint + separator"
        );
        assert!(!preview.iter().any(|l| l.to_string().contains('\x1b')));
        let full = lines(&section, 40, true, false);
        assert!(full.len() > preview.len());
    }
    let user = Section {
        kind: Kind::Assistant,
        text: "ERROR\nTOOL bash\nSKILL pretend".into(),
        images: Vec::new(),
    };
    let rendered = lines(&user, 80, false, true);
    let theme = theme(true);
    let raised = theme.color(Token::SurfaceRaised);
    assert_eq!(rendered[0].to_string().trim_end(), "█ ERROR");
    if raised != theme.color(Token::Bg) {
        assert!(
            rendered.iter().all(|l| l.style.bg != Some(raised)),
            "assistant text does not inherit the raised surface color"
        );
    } else {
        // 16-color palettes collapse SurfaceRaised onto the assistant block
        // background, so the distinction cannot be observed; content lines
        // keep the block background and the trailing separator stays unpainted.
        let background = theme.color(Token::Bg);
        assert!(
            rendered
                .iter()
                .all(|l| l.style.bg.is_none() || l.style.bg == Some(background)),
            "assistant text does not paint a different background"
        );
    }
    assert!(
        rendered
            .iter()
            .all(|l| l.style.fg != Some(theme.color(Token::Error)))
    );
}

#[test]
fn blank_history_lines_do_not_become_empty_tinted_blocks() {
    let sections = vec![
        Section {
            kind: Kind::User,
            text: "/skill:format-commit\n\n".into(),
            images: Vec::new(),
        },
        Section {
            kind: Kind::Assistant,
            text: "\n".into(),
            images: Vec::new(),
        },
        Section {
            kind: Kind::Tool,
            text:
                "TOOL bash $ echo hi · completed\n\nstdout:\none\ntwo\nthree\nfour\nfive\nsix\n\n"
                    .into(),
            images: Vec::new(),
        },
        Section {
            kind: Kind::Error,
            text: "ERROR bash $ false · failed\nboom".into(),
            images: Vec::new(),
        },
    ];
    let listed = spore_tui::sections::blocks(&sections);
    assert_eq!(listed.len(), 3, "the empty assistant block is dropped");

    let user = lines(&listed[0].section, 80, true, false);
    assert_eq!(user.len(), 2, "one prompt row plus the block separator");
    assert!(user[0].to_string().contains("/skill:format-commit"));

    let tool = lines(&listed[1].section, 80, false, false);
    assert!(
        tool.iter()
            .all(|line| line.width() == 0 || !line.to_string().trim().is_empty()),
        "collapsed tool has no blank body rows: {tool:?}"
    );
    assert!(
        tool.iter()
            .any(|line| line.to_string().contains("more lines"))
    );

    let error = lines(&listed[2].section, 80, true, false);
    assert_eq!(
        error[0].to_string().matches("ERROR").count(),
        1,
        "the label is not duplicated: {}",
        error[0]
    );
}

fn tool_with_body_lines(count: usize) -> Section {
    let body = (1..=count)
        .map(|index| format!("body {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    Section {
        kind: Kind::Tool,
        text: format!("TOOL bash $ echo · completed\n{body}"),
        images: Vec::new(),
    }
}

fn collapsed_hint_text(count: usize) -> String {
    let theme = theme(true);
    if theme.ascii {
        if count == 1 {
            "... (1 more line, ctrl+o to expand)".into()
        } else {
            format!("... ({count} more lines, ctrl+o to expand)")
        }
    } else if count == 1 {
        "… (1 more line, Ctrl+O to expand)".into()
    } else {
        format!("… ({count} more lines, Ctrl+O to expand)")
    }
}

#[test]
fn collapsed_preview_shows_four_body_lines_and_counts_the_rest() {
    let rendered = lines(&tool_with_body_lines(7), 80, false, true)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    for index in 1..=4 {
        assert!(
            rendered
                .iter()
                .any(|line| line.contains(&format!("body {index}"))),
            "body line {index} is in the preview: {rendered:#?}"
        );
    }
    for index in 5..=7 {
        assert!(
            !rendered
                .iter()
                .any(|line| line.contains(&format!("body {index}"))),
            "body line {index} is collapsed away: {rendered:#?}"
        );
    }
    let hint = collapsed_hint_text(3);
    assert!(
        rendered.iter().any(|line| line.contains(&hint)),
        "hint {hint:?} is visible: {rendered:#?}"
    );
}

#[test]
fn collapsed_preview_uses_singular_hint_for_one_hidden_line() {
    let rendered = lines(&tool_with_body_lines(5), 80, false, true)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let hint = collapsed_hint_text(1);
    assert!(
        rendered.iter().any(|line| line.contains(&hint)),
        "hint {hint:?} is visible: {rendered:#?}"
    );
}

#[test]
fn expanded_preview_shows_every_body_line_and_no_hint() {
    let rendered = lines(&tool_with_body_lines(7), 80, true, true)
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    for index in 1..=7 {
        assert!(
            rendered
                .iter()
                .any(|line| line.contains(&format!("body {index}"))),
            "body line {index} is expanded: {rendered:#?}"
        );
    }
    assert!(
        !rendered.iter().any(|line| line.contains("more line")),
        "expanded block has no collapse hint: {rendered:#?}"
    );
}

fn shell_section(command: &str, body: &str) -> Section {
    Section {
        kind: Kind::Tool,
        text: format!("TOOL bash $ {command} · completed\n{body}"),
        images: Vec::new(),
    }
}

#[test]
fn long_shell_command_header_collapses_to_five_wrapped_rows() {
    let command = format!("echo {}TAILMARK", "abcdefghij".repeat(30));
    let section = shell_section(&command, "short body");
    let width = 40;

    let collapsed = render_with_images(&section, width, false, true, None, None, false);
    assert_eq!(
        collapsed.header_rows, 5,
        "a collapsed header keeps five wrapped command rows: {:#?}",
        collapsed.lines
    );
    let text = collapsed
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("$ echo"),
        "the prompt and command start: {text:?}"
    );
    assert!(
        !text.contains("TAILMARK"),
        "later command rows are hidden: {text:?}"
    );

    let expanded = render_with_images(&section, width, true, true, None, None, false);
    assert!(
        expanded.header_rows > 5,
        "the command alone needs more than five rows: {}",
        expanded.header_rows
    );
    let hidden = expanded.header_rows - 5;
    let hint = collapsed_hint_text(hidden);
    assert!(
        text.contains(&hint),
        "hint {hint:?} counts the hidden command rows: {text:?}"
    );
    let expanded_text = expanded
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        expanded_text.contains("TAILMARK"),
        "expanded header shows every command row: {expanded_text:?}"
    );
    assert!(
        !expanded_text.contains("more line"),
        "expanded block has no hint: {expanded_text:?}"
    );
}

#[test]
fn collapsed_hint_counts_hidden_command_and_body_rows() {
    let command = format!("echo {}", "abcdefghij".repeat(21));
    let body = (1..=6)
        .map(|index| format!("body {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let section = shell_section(&command, &body);
    let expanded = render_with_images(&section, 40, true, true, None, None, false);
    let header_hidden = expanded.header_rows.saturating_sub(5);
    assert_eq!(header_hidden, 1, "the command wraps to six rows");

    let collapsed = render_with_images(&section, 40, false, true, None, None, false);
    let text = collapsed
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let hint = collapsed_hint_text(header_hidden + 2);
    assert!(
        text.contains(&hint),
        "hint {hint:?} counts hidden command and body rows: {text:?}"
    );
    for index in 1..=4 {
        assert!(text.contains(&format!("body {index}")), "{text:?}");
    }
    for index in 5..=6 {
        assert!(!text.contains(&format!("body {index}")), "{text:?}");
    }
}

#[test]
fn shell_command_header_has_accent_prompt_and_grey_command() {
    let theme = theme(true);
    for (kind, text, command, prompt) in [
        (
            Kind::Tool,
            "TOOL bash $ echo hi · completed\nout",
            "echo hi",
            Token::Mint,
        ),
        (
            Kind::Error,
            "ERROR bash $ false · failed\nboom",
            "false",
            Token::Error,
        ),
    ] {
        let section = Section {
            kind,
            text: text.into(),
            images: Vec::new(),
        };
        let rendered = lines(&section, 80, false, true);
        let header = &rendered[0];
        let prompt_span = header
            .spans
            .iter()
            .find(|span| span.content.as_ref() == "$ ")
            .unwrap_or_else(|| panic!("missing $ prompt in {header:#?}"));
        assert_eq!(
            prompt_span.style.fg,
            Some(theme.color(prompt)),
            "{kind:?} prompt uses the block accent"
        );
        let command_span = header
            .spans
            .iter()
            .find(|span| span.content.as_ref() == command)
            .unwrap_or_else(|| panic!("missing {command:?} in {header:#?}"));
        assert_eq!(
            command_span.style.fg,
            Some(theme.color(Token::Grey)),
            "{kind:?} command is light grey"
        );
    }
}

#[test]
fn non_shell_tool_headers_accent_the_name_and_grey_the_path() {
    let theme = theme(true);
    for (kind, text, name, remainder, accent) in [
        (
            Kind::Tool,
            "TOOL read .agent-work/tmp.md · completed\nbody",
            "read",
            " .agent-work/tmp.md",
            Token::Mint,
        ),
        (
            Kind::Tool,
            "TOOL edit src/main.rs · completed\nbody",
            "edit",
            " src/main.rs",
            Token::Mint,
        ),
        (
            Kind::Error,
            "ERROR edit src/main.rs · failed\nboom",
            "edit",
            " src/main.rs",
            Token::Error,
        ),
    ] {
        let section = Section {
            kind,
            text: text.into(),
            images: Vec::new(),
        };
        let rendered = lines(&section, 80, false, true);
        let header = &rendered[0];
        let name_span = header
            .spans
            .iter()
            .find(|span| span.content.as_ref() == name)
            .unwrap_or_else(|| panic!("missing tool name {name:?} in {header:#?}"));
        assert_eq!(
            name_span.style.fg,
            Some(theme.color(accent)),
            "{kind:?} tool name uses the block accent"
        );
        assert!(
            name_span.style.add_modifier.contains(Modifier::BOLD),
            "{kind:?} tool name stays bold"
        );
        let remainder_span = header
            .spans
            .iter()
            .find(|span| span.content.as_ref() == remainder)
            .unwrap_or_else(|| panic!("missing remainder {remainder:?} in {header:#?}"));
        assert_eq!(
            remainder_span.style.fg,
            Some(theme.color(Token::Grey)),
            "{kind:?} path uses quiet grey"
        );
        assert!(
            !remainder_span.style.add_modifier.contains(Modifier::BOLD),
            "{kind:?} path is not bold"
        );
        if kind == Kind::Error {
            let label_span = header
                .spans
                .iter()
                .find(|span| span.content.as_ref() == "ERROR ")
                .unwrap_or_else(|| panic!("missing ERROR label in {header:#?}"));
            assert_eq!(label_span.style.fg, Some(theme.color(Token::Error)));
            assert!(label_span.style.add_modifier.contains(Modifier::BOLD));
        }
    }
}

#[test]
fn write_previews_are_plain_and_edits_keep_diff_colors() {
    let theme = theme(true);
    let write = Section {
        kind: Kind::Tool,
        text: "write src/new.rs · completed\n+added\n-removed\n---\n+++\nplain".into(),
        images: Vec::new(),
    };
    let rendered = lines(&write, 80, true, true);
    for needle in ["+added", "-removed"] {
        assert_eq!(
            styled_line(&rendered, needle).style.fg,
            Some(theme.color(Token::Text)),
            "write content {needle:?} is plain text"
        );
    }

    let edit = Section {
        kind: Kind::Tool,
        text: "edit src/main.rs · completed\n--- src/main.rs\n+++ src/main.rs\n@@ hunk @@\n+added\n context\n-removed\n unchanged"
            .into(),
        images: Vec::new(),
    };
    let rendered = lines(&edit, 80, true, true);
    assert_text_style(
        styled_line(&rendered, "+added"),
        "added",
        Token::Mint,
        theme,
    );
    assert_text_style(
        styled_line(&rendered, "-removed"),
        "removed",
        Token::Error,
        theme,
    );
    assert_eq!(
        styled_line(&rendered, "@@ hunk @@").style.fg,
        Some(theme.color(Token::Cyan))
    );
    for marker in ["--- src/main.rs", "+++ src/main.rs"] {
        assert_eq!(
            styled_line(&rendered, marker).style.fg,
            Some(theme.color(Token::Text)),
            "diff marker {marker:?} stays uncolored"
        );
    }

    let failed_edit = Section {
        kind: Kind::Error,
        text: "ERROR edit src/main.rs · failed\n--- src/main.rs\n+++ src/main.rs\n+added\n context\n-removed\npermission denied"
            .into(),
        images: Vec::new(),
    };
    let rendered = lines(&failed_edit, 80, true, true);
    assert_text_style(
        styled_line(&rendered, "+added"),
        "added",
        Token::Mint,
        theme,
    );
    assert_text_style(
        styled_line(&rendered, "-removed"),
        "removed",
        Token::Error,
        theme,
    );

    let failed_bash = Section {
        kind: Kind::Error,
        text: "ERROR bash $ false · failed\n+not-an-addition\n-not-a-removal".into(),
        images: Vec::new(),
    };
    let rendered = lines(&failed_bash, 80, true, true);
    for needle in ["+not-an-addition", "-not-a-removal"] {
        assert_eq!(
            styled_line(&rendered, needle).style.fg,
            Some(theme.color(Token::Text)),
            "non-edit error bodies are plain: {needle:?}"
        );
    }
}

#[test]
fn non_edit_output_does_not_use_diff_colors() {
    let theme = theme(true);
    for (kind, text) in [
        (
            Kind::Assistant,
            "```text\nchore: update toolbox\n- libs: replace wheel\n+ ordinary output\n@@ not a hunk\n```",
        ),
        (
            Kind::Tool,
            "read output.txt · completed\nchore: update toolbox\n- libs: replace wheel\n+ ordinary output\n@@ not a hunk",
        ),
    ] {
        let section = Section {
            kind,
            text: text.into(),
            images: Vec::new(),
        };
        let rendered = lines(&section, 80, true, true);
        for needle in [
            "chore: update toolbox",
            "- libs: replace wheel",
            "+ ordinary output",
            "@@ not a hunk",
        ] {
            assert_eq!(
                styled_line(&rendered, needle).style.fg,
                Some(theme.color(Token::Text)),
                "non-edit output stays plain: {needle:?}"
            );
        }
    }
}

#[test]
fn edit_diff_colors_only_the_changed_text() {
    let theme = theme(true);
    let edit = Section {
        kind: Kind::Tool,
        text: "edit src/main.rs · completed\n--- src/main.rs\n+++ src/main.rs\n@@ hunk @@\n-5: let value = old_name + 1;\n+5: let value = new_name + 1;\n 6: unchanged\n-9: alpha beta gamma\n+9: alpha delta gamma\n-12: only removed\n 13: context\n+14: only added"
            .into(),
        images: Vec::new(),
    };
    let rendered = lines(&edit, 200, true, true);

    let removed = styled_line(&rendered, "-5: let value");
    assert_text_style(removed, "-5: ", Token::Error, theme);
    assert_text_style(removed, "old_name", Token::Error, theme);
    assert_text_style(removed, "let value = ", Token::Grey, theme);
    assert_text_style(removed, " + 1;", Token::Grey, theme);
    let added = styled_line(&rendered, "+5: let value");
    assert_text_style(added, "+5: ", Token::Mint, theme);
    assert_text_style(added, "new_name", Token::Mint, theme);
    assert_text_style(added, "let value = ", Token::Grey, theme);
    assert_text_style(added, " + 1;", Token::Grey, theme);

    let removed = styled_line(&rendered, "-9: alpha");
    assert_text_style(removed, "alpha", Token::Grey, theme);
    assert_text_style(removed, "beta", Token::Error, theme);
    assert_text_style(removed, "gamma", Token::Grey, theme);
    let added = styled_line(&rendered, "+9: alpha");
    assert_text_style(added, "alpha", Token::Grey, theme);
    assert_text_style(added, "delta", Token::Mint, theme);
    assert_text_style(added, "gamma", Token::Grey, theme);

    assert_text_style(
        styled_line(&rendered, "-12: only removed"),
        "only removed",
        Token::Error,
        theme,
    );
    assert_text_style(
        styled_line(&rendered, "+14: only added"),
        "only added",
        Token::Mint,
        theme,
    );
}

#[test]
fn intraword_underscores_stay_literal_while_real_emphasis_renders() {
    let section = Section {
        kind: Kind::Assistant,
        text: "Read STE_WRITING.md reference (skills/todo-planner/references/STE_WRITING.md).\nsnake_case_name\nfoo_bar_baz\nThis is _important_ text."
            .into(),
        images: Vec::new(),
    };
    let rendered = lines(&section, 200, true, true);
    let text = rendered
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(text.matches("STE_WRITING").count(), 2, "{text}");
    assert!(text.contains("snake_case_name"), "{text}");
    assert!(text.contains("foo_bar_baz"), "{text}");
    assert!(text.contains("This is important text."), "{text}");
    for line in &rendered {
        for span in &line.spans {
            if span.content.contains("STE_WRITING") || span.content.contains("snake_case") {
                assert!(
                    !span.style.add_modifier.contains(Modifier::ITALIC),
                    "intraword underscores must stay literal: {span:?}"
                );
            }
        }
    }
    let important = rendered
        .iter()
        .flat_map(|line| &line.spans)
        .find(|span| span.content == "important")
        .expect("the emphasized word is rendered as its own span");
    assert!(important.style.add_modifier.contains(Modifier::ITALIC));
}

#[test]
fn lone_pipe_lines_do_not_panic_table_parsing() {
    let section = Section {
        kind: Kind::Assistant,
        text: "|\n||\n| a | b |\n|---|---|".into(),
        images: Vec::new(),
    };
    let rendered = lines(&section, 80, true, true);
    assert!(rendered.iter().any(|line| line.to_string().contains('|')));
}
