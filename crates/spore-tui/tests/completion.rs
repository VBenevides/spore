use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as M};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer, layout::Rect};
use serde_json::json;
use spore_tui::{
    ClientState, Editor,
    commands::{CommandContext, commands_in},
    completion::{Completion, CompletionKind, SkillSpec, Trigger, popup_rect, rank},
};
use std::{fs, path::Path};
use tempfile::TempDir;

fn editor(text: &str) -> Editor {
    let mut editor = Editor::default();
    for character in text.chars() {
        editor.insert(character);
    }
    editor
}

fn editor_at(text: &str, cursor: usize) -> Editor {
    let mut editor = editor(text);
    for _ in cursor..text.chars().count() {
        editor.left();
    }
    editor
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, M::NONE)
}

#[test]
fn unchanged_input_reuses_the_directory_snapshot_until_an_explicit_refresh() {
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("alpha.txt"), "x").unwrap();
    let editor = editor("@alpha");
    let mut completion = Completion::default();
    completion.refresh_with_workspace(&editor, true, &[], Some(root.path()));
    assert_eq!(completion.matches().len(), 1);
    fs::write(root.path().join("alpha-two.txt"), "x").unwrap();
    completion.refresh_with_workspace(&editor, true, &[], Some(root.path()));
    assert_eq!(
        completion.matches().len(),
        1,
        "no read without an input change"
    );
    let mut refreshed = editor;
    assert!(completion.handle_key(
        KeyEvent::new(KeyCode::Char('r'), M::CONTROL),
        &mut refreshed
    ));
    completion.refresh_with_workspace(&refreshed, true, &[], Some(root.path()));
    assert_eq!(completion.matches().len(), 2, "Ctrl+R reads again");
    assert!(!completion.is_partial());
}

#[test]
fn a_directory_over_the_entry_cap_reports_a_partial_list() {
    let root = TempDir::new().unwrap();
    for index in 0..4098 {
        fs::write(root.path().join(format!("file-{index:05}.txt")), "").unwrap();
    }
    let editor = editor("@file");
    let mut completion = Completion::default();
    completion.refresh_with_workspace(&editor, true, &[], Some(root.path()));
    assert!(completion.is_partial(), "the cut must be visible");
    assert!(!completion.matches().is_empty());
    let mut terminal = Terminal::new(TestBackend::new(60, 12)).unwrap();
    let area = Rect::new(0, 0, 60, completion.popup_height());
    terminal
        .draw(|frame| spore_tui::completion::draw(frame, &completion, area, false))
        .unwrap();
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("partial list"), "{text}");
    assert!(text.contains("Ctrl+R refresh"), "{text}");
}

fn skill(name: &str, description: &str, model_invocable: bool) -> SkillSpec {
    SkillSpec {
        name: name.into(),
        description: description.into(),
        model_invocable,
    }
}

#[test]
fn tab_leaves_a_separator_for_all_commands_and_skills() {
    let skills = sample_skills();
    for code in [KeyCode::Tab] {
        for spec in commands_in(CommandContext::Chat) {
            for prefix in ["/", "//", "hello //"] {
                let input = format!("{prefix}{}", spec.name.trim_start_matches('/'));
                let (mut completion, mut editor) = opened(&input);
                assert!(completion.handle_key(key(code), &mut editor), "{input}");
                assert_eq!(editor.text(), format!("{input} "));
                assert_eq!(editor.before_cursor(), editor.text());
            }
        }
        for skill in &skills {
            for prefix in ["/skill:", "hello /skill:"] {
                let input = format!("{prefix}{}", skill.name);
                let (mut completion, mut editor) = opened_with(&input, &skills);
                assert!(completion.handle_key(key(code), &mut editor), "{input}");
                assert_eq!(editor.text(), format!("{input} "));
            }
        }
    }
}

fn sample_skills() -> Vec<SkillSpec> {
    vec![
        skill("bug-analysis", "Triage a bug report", true),
        skill("manual-only", "Run by hand", false),
        skill("deploy", "Ship the app", true),
    ]
}

fn opened(text: &str) -> (Completion, Editor) {
    opened_with(text, &[])
}

fn opened_with(text: &str, skills: &[SkillSpec]) -> (Completion, Editor) {
    let editor = editor(text);
    let mut completion = Completion::default();
    completion.refresh(&editor, true, skills);
    (completion, editor)
}

fn opened_at(text: &str, cursor: usize, skills: &[SkillSpec]) -> (Completion, Editor) {
    let editor = editor_at(text, cursor);
    let mut completion = Completion::default();
    completion.refresh(&editor, true, skills);
    (completion, editor)
}

fn opened_ws(text: &str, workspace: &Path) -> (Completion, Editor) {
    let editor = editor(text);
    let mut completion = Completion::default();
    completion.refresh_with_workspace(&editor, true, &[], Some(workspace));
    (completion, editor)
}

fn opened_ws_at(text: &str, cursor: usize, workspace: &Path) -> (Completion, Editor) {
    let editor = editor_at(text, cursor);
    let mut completion = Completion::default();
    completion.refresh_with_workspace(&editor, true, &[], Some(workspace));
    (completion, editor)
}

fn opened_home(text: &str, workspace: &Path, home: &Path) -> (Completion, Editor) {
    let editor = editor(text);
    let mut completion = Completion::default();
    completion.refresh_with_home(&editor, true, &[], Some(workspace), Some(home));
    (completion, editor)
}

fn write_file(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn touch_dir(root: &Path, relative: &str) {
    fs::create_dir_all(root.join(relative)).unwrap();
}

fn workspace_fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    touch_dir(&workspace, "src");
    touch_dir(&workspace, "docs");
    touch_dir(&workspace, "space dir");
    write_file(&workspace, "README.md", "readme");
    write_file(&workspace, "src/main.rs", "fn main() {}");
    write_file(&workspace, "src/lib.rs", "pub fn lib() {}");
    write_file(&workspace, "docs/guide.md", "guide");
    write_file(&workspace, "space file.txt", "spaced");
    write_file(&workspace, "quoted \"name\".txt", "quoted");
    root
}

fn hidden_workspace_fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    write_file(&workspace, ".agent-work/notes.txt", "notes");
    write_file(&workspace, ".agent-work/subdir/inside.txt", "inside");
    write_file(&workspace, ".git/config", "git");
    write_file(&workspace, "target/debug/app", "binary");
    write_file(&workspace, "node_modules/pkg/index.js", "module");
    write_file(&workspace, "visible.txt", "visible");
    root
}

fn labels(completion: &Completion) -> Vec<&str> {
    completion
        .matches()
        .iter()
        .map(|item| item.label.as_str())
        .collect()
}

fn render_completion(completion: &Completion, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| spore_tui::completion::draw(frame, completion, area, false))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn rendered_row(buffer: &Buffer, y: u16, width: u16) -> String {
    (0..width).map(|x| buffer[(x, y)].symbol()).collect()
}

#[test]
fn slash_opens_completion_with_every_chat_command() {
    let (completion, _) = opened("/");
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);
    assert_eq!(completion.query(), "");
    assert_eq!(completion.selected(), 0);
    assert_eq!(
        completion.matches().len(),
        commands_in(CommandContext::Chat).count()
    );
    assert_eq!(completion.matches()[0].label, "new");
    assert_eq!(completion.matches()[0].insert, "/new");
    assert!(!completion.matches()[0].is_skill);
    for expected in [
        "accounts", "settings", "help", "hotkeys", "mode", "session", "usage",
    ] {
        assert!(
            completion
                .matches()
                .iter()
                .any(|item| item.label == expected)
        );
    }
}

#[test]
fn typing_a_prefix_filters_commands() {
    let (completion, _) = opened("/mod");
    assert_eq!(completion.query(), "mod");
    assert_eq!(
        completion.matches().first().map(|item| item.label.as_str()),
        Some("model")
    );
    assert_eq!(
        completion
            .matches()
            .iter()
            .filter(|item| item.label == "model")
            .count(),
        1
    );
}

#[test]
fn rank_puts_prefix_matches_before_fuzzy_matches() {
    let first = |query: &str| {
        rank(query, Trigger::Combined, &[])
            .first()
            .map(|item| item.label.clone())
    };
    assert_eq!(first("mod"), Some("model".into()));
    assert_eq!(first("set"), Some("settings".into()));
    assert_eq!(first("attach"), Some("attach".into()));
}

#[test]
fn literal_prefixes_outrank_skills_and_fuzzy_matches() {
    let skills = [
        skill("module-extra", "mod", true),
        skill("todo-mod", "mod", true),
        skill("other", "mod in the description", true),
    ];
    for prefix in ["/", "//", "draft //"] {
        for query in ["mod", "MOD"] {
            let (completion, _) = opened_with(&format!("{prefix}{query}"), &skills);
            let names = labels(&completion);
            assert_eq!(&names[..2], ["model", "mode"], "{prefix}{query}: {names:?}");
            if prefix == "/" {
                let module = names
                    .iter()
                    .position(|name| *name == "skill:module-extra")
                    .unwrap();
                let word = names
                    .iter()
                    .position(|name| *name == "skill:todo-mod")
                    .unwrap();
                let fuzzy = names
                    .iter()
                    .position(|name| *name == "skill:other")
                    .unwrap();
                assert!(module < word && word < fuzzy, "{names:?}");
            } else {
                assert!(completion.matches().iter().all(|item| !item.is_skill));
            }
        }
    }
}

#[test]
fn exact_skill_names_outrank_longer_prefixes() {
    let skills = [
        skill("review-extra", "Review more", true),
        skill("review", "Review", true),
        skill("todo-review", "Review a TODO", true),
    ];
    for input in [
        "/review",
        "/skill:review",
        "draft /review",
        "draft /skill:review",
        "/REVIEW",
    ] {
        let (completion, _) = opened_with(input, &skills);
        let names = labels(&completion);
        assert_eq!(names[0], "skill:review", "{input}: {names:?}");
        let longer = names
            .iter()
            .position(|name| *name == "skill:review-extra")
            .unwrap();
        assert!(longer > 0, "{input}: {names:?}");
    }
}

#[test]
fn command_alias_prefixes_outrank_skill_prefixes() {
    let skills = [
        skill("keys-helper", "Keyboard help", true),
        skill("status-helper", "Status", true),
    ];
    for (query, expected) in [
        ("keys", "hotkeys"),
        ("KEYS", "hotkeys"),
        ("status", "session"),
        ("ke", "hotkeys"),
    ] {
        for prefix in ["/", "//", "draft //"] {
            let (completion, _) = opened_with(&format!("{prefix}{query}"), &skills);
            assert_eq!(completion.matches()[0].label, expected, "{prefix}{query}");
        }
    }
}

#[test]
fn exact_names_outrank_prefixes_across_commands_and_skills() {
    let skills = [
        skill("mode-extra", "More modes", true),
        skill("model", "Model skill", true),
    ];
    let (completion, _) = opened_with("/mode", &skills);
    assert_eq!(completion.matches()[0].label, "mode");
    let (completion, _) = opened_with("/model", &skills);
    assert_eq!(
        completion.matches()[0].label,
        "model",
        "commands win exact-name ties"
    );
    assert_eq!(completion.matches()[1].label, "skill:model");
    let (completion, _) = opened_with("/mod", &[skill("mod", "Exact skill name", true)]);
    assert_eq!(completion.matches()[0].label, "skill:mod");
    assert_eq!(completion.matches()[1].label, "model");
}

#[test]
fn a_skill_word_match_outranks_a_scattered_command_match() {
    let skills = [skill(
        "todo-solver",
        "plan the TODO list and solve it",
        true,
    )];
    let first = |query: &str| rank(query, Trigger::Combined, &skills)[0].label.clone();
    // `solver` names a word of the skill, while the command only offers a
    // scattered subsequence across its name and description.
    assert_eq!(first("solver"), "skill:todo-solver");
    // A command whose own word matches still wins.
    assert_eq!(first("queue"), "send-queue");
}

#[test]
fn a_history_recall_closes_the_popup_so_up_keeps_walking_history() {
    let root = TempDir::new().unwrap();
    fs::write(root.path().join("notes.md"), "x").unwrap();
    let mut editor = Editor::default();
    editor.load_history(vec!["older prompt".into(), "read @notes".into()]);
    let mut completion = Completion::default();
    editor.up();
    assert_eq!(editor.text(), "read @notes");
    completion.refresh_with_workspace(&editor, true, &[], Some(root.path()));
    assert!(completion.is_open(), "the recalled mention opens a menu");
    assert!(completion.handle_key(key(KeyCode::Up), &mut editor));
    assert_eq!(editor.text(), "read @notes", "the menu owns Up while open");
    // The client closes the popup after a recall, so the next Up walks history.
    completion.dismiss(&editor);
    completion.refresh_with_workspace(&editor, true, &[], Some(root.path()));
    assert!(!completion.is_open());
    editor.up();
    assert_eq!(editor.text(), "older prompt");
}

#[test]
fn up_and_down_wrap_around_matches() {
    let (mut completion, mut editor) = opened("/");
    let len = completion.matches().len();
    assert!(completion.handle_key(key(KeyCode::Up), &mut editor));
    assert_eq!(completion.selected(), len - 1);
    assert!(completion.handle_key(key(KeyCode::Down), &mut editor));
    assert_eq!(completion.selected(), 0);
    assert!(completion.handle_key(key(KeyCode::Up), &mut editor));
    assert_eq!(completion.selected(), len - 1);
}

#[test]
fn accept_inserts_command_and_adds_space_for_every_command() {
    let (mut completion, mut editor) = opened("/res");
    assert_eq!(completion.matches()[0].label, "resume");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/resume ");
    assert!(!completion.is_open());

    let (mut completion, mut editor) = opened("/n");
    assert_eq!(completion.matches()[0].label, "new");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/new ");
    assert!(!completion.is_open());

    // The `//` form also leaves a separator.
    let (mut completion, mut editor) = opened("//res");
    assert_eq!(completion.trigger(), Trigger::Command);
    assert_eq!(completion.matches()[0].label, "resume");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "//resume ");
    assert!(!completion.is_open());
}

#[test]
fn enter_sends_and_never_inserts() {
    let (mut completion, mut editor) = opened("/res");
    assert!(!completion.handle_key(key(KeyCode::Enter), &mut editor));
    assert_eq!(editor.text(), "/res");
    assert!(completion.is_open());
    let shift = KeyEvent::new(KeyCode::Enter, M::SHIFT);
    assert!(!completion.handle_key(shift, &mut editor));
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/resume ");
    assert!(!completion.is_open());
}

#[test]
fn dismiss_preserves_text_and_stays_closed_for_that_text() {
    let (mut completion, mut editor) = opened("/mod");
    assert!(completion.handle_key(key(KeyCode::Esc), &mut editor));
    assert_eq!(editor.text(), "/mod");
    assert!(!completion.is_open());
    completion.refresh(&editor, true, &[]);
    assert!(!completion.is_open());
}

#[test]
fn send_dismissal_hides_the_popup_until_the_text_changes() {
    let (mut completion, mut editor) = opened("/foramt");
    completion.dismiss(&editor);
    assert!(!completion.is_open());
    completion.refresh(&editor, true, &[]);
    assert!(
        !completion.is_open(),
        "an unchanged failed send must keep the popup closed"
    );
    editor.insert('x');
    completion.refresh(&editor, true, &[]);
    assert!(completion.is_open(), "an edit must open the popup again");
}

#[test]
fn unknown_prefix_opens_the_empty_state() {
    let (completion, _) = opened("/zzzz");
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);
    assert!(completion.matches().is_empty());
    assert_eq!(completion.selected(), 0);
    assert_eq!(completion.visible_window(), (0, 0));
    assert_eq!(completion.popup_height(), 2);
}

#[test]
fn spaces_open_all_finite_command_argument_lists() {
    for (input, expected) in [
        (
            "/goal ",
            vec![
                "set", "select", "save", "update", "delete", "list", "status", "pause", "resume",
                "clear",
            ],
        ),
        ("/mode ", vec!["ask", "act"]),
        (
            "/approval-policy ",
            vec!["status", "off", "lax", "strict", "profile"],
        ),
        ("/delegate ", vec!["on", "off", "status"]),
        ("/adhd ", vec!["on", "off", "status"]),
        ("/storage ", vec!["clean"]),
        ("/session ", vec!["delete", "trash"]),
        ("/send-queue ", vec!["always"]),
        ("/send-steer ", vec!["always"]),
        (
            "/api-proxy ",
            vec!["configure", "set", "status", "log", "enable", "disable"],
        ),
        (
            "/goal select ",
            vec![
                "solve",
                "quality",
                "security-analysis",
                "performance-analysis",
                "architecture-analysis",
                "full-analysis",
                "document",
            ],
        ),
    ] {
        let (completion, _) = opened(input);
        assert!(completion.is_open(), "{input}");
        assert_eq!(completion.trigger(), Trigger::Argument, "{input}");
        assert_eq!(labels(&completion), expected, "{input}");
    }
}

#[test]
fn selected_subcommands_open_the_next_slot_without_submission() {
    let (mut completion, mut editor) = opened("/goal sel");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/goal select ");
    completion.refresh(&editor, true, &[]);
    assert_eq!(
        labels(&completion),
        [
            "solve",
            "quality",
            "security-analysis",
            "performance-analysis",
            "architecture-analysis",
            "full-analysis",
            "document",
        ]
    );
    editor.insert('f');
    completion.refresh(&editor, true, &[]);
    assert_eq!(labels(&completion), ["full-analysis"]);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/goal select full-analysis ");
    completion.refresh(&editor, true, &[]);
    assert!(!completion.is_open());
}

#[test]
fn argument_options_use_server_templates_and_supported_thinking_levels() {
    let mut state = ClientState::default();
    state.goal_templates = vec![
        json!({"name":"solve", "builtin":true}),
        json!({"name":"custom", "builtin":false}),
    ];
    state.snapshot["reasoning_efforts"] = json!(["none", "high"]);
    for (input, expected) in [
        ("/goal select ", vec!["solve", "custom"]),
        ("/goal update ", vec!["custom"]),
        ("/goal delete ", vec!["custom"]),
        ("/thinking ", vec!["default", "none", "high", "off"]),
    ] {
        let mut completion = Completion::default();
        completion.refresh_for_state(&editor(input), true, &state);
        assert_eq!(labels(&completion), expected, "{input}");
        completion.refresh_for_state(&editor(input), false, &state);
        assert!(
            !completion.is_open(),
            "a covered composer must not open options"
        );
    }
}

#[test]
fn argument_completion_preserves_drafts_suffixes_and_free_text() {
    let (mut completion, mut editor) = opened_at("draft //mode ac rest", 15, &[]);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "draft //mode act rest");
    assert_eq!(editor.before_cursor(), "draft //mode act ");
    for text in [
        "/goal set objective ",
        "/goal save new-name ",
        "/btw question ",
        "prose /mode ",
        "/goal select solve ",
    ] {
        assert!(
            !opened(text).0.is_open(),
            "free text opened options: {text}"
        );
    }
    let (mut completion, mut editor) = opened("/mode ");
    assert!(completion.handle_key(key(KeyCode::Esc), &mut editor));
    completion.refresh(&editor, true, &[]);
    assert!(!completion.is_open());
    editor.insert('a');
    completion.refresh(&editor, true, &[]);
    assert!(completion.is_open());
}

#[test]
fn proxy_key_completion_keeps_equals_attached_and_offers_valid_values() {
    let (mut completion, mut editor) = opened("/api-proxy set compatibility");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/api-proxy set compatibility=");
    completion.refresh(&editor, true, &[]);
    assert_eq!(
        labels(&completion),
        [
            "compatibility=auto",
            "compatibility=openai",
            "compatibility=anthropic",
            "compatibility=both"
        ]
    );
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/api-proxy set compatibility=auto ");
    completion.refresh(&editor, true, &[]);
    assert!(!labels(&completion).contains(&"compatibility="));
}

#[test]
fn line_start_slash_lists_commands_before_skills() {
    let skills = sample_skills();
    let (completion, _) = opened_with("/", &skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);
    let items = completion.matches();
    let first_skill = items.iter().position(|item| item.is_skill).unwrap();
    assert!(first_skill > 0);
    assert!(items[..first_skill].iter().all(|item| !item.is_skill));
    assert!(items[first_skill..].iter().all(|item| item.is_skill));

    let bug = items
        .iter()
        .find(|item| item.label == "skill:bug-analysis")
        .unwrap();
    assert_eq!(bug.insert, "/skill:bug-analysis");
    assert_eq!(bug.kind, CompletionKind::Skill);

    let manual = items
        .iter()
        .find(|item| item.label == "skill:manual-only")
        .unwrap();
    assert_eq!(manual.kind, CompletionKind::Skill);

    // `skill:` is part of the fuzzy haystack, so anything starting with `sk`
    // still matches every skill.
    let (completion, _) = opened_with("/sk", &skills);
    assert_eq!(
        completion
            .matches()
            .iter()
            .filter(|item| item.is_skill)
            .count(),
        skills.len()
    );
}

#[test]
fn line_start_double_slash_lists_commands_only() {
    let skills = sample_skills();
    let (completion, _) = opened_with("//", &skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Command);
    assert_eq!(
        completion.matches().len(),
        commands_in(CommandContext::Chat).count()
    );
    assert!(completion.matches().iter().all(|item| !item.is_skill));
    assert_eq!(completion.matches()[0].label, "new");
    assert_eq!(completion.matches()[0].insert, "//new");

    let (mut completion, mut editor) = opened_with("//mo", &skills);
    assert_eq!(
        completion.matches().first().map(|item| item.label.as_str()),
        Some("model")
    );
    assert!(completion.matches().iter().all(|item| !item.is_skill));
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "//model ");
    assert!(!completion.is_open());
}

#[test]
fn exact_command_prefix_ranks_before_longer_commands() {
    let (completion, _) = opened_with("/mode", &[]);
    assert!(completion.is_open());
    assert_eq!(completion.matches()[0].label, "mode");
    assert!(completion.matches()[0].insert.starts_with("/mode"));
    assert!(
        completion
            .matches()
            .iter()
            .position(|item| item.label == "model")
            .is_some_and(|index| index > 0),
        "model is a longer prefix match, not the exact command"
    );
}

#[test]
fn mid_text_slash_lists_skills_only() {
    let skills = sample_skills();
    let (mut completion, mut editor) = opened_with("hello /", &skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Skill);
    assert_eq!(completion.matches().len(), skills.len());
    assert!(completion.matches().iter().all(|item| item.is_skill));
    assert_eq!(completion.matches()[0].label, "skill:bug-analysis");
    assert_eq!(completion.matches()[0].insert, "/skill:bug-analysis");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "hello /skill:bug-analysis ");
    assert!(!completion.is_open());
}

#[test]
fn mid_text_double_slash_lists_commands() {
    let skills = sample_skills();
    let (mut completion, mut editor) = opened_with("hello //mo", &skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Command);
    assert_eq!(
        completion.matches().first().map(|item| item.label.as_str()),
        Some("model")
    );
    assert!(completion.matches().iter().all(|item| !item.is_skill));
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "hello //model ");
    assert!(!completion.is_open());
}

#[test]
fn cursor_between_slashes_only_completes_the_prefix_before_it() {
    let skills = sample_skills();
    let (completion, _) = opened_at("//model", 1, &skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);
    assert_eq!(completion.query(), "");

    let (completion, _) = opened_at("hello //model", 7, &skills);
    assert_eq!(completion.trigger(), Trigger::Skill);
    assert_eq!(completion.query(), "");
}

#[test]
fn mid_text_slash_without_a_skill_match_closes() {
    let skills = vec![skill("bug-analysis", "Triage a bug report", true)];
    let (completion, _) = opened_with("hello /model", &skills);
    assert_eq!(completion.trigger(), Trigger::Skill);
    assert!(!completion.is_open());
    assert!(completion.matches().is_empty());

    let (completion, _) = opened_with("hello /zzzz", &skills);
    assert!(!completion.is_open());
}

#[test]
fn tokens_that_do_not_start_with_slash_do_not_trigger() {
    for text in ["hello/", "http://", "see http://", "path/to"] {
        let (completion, _) = opened(text);
        assert!(!completion.is_open(), "{text}");
    }
}

#[test]
fn token_at_the_cursor_preserves_surrounding_text() {
    let skills = sample_skills();

    let (mut completion, mut editor) = opened_at("hello /bu world", 9, &skills);
    assert_eq!(completion.trigger(), Trigger::Skill);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "hello /skill:bug-analysis world");
    assert_eq!(editor.before_cursor(), "hello /skill:bug-analysis ");
    assert!(!completion.is_open());

    let (mut completion, mut editor) = opened_at("hello //mo rest", 10, &skills);
    assert_eq!(completion.trigger(), Trigger::Command);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "hello //model rest");
    assert_eq!(editor.before_cursor(), "hello //model ");

    let (mut completion, mut editor) = opened_at("/bug world", 4, &skills);
    assert_eq!(completion.trigger(), Trigger::Combined);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/skill:bug-analysis world");
}

#[test]
fn snapshot_parses_valid_skills_and_skips_invalid_or_oversized() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({
        "skill_paths": ["/secret/project/skills"],
        "skills": [
            {"name": "bug-analysis", "description": "Analyze bugs", "model_invocable": true},
            {"name": "manual-only", "description": "Run by hand", "model_invocable": false},
            {"name": "", "description": "empty name", "model_invocable": true},
            {"name": "bad name", "description": "space", "model_invocable": true},
            {"name": "bad\u{7}name", "description": "control", "model_invocable": true},
            {"name": "x".repeat(65), "description": "oversized name", "model_invocable": true},
            {"name": "long-description", "description": "y".repeat(257), "model_invocable": true},
            {"name": "missing-flag", "description": "Defaults to manual"},
            {"name": "clean", "description": "line\nbreak\twith\u{7}bell", "model_invocable": true}
        ]
    }));

    let names: Vec<_> = state
        .skills
        .iter()
        .map(|skill| skill.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["bug-analysis", "manual-only", "missing-flag", "clean"]
    );
    assert!(state.skills[0].model_invocable);
    assert!(!state.skills[1].model_invocable);
    assert!(!state.skills[2].model_invocable);
    assert_eq!(state.skills[3].description, "line break withbell");
    assert!(
        state
            .skills
            .iter()
            .all(|skill| !skill.name.contains("secret") && !skill.description.contains("secret"))
    );
    assert!(!format!("{:?}", state.skills).contains("/secret/project/skills"));
}

#[test]
fn snapshot_bounds_the_skill_count() {
    let mut state = ClientState::default();
    let skills: Vec<_> = (0..130)
        .map(|index| {
            json!({
                "name": format!("skill-{index:03}"),
                "description": "generated",
                "model_invocable": true
            })
        })
        .collect();
    state.accept_snapshot(json!({ "skills": skills }));
    assert_eq!(state.skills.len(), 128);
    assert_eq!(state.skills[0].name, "skill-000");
    assert_eq!(state.skills[127].name, "skill-127");
}

#[test]
fn snapshot_skills_render_slash_skill_completion_rows() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({
        "skills": [
            {"name": "bug-analysis", "description": "Triage a bug report", "model_invocable": true},
            {"name": "manual-only", "description": "Run by hand", "model_invocable": false}
        ]
    }));

    // `/` at line start combines commands with the snapshot's skills.
    let (completion, _) = opened_with("/", &state.skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);
    assert!(completion.matches().iter().any(|item| !item.is_skill));
    for name in ["bug-analysis", "manual-only"] {
        let row = completion
            .matches()
            .iter()
            .find(|item| item.label == format!("skill:{name}"))
            .unwrap_or_else(|| panic!("missing skill:{name} row"));
        assert!(row.is_skill);
        assert_eq!(row.kind, CompletionKind::Skill);
        assert_eq!(row.insert, format!("/skill:{name}"));
    }

    // Mid-text `/` lists only the snapshot's skill rows.
    let (completion, _) = opened_with("hello /", &state.skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Skill);
    assert_eq!(completion.matches().len(), state.skills.len());
    assert!(completion.matches().iter().all(|item| item.is_skill));
    assert_eq!(
        labels(&completion),
        ["skill:bug-analysis", "skill:manual-only"]
    );
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| item.insert.starts_with("/skill:"))
    );

    // `//` always lists commands only, even when the snapshot has skills.
    let (completion, _) = opened_with("//", &state.skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Command);
    assert_eq!(
        completion.matches().len(),
        commands_in(CommandContext::Chat).count()
    );
    assert!(completion.matches().iter().all(|item| !item.is_skill));
    assert!(
        !completion
            .matches()
            .iter()
            .any(|item| item.label.starts_with("skill:"))
    );

    // Mid-text `//` filters commands, not skills.
    let (mut completion, mut editor) = opened_with("hello //mo", &state.skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Command);
    assert_eq!(
        completion.matches().first().map(|item| item.label.as_str()),
        Some("model")
    );
    assert!(completion.matches().iter().all(|item| !item.is_skill));
    assert_eq!(completion.matches()[0].insert, "//model");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "hello //model ");
    assert!(!completion.is_open());
}

#[test]
fn empty_snapshot_skill_catalog_adds_no_skill_rows() {
    let mut state = ClientState::default();
    state.accept_snapshot(json!({ "skills": [] }));
    assert!(state.skills.is_empty());

    let (completion, _) = opened_with("/", &state.skills);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);
    assert!(!completion.matches().is_empty());
    assert!(completion.matches().iter().all(|item| !item.is_skill));
    assert!(
        !completion
            .matches()
            .iter()
            .any(|item| item.label.starts_with("skill:"))
    );

    let (completion, _) = opened_with("hello /", &state.skills);
    assert!(!completion.is_open());
    assert!(completion.matches().is_empty());
}

#[test]
fn popup_rect_stays_inside_narrow_areas() {
    let area = Rect::new(0, 0, 5, 6);
    let composer = Rect::new(8, 4, 20, 1);
    let rect = popup_rect(area, composer, 3);
    assert_eq!(rect, Rect::new(0, 1, 5, 3));
    assert!(rect.right() <= area.right());
    assert!(rect.bottom() <= area.bottom());

    let area = Rect::new(2, 1, 4, 3);
    let composer = Rect::new(9, 0, 30, 1);
    let rect = popup_rect(area, composer, 5);
    assert_eq!(rect, Rect::new(2, 1, 4, 3));
    assert_eq!((rect.x, rect.y), (area.x, area.y));
    assert_eq!((rect.width, rect.height), (area.width, area.height));
}

#[test]
fn popup_rect_places_above_or_below_the_composer() {
    let area = Rect::new(0, 0, 20, 10);
    let above = popup_rect(area, Rect::new(2, 8, 16, 1), 3);
    assert_eq!(above, Rect::new(2, 5, 16, 3));
    let below = popup_rect(area, Rect::new(2, 1, 16, 1), 3);
    assert_eq!(below, Rect::new(2, 2, 16, 3));
}

#[test]
fn popup_rows_use_typed_columns_without_descriptions() {
    let skills = sample_skills();
    let (completion, _) = opened_with("hello /", &skills);
    let buffer = render_completion(&completion, 80, 8);

    // Header and footer keep their existing text.
    assert!(
        rendered_row(&buffer, 0, 80).starts_with("Skills · 3 matches"),
        "{:?}",
        rendered_row(&buffer, 0, 80)
    );
    assert!(
        rendered_row(&buffer, 4, 80).contains("Tab insert · Enter send · Esc close"),
        "{:?}",
        rendered_row(&buffer, 4, 80)
    );

    let rows: Vec<String> = (1..=3).map(|y| rendered_row(&buffer, y, 80)).collect();
    assert!(rows.iter().all(|row| row.contains("Skill | ")), "{rows:?}");
    assert!(
        rows.iter().all(|row| row.matches(" | ").count() == 1),
        "{rows:?}"
    );
    let bug = rows
        .iter()
        .find(|row| row.contains("skill:bug-analysis"))
        .unwrap();
    assert!(bug.contains("Skill | skill:bug-analysis"), "{bug:?}");
    // Descriptions are no longer a column.
    assert!(
        rows.iter().all(|row| !row.contains("Triage")
            && !row.contains("Run by hand")
            && !row.contains("Ship the app")),
        "{rows:?}"
    );

    // Command rows use the same typed format.
    let (completion, _) = opened("//mo");
    let buffer = render_completion(&completion, 80, 6);
    let row = (1..=completion.matches().len() as u16)
        .map(|y| rendered_row(&buffer, y, 80))
        .find(|row| row.contains("model"))
        .unwrap();
    assert!(row.contains("Command | model"), "{row:?}");
    assert_eq!(row.matches(" | ").count(), 1, "{row:?}");

    // Filesystem rows use `File | NAME` or `Directory | NAME`.
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");
    let (completion, _) = opened_ws("@", &workspace);
    let buffer = render_completion(&completion, 80, 8);
    let rows: Vec<String> = (1..=completion.matches().len() as u16)
        .map(|y| rendered_row(&buffer, y, 80))
        .collect();
    assert!(
        rows.iter()
            .all(|row| row.contains("File | ") || row.contains("Directory | ")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .all(|row| !row.contains(" | dir") && !row.contains(" | file")),
        "{rows:?}"
    );
    assert!(
        rows.iter().any(|row| row.contains("Directory | docs/")),
        "{rows:?}"
    );
}

#[test]
fn popup_names_ellipsize_and_narrow_rows_degrade_to_type_or_separator() {
    let skills = sample_skills();
    let (completion, _) = opened_with("hello /", &skills);

    let buffer = render_completion(&completion, 24, 8);
    let first = rendered_row(&buffer, 1, 24);
    assert_eq!(first.chars().count(), 24, "{first:?}");
    assert!(first.contains("Skill | "), "{first:?}");
    assert!(first.ends_with('…') || first.ends_with("..."), "{first:?}");

    // Exactly enough for `Skill |`: keep the separator without a name.
    let buffer = render_completion(&completion, 9, 8);
    let row = rendered_row(&buffer, 1, 9);
    assert!(row.trim_end().ends_with("Skill |"), "{row:?}");
    assert!(!row.trim_end().ends_with(" | "), "{row:?}");

    // One cell narrower: the type remains without the separator.
    let buffer = render_completion(&completion, 8, 8);
    let row = rendered_row(&buffer, 1, 8);
    assert!(row.trim_end().ends_with("Skill"), "{row:?}");
    assert!(!row.contains('|'), "{row:?}");

    // Narrower rows still stay inside the popup width without panicking.
    for width in [1u16, 2, 3, 4, 5, 6, 7, 10, 20] {
        let buffer = render_completion(&completion, width, 8);
        let row = rendered_row(&buffer, 1, width);
        assert_eq!(row.chars().count(), width as usize, "{row:?}");
        assert!(!row.contains('\u{0}'), "{row:?}");
    }
}

#[test]
fn at_lists_workspace_files_and_directories() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");
    let (completion, _) = opened_ws("@", &workspace);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::File);
    assert_eq!(completion.query(), "");

    let labels = labels(&completion);
    for expected in [
        "docs/",
        "space dir/",
        "src/",
        "README.md",
        "quoted \"name\".txt",
        "space file.txt",
    ] {
        assert!(labels.contains(&expected), "missing {expected}: {labels:?}");
    }
    // Only direct children: nested paths are not listed.
    for nested in ["docs/guide.md", "src/lib.rs", "src/main.rs"] {
        assert!(
            !labels.contains(&nested),
            "recursed into {nested}: {labels:?}"
        );
    }
    assert_eq!(completion.matches().len(), 6);
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| item.kind == CompletionKind::FileSystem)
    );

    let first_file = completion
        .matches()
        .iter()
        .position(|item| item.is_file)
        .unwrap();
    assert!(
        completion.matches()[..first_file]
            .iter()
            .all(|item| !item.is_file)
    );
    assert!(
        completion.matches()[first_file..]
            .iter()
            .all(|item| item.is_file)
    );
}

#[test]
fn at_ranks_prefix_then_contiguous_then_scattered_matches() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    touch_dir(&workspace, ".pytest_cache");
    touch_dir(&workspace, "scripts");
    touch_dir(&workspace, "docs_scan");
    touch_dir(&workspace, "Scratch");
    write_file(&workspace, "opencode.jsonc", "{}");
    write_file(&workspace, "scale.md", "x");
    write_file(&workspace, "my_scale.md", "x");
    let (completion, _) = opened_ws("@sc", &workspace);
    assert_eq!(
        labels(&completion),
        [
            "Scratch/",
            "scripts/",
            "scale.md",
            "docs_scan/",
            "my_scale.md",
            ".pytest_cache/",
            "opencode.jsonc",
        ]
    );
    let (completion, _) = opened_ws("@SC", &workspace);
    assert_eq!(labels(&completion)[..2], ["Scratch/", "scripts/"]);
}

#[test]
fn at_ranks_inside_a_directory_and_keeps_empty_queries_directory_first() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    touch_dir(&workspace, "src/.pytest_cache");
    touch_dir(&workspace, "src/scripts");
    write_file(&workspace, "src/script.rs", "x");
    write_file(&workspace, "z.txt", "x");
    let (completion, _) = opened_ws("@src/sc", &workspace);
    assert_eq!(
        labels(&completion),
        ["./scripts/", "./script.rs", "./.pytest_cache/"]
    );
    let (completion, _) = opened_ws("@", &workspace);
    assert_eq!(labels(&completion), ["src/", "z.txt"]);
}

#[test]
fn at_filters_by_path_case_insensitively_and_fuzzy() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");

    let (completion, _) = opened_ws("@src/ma", &workspace);
    assert_eq!(completion.query(), "src/ma");
    assert_eq!(labels(&completion), ["./main.rs"]);
    assert_eq!(completion.matches()[0].insert, "@src/main.rs");

    let (completion, _) = opened_ws("@ReAd", &workspace);
    assert_eq!(labels(&completion), ["README.md"]);

    // Subsequence fuzzy matching finds README.md for `rdm`.
    let (completion, _) = opened_ws("@rdm", &workspace);
    assert!(labels(&completion).contains(&"README.md"));

    let (completion, _) = opened_ws("@file", &workspace);
    assert!(labels(&completion).contains(&"space file.txt"));
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| item.label.to_lowercase().contains("file"))
    );
}

#[test]
fn at_accepts_files_and_directories_without_a_trailing_space() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");

    let (mut completion, mut editor) = opened_ws("@src/ma", &workspace);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@src/main.rs");
    assert_eq!(editor.before_cursor(), "@src/main.rs");
    assert!(!completion.is_open());

    // A directory row only appears at its parent level; accepting it appends
    // the slash and moves the menu into that directory.
    let (mut completion, mut editor) = opened_ws("@src", &workspace);
    let src = completion
        .matches()
        .iter()
        .position(|item| item.label == "src/")
        .unwrap();
    completion.move_selection(src as isize);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@src/");
    assert!(!completion.is_open());

    // A named directory lists its immediate children with one-level names but
    // inserts the full trigger path.
    let (mut completion, mut editor) = opened_ws("@src/", &workspace);
    assert_eq!(labels(&completion), ["./lib.rs", "./main.rs"]);
    assert_eq!(completion.matches()[0].insert, "@src/lib.rs");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@src/lib.rs");
    assert!(!completion.is_open());

    let (mut completion, mut editor) = opened_ws("@read", &workspace);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@README.md");
}

#[test]
fn at_quotes_paths_with_spaces_and_escapes_quotes() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");

    let (mut completion, mut editor) = opened_ws("@file", &workspace);
    assert_eq!(completion.matches()[0].label, "space file.txt");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@\"space file.txt\"");

    let (mut completion, mut editor) = opened_ws("@dir", &workspace);
    assert_eq!(completion.matches()[0].label, "space dir/");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@\"space dir/\"");

    let (mut completion, mut editor) = opened_ws("@quoted", &workspace);
    assert_eq!(completion.matches()[0].label, "quoted \"name\".txt");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@\"quoted \\\"name\\\".txt\"");
}

#[test]
fn dot_slash_lists_the_workspace_and_inserts_the_prefix() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");

    let (completion, _) = opened_ws("./", &workspace);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Path);
    assert_eq!(completion.query(), "");
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| item.insert.starts_with("./") && !item.insert.starts_with("@"))
    );

    let (mut completion, mut editor) = opened_ws("./src/", &workspace);
    assert_eq!(labels(&completion), ["./lib.rs", "./main.rs"]);
    assert_eq!(completion.matches()[0].label, "./lib.rs");
    assert_eq!(completion.matches()[0].insert, "./src/lib.rs");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "./src/lib.rs");

    let (mut completion, mut editor) = opened_ws("./read", &workspace);
    assert_eq!(completion.matches()[0].label, "README.md");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "./README.md");

    let (completion, _) = opened_ws("./file", &workspace);
    assert_eq!(completion.matches()[0].insert, "./\"space file.txt\"");
}

#[test]
fn parent_and_home_tokens_insert_their_own_prefixes() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let sibling = root.path().join("sibling");
    let home = root.path().join("home");
    touch_dir(&workspace, "");
    touch_dir(&sibling, "");
    touch_dir(&home, "nested");
    write_file(&sibling, "nested.txt", "sibling");
    write_file(&home, "notes.md", "notes");
    write_file(&home, "nested/inside.txt", "inside");

    let (mut completion, mut editor) = opened_ws("../sib", &workspace);
    assert_eq!(completion.trigger(), Trigger::Path);
    assert_eq!(completion.query(), "sib");
    assert_eq!(completion.matches()[0].label, "sibling/");
    assert_eq!(completion.matches()[0].insert, "../sibling/");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "../sibling/");

    let (completion, _) = opened_ws("../work", &workspace);
    assert_eq!(completion.matches()[0].insert, "../workspace/");

    let (completion, _) = opened_ws("../sibling/", &workspace);
    assert_eq!(labels(&completion), ["./nested.txt"]);
    assert_eq!(completion.matches()[0].insert, "../sibling/nested.txt");

    let (mut completion, mut editor) = opened_home("~/not", &workspace, &home);
    assert_eq!(completion.trigger(), Trigger::Path);
    assert_eq!(completion.matches()[0].label, "notes.md");
    assert_eq!(completion.matches()[0].insert, "~/notes.md");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "~/notes.md");

    let (completion, _) = opened_home("~/nest", &workspace, &home);
    assert_eq!(completion.matches()[0].insert, "~/nested/");

    let (completion, _) = opened_home("~/nested/", &workspace, &home);
    assert_eq!(labels(&completion), ["./inside.txt"]);
    assert_eq!(completion.matches()[0].insert, "~/nested/inside.txt");
}

#[test]
fn file_tokens_need_a_word_boundary_and_a_supported_prefix() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");
    for text in [
        "hello/",
        "http://",
        "https://example.test/@file",
        "path/to",
        "user@example.com",
        "a./x",
        "~user/x",
    ] {
        let (completion, _) = opened_ws(text, &workspace);
        assert!(!completion.is_open(), "{text} unexpectedly opened");
    }

    // A bare slash at line start remains slash-command completion.
    let (completion, _) = opened_ws("/", &workspace);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::Combined);

    let (completion, _) = opened_ws("./", &workspace);
    assert_eq!(completion.trigger(), Trigger::Path);
    let (completion, _) = opened_ws("hi ~/", &workspace);
    assert_eq!(completion.trigger(), Trigger::Path);
}

#[cfg(unix)]
#[test]
fn symlinks_are_skipped_and_cannot_escape_the_workspace() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let outside = root.path().join("outside");
    touch_dir(&workspace, "src");
    touch_dir(&workspace, ".agent-work");
    touch_dir(&outside, "private");
    write_file(&workspace, "src/main.rs", "main");
    write_file(&workspace, ".agent-work/notes.txt", "notes");
    write_file(&outside, "private/secret.txt", "secret");
    symlink(&outside, workspace.join("escape")).unwrap();
    symlink(&outside, workspace.join(".agent-work/escape")).unwrap();
    symlink(
        outside.join("private/secret.txt"),
        workspace.join("secret-link"),
    )
    .unwrap();
    symlink(
        outside.join("private/secret.txt"),
        workspace.join(".agent-work/secret-link"),
    )
    .unwrap();

    let (completion, _) = opened_ws("@", &workspace);
    assert!(completion.is_open());
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| !item.label.contains("escape") && !item.label.contains("secret"))
    );

    // Hidden directories are listed one level at a time, but their symlinks
    // stay invisible.
    let (completion, _) = opened_ws("@.agent-work", &workspace);
    assert!(completion.is_open());
    assert_eq!(labels(&completion), [".agent-work/"]);
    let (completion, _) = opened_ws("@.agent-work/", &workspace);
    assert!(completion.is_open());
    let labels = labels(&completion);
    assert!(labels.contains(&"./notes.txt"), "{labels:?}");
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| !item.label.contains("escape") && !item.label.contains("secret"))
    );

    let (completion, _) = opened_ws("@escape/", &workspace);
    assert!(completion.is_open(), "the @ empty state should remain");
    assert!(completion.matches().is_empty());

    let (completion, _) = opened_ws("@.agent-work/escape/", &workspace);
    assert!(completion.is_open(), "the @ empty state should remain");
    assert!(completion.matches().is_empty());

    let (completion, _) = opened_ws("./escape/", &workspace);
    assert!(!completion.is_open());
    assert!(completion.matches().is_empty());

    let (completion, _) = opened_ws("./.agent-work/escape/", &workspace);
    assert!(!completion.is_open());
    assert!(completion.matches().is_empty());

    let (completion, _) = opened_ws("@../outside", &workspace);
    assert!(!completion.is_open());
    assert!(completion.matches().is_empty());

    let (completion, _) = opened_ws("./../outside", &workspace);
    assert!(!completion.is_open());
}

#[test]
fn parent_traversal_beyond_the_token_base_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    touch_dir(&workspace, "");

    // An explicit `../` token may list the workspace parent, but its query may
    // not climb higher, and `@`/`./` may not cross the workspace boundary.
    let (completion, _) = opened_ws("../../workspace", &workspace);
    assert!(!completion.is_open());

    let (completion, _) = opened_ws("@../workspace", &workspace);
    assert!(!completion.is_open());

    let (completion, _) = opened_ws("./../workspace", &workspace);
    assert!(!completion.is_open());

    let (completion, _) = opened_ws("./.agent-work/../../workspace", &workspace);
    assert!(!completion.is_open());

    let (completion, _) = opened_ws("@.agent-work/../..", &workspace);
    assert!(!completion.is_open());

    let (completion, _) = opened_home("~/.config/../..", &workspace, root.path());
    assert!(!completion.is_open());

    let (completion, _) = opened_home("~/../workspace", &workspace, root.path());
    assert!(!completion.is_open());
}

#[test]
fn hidden_paths_are_listed_except_for_hard_exclusions() {
    let root = hidden_workspace_fixture();
    let workspace = root.path().join("workspace");

    for token in ["@", "./"] {
        // The base lists only direct children, including hidden directories.
        let (completion, _) = opened_ws(token, &workspace);
        assert!(completion.is_open(), "{token}");
        assert_eq!(labels(&completion), [".agent-work/", "visible.txt"]);
        for item in completion.matches() {
            for forbidden in [".git", "target", "node_modules"] {
                assert!(
                    !item.label.starts_with(forbidden)
                        && !item.label.contains(&format!("/{forbidden}/")),
                    "{} leaked into {}",
                    forbidden,
                    item.label
                );
            }
        }

        // Entering the hidden directory lists its immediate contents, still
        // without recursing into descendants.
        let (completion, _) = opened_ws(&format!("{token}.agent-work/"), &workspace);
        assert!(completion.is_open(), "{token}.agent-work/");
        assert_eq!(labels(&completion), ["./subdir/", "./notes.txt"]);
        for item in completion.matches() {
            for forbidden in [".git", "target", "node_modules"] {
                assert!(
                    !item.label.starts_with(forbidden)
                        && !item.label.contains(&format!("/{forbidden}/")),
                    "{} leaked into {}",
                    forbidden,
                    item.label
                );
            }
        }
    }
}

#[test]
fn dot_slash_hidden_directory_lists_contents_directories_first() {
    let root = hidden_workspace_fixture();
    let workspace = root.path().join("workspace");

    let (mut completion, mut editor) = opened_ws("./.agent-work", &workspace);
    assert!(completion.is_open());
    assert_eq!(completion.query(), ".agent-work");
    assert_eq!(labels(&completion), [".agent-work/"]);
    assert_eq!(completion.matches()[0].insert, "./.agent-work/");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "./.agent-work/");

    // A typed directory suffix lists only that directory's immediate children,
    // with one-level names and the full insertion path.
    let (completion, _) = opened_ws("./.agent-work/", &workspace);
    assert!(completion.is_open());
    assert_eq!(labels(&completion), ["./subdir/", "./notes.txt"]);
    assert_eq!(completion.matches()[0].insert, "./.agent-work/subdir/");
    assert_eq!(completion.matches()[1].insert, "./.agent-work/notes.txt");

    // Accepting the file keeps the `./` trigger prefix.
    let (mut completion, mut editor) = opened_ws("./.agent-work/", &workspace);
    let notes = completion
        .matches()
        .iter()
        .position(|item| item.label == "./notes.txt")
        .unwrap();
    completion.move_selection(notes as isize);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "./.agent-work/notes.txt");
}

#[test]
fn at_hidden_directory_lists_and_accepts_contents() {
    let root = hidden_workspace_fixture();
    let workspace = root.path().join("workspace");

    let (mut completion, mut editor) = opened_ws("@.agent-work", &workspace);
    assert!(completion.is_open());
    assert_eq!(completion.trigger(), Trigger::File);
    assert_eq!(labels(&completion), [".agent-work/"]);
    assert_eq!(completion.matches()[0].insert, "@.agent-work/");
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@.agent-work/");

    // The slash moves the menu one level in; rows show `./name` but insert the
    // full trigger path.
    let (completion, _) = opened_ws("@.agent-work/", &workspace);
    assert_eq!(labels(&completion), ["./subdir/", "./notes.txt"]);
    assert_eq!(completion.matches()[0].insert, "@.agent-work/subdir/");
    assert_eq!(completion.matches()[1].insert, "@.agent-work/notes.txt");

    let (mut completion, mut editor) = opened_ws("@.agent-work/sub", &workspace);
    assert_eq!(labels(&completion), ["./subdir/"]);
    assert_eq!(completion.matches()[0].insert, "@.agent-work/subdir/");
    completion.move_selection(0);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@.agent-work/subdir/");
}

#[test]
fn at_agent_work_lists_one_level_at_a_time() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    write_file(&workspace, ".agent-work/references/a.md", "a");
    write_file(&workspace, ".agent-work/references/nested/b.md", "b");
    write_file(&workspace, ".agent-work/skills/review/SKILL.md", "skill");

    let (completion, _) = opened_ws("@.agent-work/", &workspace);
    assert!(completion.is_open());
    assert_eq!(labels(&completion), ["./references/", "./skills/"]);
    assert_eq!(completion.matches()[0].insert, "@.agent-work/references/");
    assert_eq!(completion.matches()[1].insert, "@.agent-work/skills/");
    for item in completion.matches() {
        assert!(
            !item.label.contains("a.md")
                && !item.label.contains("b.md")
                && !item.label.contains("SKILL.md"),
            "nested path leaked into {}",
            item.label
        );
    }

    // The next level is separate: no recursive descent in one menu.
    let (completion, _) = opened_ws("@.agent-work/references/", &workspace);
    assert!(completion.is_open());
    assert_eq!(labels(&completion), ["./nested/", "./a.md"]);
    assert_eq!(
        completion.matches()[0].insert,
        "@.agent-work/references/nested/"
    );
    assert_eq!(
        completion.matches()[1].insert,
        "@.agent-work/references/a.md"
    );

    let (completion, _) = opened_ws("@.agent-work/references/nested/", &workspace);
    assert_eq!(labels(&completion), ["./b.md"]);
    assert_eq!(
        completion.matches()[0].insert,
        "@.agent-work/references/nested/b.md"
    );
}

#[test]
fn hidden_paths_with_spaces_stay_quoted() {
    let root = hidden_workspace_fixture();
    let workspace = root.path().join("workspace");
    write_file(&workspace, ".agent-work/space notes.txt", "spaced");

    let (mut completion, mut editor) = opened_ws("@.agent-work/", &workspace);
    let spaced = completion
        .matches()
        .iter()
        .position(|item| item.label == "./space notes.txt")
        .unwrap();
    completion.move_selection(spaced as isize);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "@\".agent-work/space notes.txt\"");

    let (completion, _) = opened_ws("./.agent-work/", &workspace);
    assert!(
        completion
            .matches()
            .iter()
            .any(|item| item.insert == "./\".agent-work/space notes.txt\"")
    );
}

#[test]
fn parent_and_home_hidden_paths_complete() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let home = root.path().join("home");
    touch_dir(&workspace, "");
    write_file(root.path(), ".sibling/notes.txt", "sibling");
    write_file(&home, ".config/notes.txt", "config");

    let (completion, _) = opened_ws("../.sibl", &workspace);
    assert!(completion.is_open());
    assert_eq!(completion.matches()[0].label, ".sibling/");
    assert_eq!(completion.matches()[0].insert, "../.sibling/");

    let (completion, _) = opened_home("~/.conf", &workspace, &home);
    assert!(completion.is_open());
    assert_eq!(completion.matches()[0].label, ".config/");
    assert_eq!(completion.matches()[0].insert, "~/.config/");
}

#[test]
fn matches_are_sorted_directories_first_then_case_insensitive() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    touch_dir(&workspace, "Zeta");
    touch_dir(&workspace, "alpha");
    write_file(&workspace, "Bravo.txt", "b");
    write_file(&workspace, "apple.txt", "a");
    write_file(&workspace, "zulu.txt", "z");

    let (completion, _) = opened_ws("@", &workspace);
    assert_eq!(
        labels(&completion),
        ["alpha/", "Zeta/", "apple.txt", "Bravo.txt", "zulu.txt"]
    );
}

#[test]
fn file_matches_are_capped_at_256() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    for index in 0..300 {
        write_file(&workspace, &format!("cap/file-{index:03}.txt"), "generated");
    }

    let (completion, _) = opened_ws("@cap/", &workspace);
    assert_eq!(completion.matches().len(), 256);
    assert!(completion.matches().iter().all(|item| item.is_file));
    assert_eq!(completion.matches()[0].label, "./file-000.txt");
    assert_eq!(completion.matches()[0].insert, "@cap/file-000.txt");
    assert_eq!(completion.matches()[255].label, "./file-255.txt");

    // There is no recursive search from the base for names inside `cap/`.
    let (completion, _) = opened_ws("@file-", &workspace);
    assert!(completion.is_open());
    assert!(completion.matches().is_empty());
}

#[test]
fn acceptance_preserves_the_suffix_and_cursor() {
    let root = workspace_fixture();
    let workspace = root.path().join("workspace");

    let (mut completion, mut editor) = opened_ws_at("hello @src world", 10, &workspace);
    assert_eq!(completion.trigger(), Trigger::File);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "hello @src/ world");
    assert_eq!(editor.before_cursor(), "hello @src/");
    assert!(!completion.is_open());

    let (mut completion, mut editor) = opened_ws_at("x ./read y", 8, &workspace);
    assert_eq!(completion.trigger(), Trigger::Path);
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "x ./README.md y");
    assert_eq!(editor.before_cursor(), "x ./README.md");
    assert!(!completion.is_open());
}

#[test]
fn missing_invalid_or_non_directory_workspaces_close_file_completion() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    let file = root.path().join("workspace-file");
    fs::write(&file, "not a directory").unwrap();

    for workspace in [None, Some(missing.as_path()), Some(file.as_path())] {
        for text in ["@src", "@", "./src"] {
            let editor = editor(text);
            let mut completion = Completion::default();
            completion.refresh_with_home(&editor, true, &[], workspace, None);
            assert!(!completion.is_open(), "{text} opened for {workspace:?}");
            assert!(completion.matches().is_empty());
        }
    }

    let valid = root.path().join("valid");
    touch_dir(&valid, "");
    let editor = editor("@src");
    let mut completion = Completion::default();
    completion.refresh_with_home(&editor, true, &[], Some(&valid), None);
    assert!(
        completion.is_open(),
        "@ keeps its empty state on a valid root"
    );
    assert!(completion.matches().is_empty());
}

#[test]
fn fs_command_completes_workspace_paths_without_replacing_the_command() {
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join("references")).unwrap();
    let (mut completion, mut editor) = opened_ws("/fs re", root.path());
    assert!(completion.is_open(), "expected /fs path completion");
    let labels: Vec<_> = completion
        .matches()
        .iter()
        .map(|item| item.label.clone())
        .collect();
    assert!(
        labels.iter().any(|label| label.contains("references")),
        "{labels:?}"
    );
    assert!(completion.handle_key(key(KeyCode::Tab), &mut editor));
    assert_eq!(editor.text(), "/fs references/");
}

#[test]
fn absolute_mentions_list_root_without_a_workspace_and_insert_exact_paths() {
    let mut completion = Completion::default();
    completion.refresh(&editor("@/"), true, &[]);
    assert!(completion.is_open());
    assert!(!completion.matches().is_empty());
    assert!(completion.matches().len() <= 256);
    assert!(
        completion
            .matches()
            .iter()
            .all(|item| item.insert.starts_with("@/"))
    );

    let root = tempfile::tempdir().unwrap();
    write_file(root.path(), "alpha.txt", "not loaded");
    let input = format!("@{}/alpha", root.path().display());
    let mut editor = editor(&input);
    completion.refresh(&editor, true, &[]);
    assert_eq!(completion.matches().len(), 1);
    assert!(completion.accept(&mut editor));
    assert_eq!(
        editor.text(),
        format!("@{}/alpha.txt", root.path().display())
    );
}

#[test]
fn absolute_empty_missing_and_unreadable_directories_never_reuse_matches() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    write_file(root.path(), "visible.txt", "x");
    touch_dir(root.path(), "empty");
    touch_dir(root.path(), "unreadable");
    let unreadable = root.path().join("unreadable");
    write_file(&unreadable, "hidden.txt", "x");
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    let mut completion = Completion::default();
    for directory in ["empty", "missing", "unreadable"] {
        completion.refresh(&editor(&format!("@{}/", root.path().display())), true, &[]);
        assert!(!completion.matches().is_empty());
        completion.refresh(
            &editor(&format!("@{}/{directory}/", root.path().display())),
            true,
            &[],
        );
        let empty = completion.matches().is_empty();
        if directory == "unreadable" {
            fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert!(empty, "{directory} must not fall back to another directory");
        assert!(completion.is_open(), "@ keeps its established empty state");
    }
}

#[test]
fn absolute_directory_acceptance_opens_only_its_immediate_children() {
    let root = tempfile::tempdir().unwrap();
    for (directory, escaped) in [
        ("child", "child"),
        ("child space", "child space"),
        ("child \"quote\"", "child \\\"quote\\\""),
        ("child \\slash", "child \\\\slash"),
    ] {
        let parent = tempfile::tempdir_in(root.path()).unwrap();
        write_file(
            parent.path(),
            &format!("{directory}/grandchild/deep.txt"),
            "x",
        );
        write_file(parent.path(), &format!("{directory}/leaf.txt"), "x");
        let mut editor = editor(&format!("@{}/chi", parent.path().display()));
        let mut completion = Completion::default();
        completion.refresh(&editor, true, &[]);
        assert!(completion.accept(&mut editor));
        let path = format!("{}/{escaped}/", parent.path().display());
        let expected = if directory.contains(' ') {
            format!("@\"{path}\"")
        } else {
            format!("@{path}")
        };
        assert_eq!(editor.text(), expected);
        completion.refresh(&editor, true, &[]);
        assert_eq!(labels(&completion), ["./grandchild/", "./leaf.txt"]);
    }
}

#[test]
fn absolute_names_keep_quotes_unicode_and_backslashes_in_one_token() {
    let root = tempfile::tempdir().unwrap();
    for (name, quoted) in [
        ("space name.txt", "space name.txt"),
        ("café.txt", "café.txt"),
        ("quote\"name.txt", "quote\"name.txt"),
        ("back\\slash.txt", "back\\slash.txt"),
        ("quote \"name\".txt", "quote \\\"name\\\".txt"),
        ("back \\slash.txt", "back \\\\slash.txt"),
    ] {
        let directory = tempfile::tempdir_in(root.path()).unwrap();
        write_file(directory.path(), name, "x");
        let mut editor = editor(&format!("@{}/", directory.path().display()));
        let mut completion = Completion::default();
        completion.refresh(&editor, true, &[]);
        assert!(completion.accept(&mut editor));
        let path = format!("{}/{quoted}", directory.path().display());
        let expected = if name.chars().any(char::is_whitespace) {
            format!("@\"{path}\"")
        } else {
            format!("@{path}")
        };
        assert_eq!(editor.text(), expected, "{name}");
    }
}

#[test]
fn absolute_completion_preserves_prose_and_the_suffix_after_a_mid_token_cursor() {
    let root = tempfile::tempdir().unwrap();
    write_file(root.path(), "alpha.txt", "x");
    let prefix = format!("before @{}/al", root.path().display());
    for suffix in [" after", "TAIL after"] {
        let mut editor = editor_at(&format!("{prefix}{suffix}"), prefix.chars().count());
        let mut completion = Completion::default();
        completion.refresh(&editor, true, &[]);
        assert!(completion.accept(&mut editor));
        let inserted = format!("before @{}/alpha.txt", root.path().display());
        assert_eq!(editor.text(), format!("{inserted}{suffix}"));
        assert_eq!(editor.before_cursor(), inserted);
    }
}

#[test]
fn absolute_scans_keep_entry_and_match_caps_cache_and_explicit_refresh() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..4098 {
        write_file(root.path(), &format!("file-{index:05}.txt"), "x");
    }
    let mut editor = editor(&format!("@{}/file", root.path().display()));
    let mut completion = Completion::default();
    completion.refresh(&editor, true, &[]);
    assert_eq!(completion.matches().len(), 256);
    assert!(completion.is_partial());
    let snapshot = labels(&completion)
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let buffer = render_completion(&completion, 70, 10);
    let text = buffer
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("partial list") && text.contains("Ctrl+R refresh"));
    for entry in fs::read_dir(root.path()).unwrap() {
        fs::remove_file(entry.unwrap().path()).unwrap();
    }
    completion.refresh(&editor, true, &[]);
    assert_eq!(labels(&completion), snapshot);
    assert!(completion.handle_key(KeyEvent::new(KeyCode::Char('r'), M::CONTROL), &mut editor));
    completion.refresh(&editor, true, &[]);
    assert!(completion.matches().is_empty());
    assert!(!completion.is_partial());
}

#[test]
fn absolute_queries_keep_symlink_traversal_control_and_length_restrictions() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write_file(outside.path(), "secret.txt", "x");
    symlink(outside.path(), root.path().join("link")).unwrap();
    symlink(
        outside.path().join("secret.txt"),
        root.path().join("file-link"),
    )
    .unwrap();
    write_file(root.path(), "control\u{7}name", "x");
    let (completion, _) = opened_ws(&format!("@{}/", root.path().display()), root.path());
    assert!(completion.matches().is_empty());
    let (completion, _) = opened_ws(&format!("@{}/link/", root.path().display()), root.path());
    assert!(completion.matches().is_empty());
    for input in [
        "@/../".to_owned(),
        "@//etc/".to_owned(),
        format!("@/{}", "x".repeat(4097)),
        "@/bad\u{7}".to_owned(),
    ] {
        let (completion, _) = opened_ws(&input, root.path());
        assert!(!completion.is_open(), "{input:?}");
    }
    let (completion, _) = opened_ws("@../", root.path());
    assert!(
        !completion.is_open(),
        "relative containment must not change"
    );
}

#[test]
fn absolute_scope_survives_missing_workspaces_and_replaces_old_scope_results() {
    let root = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    write_file(root.path(), "absolute.txt", "x");
    write_file(workspace.path(), "relative.txt", "x");
    let mut completion = Completion::default();
    let absolute = editor(&format!("@{}/", root.path().display()));
    for workspace in [
        None,
        Some(workspace.path()),
        Some(Path::new("/absent-workspace")),
    ] {
        completion.refresh_with_workspace(&absolute, true, &[], workspace);
        assert_eq!(labels(&completion), ["./absolute.txt"]);
    }
    completion.refresh_with_workspace(&editor("@"), true, &[], Some(workspace.path()));
    assert_eq!(labels(&completion), ["relative.txt"]);
    completion.refresh_with_workspace(&absolute, true, &[], None);
    assert_eq!(labels(&completion), ["./absolute.txt"]);
}

#[test]
fn absolute_mentions_stay_literal_on_submission_and_text_paste() {
    use spore_protocol::Command;
    use spore_tui::commands::Interaction;
    let root = tempfile::tempdir().unwrap();
    write_file(
        root.path(),
        "note.txt",
        "PRIVATE_PAYLOAD_NOT_FOR_SUBMISSION",
    );
    let paths = [root.path().join("note.txt"), root.path().join("absent.png")];
    for path in paths {
        let text = format!("inspect @{}", path.display());
        let mut editor = Editor::default();
        editor.insert_paste(&text);
        let mut state = ClientState::default();
        state.ready = true;
        let mut interaction = Interaction::default();
        let action = interaction
            .submit(&editor.expanded_text(), &mut state)
            .unwrap()
            .unwrap();
        let Command::Prompt {
            text: submitted,
            attachments,
            ..
        } = action.command
        else {
            panic!("expected a literal prompt");
        };
        assert_eq!(submitted, text);
        assert!(attachments.is_empty());
        assert!(!submitted.contains("PRIVATE_PAYLOAD"));
        assert!(
            interaction
                .attach_pasted_path(&format!("@{}", path.display()), root.path(), None)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn absolute_image_paste_keeps_private_copy_and_size_and_count_limits() {
    use spore_tui::commands::Interaction;
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let images = root.path().join("session/images");
    let mut interaction = Interaction::default();
    for index in 0..8u8 {
        let path = root.path().join(format!("image-{index}.png"));
        let bytes = [b"\x89PNG\r\n\x1a\n".as_slice(), &[index]].concat();
        fs::write(&path, bytes).unwrap();
        assert!(
            interaction
                .attach_pasted_path(
                    &format!("@{}", path.display()),
                    &workspace,
                    Some((&images, "absolute-test"))
                )
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(interaction.pending_attachments().len(), 8);
    assert!(
        interaction
            .pending_attachments()
            .iter()
            .all(|path| path.starts_with("spore-session://absolute-test/"))
    );
    let extra = root.path().join("extra.png");
    fs::write(&extra, b"\x89PNG\r\n\x1a\nextra").unwrap();
    assert!(
        interaction
            .attach_pasted_path(
                extra.to_str().unwrap(),
                &workspace,
                Some((&images, "absolute-test"))
            )
            .is_err()
    );
    let oversized = root.path().join("oversized.png");
    fs::File::create(&oversized)
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    assert!(
        Interaction::default()
            .attach_pasted_path(oversized.to_str().unwrap(), &workspace, None)
            .is_err()
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&images).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for entry in fs::read_dir(&images).unwrap() {
        assert_eq!(
            entry.unwrap().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
