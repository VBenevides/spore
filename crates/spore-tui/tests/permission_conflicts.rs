use serde_json::json;
use spore_tui::commands::permissions::{List, State};

#[test]
fn conflict_evidence_marks_both_tabs_and_keeps_row_identity() {
    let mut menu = State::from_result(&json!({
        "deny_write":["~/Projects"], "writable_roots":["/home/u/Projects/spore"],
        "conflicts":[{"winner_list":"deny_write","winner_index":0,
            "shadowed_list":"writable_roots","shadowed_index":0,
            "message":"deny_write wins over writable_roots"}]
    }));
    assert!(menu.has_conflict(List::DenyWrite));
    assert!(menu.has_conflict(List::WritableRoots));
    assert!(!menu.has_conflict(List::DenyRead));
    assert!(menu.conflict(List::DenyWrite, 0).unwrap().0);
    menu.set_tab(List::WritableRoots);
    assert!(!menu.display_conflict(0).unwrap().0);
    assert!(menu.display_rows()[0].0.contains("deny_write wins"));
    assert_eq!(menu.current_row(), Some("/home/u/Projects/spore"));
    menu.apply_result(&json!({"writable_roots":["/home/u/Projects/spore"]}));
    assert!(!menu.has_conflict(List::WritableRoots));
    assert_eq!(menu.current_row(), Some("/home/u/Projects/spore"));
}

#[test]
fn empty_or_older_payload_has_no_conflicts() {
    let menu = State::from_result(&json!({}));
    for list in List::ALL {
        assert!(!menu.has_conflict(list));
    }
    assert!(menu.display_conflict(0).is_none());
}

#[test]
fn informational_overlaps_keep_details_without_error_highlights() {
    for kind in ["partial", "possible"] {
        let mut menu = State::from_result(&json!({
            "deny_write":["/project/private"], "writable_roots":["/project"],
            "backend":"bubblewrap",
            "conflicts":[{"winner_list":"deny_write","winner_index":0,
                "shadowed_list":"writable_roots","shadowed_index":0,
                "kind":kind,"message":format!("{kind} overlap: protected files remain blocked")}]
        }));
        for list in [List::DenyWrite, List::WritableRoots] {
            menu.set_tab(list);
            assert!(!menu.has_conflict(list));
            assert!(menu.display_conflict(0).is_none());
            assert!(menu.conflict(list, 0).is_some());
            assert!(menu.display_rows()[0].0.contains(kind));
        }
    }
}

#[test]
fn blocking_overlap_takes_priority_over_informational_overlaps() {
    let mut menu = State::from_result(&json!({
        "deny_write":["/project/private", "/project"], "writable_roots":["/project"],
        "backend":"bubblewrap",
        "conflicts":[
            {"winner_list":"deny_write","winner_index":0,"shadowed_list":"writable_roots",
             "shadowed_index":0,"kind":"possible","message":"possible overlap"},
            {"winner_list":"deny_write","winner_index":1,"shadowed_list":"writable_roots",
             "shadowed_index":0,"kind":"blocking","message":"blocked root"}
        ]
    }));
    menu.set_tab(List::WritableRoots);
    assert!(menu.has_conflict(List::WritableRoots));
    assert_eq!(menu.display_conflict(0), Some((false, "blocked root")));
    assert!(menu.display_rows()[0].0.contains("blocked root"));
}

#[test]
fn informational_overlaps_render_without_red_or_yellow_backgrounds() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    use spore_tui::{
        ClientState, Editor,
        commands::{Interaction, Pending},
    };
    for kind in ["partial", "possible"] {
        let mut ui = Interaction::default();
        ui.track("permissions".into(), Pending::PermissionList);
        ui.receive(
            &json!({"id":"permissions","result":{"permissions":{
                "deny_write":["/project/private"],"writable_roots":["/project"],
                "backend":"bubblewrap","conflicts":[{
                    "winner_list":"deny_write","winner_index":0,
                    "shadowed_list":"writable_roots","shadowed_index":0,
                    "kind":kind,"message":format!("{kind} overlap")
                }]
            }}}),
            &mut ClientState::default(),
        );
        for list in [List::DenyWrite, List::WritableRoots] {
            ui.permissions.as_mut().unwrap().set_tab(list);
            ui.refresh_permission_picker();
            let mut terminal = Terminal::new(TestBackend::new(100, 18)).unwrap();
            let mut state = ClientState::default();
            state.preferences.colors = true;
            terminal
                .draw(|frame| spore_tui::components::draw(frame, &ui, &Editor::default(), &state))
                .unwrap();
            let buffer = terminal.backend().buffer();
            for cell in &buffer.content {
                assert!(
                    ![Color::Red, Color::LightRed, Color::Yellow].contains(&cell.bg),
                    "{kind}: {list:?}"
                );
            }
        }
    }
}

#[test]
fn conflict_backgrounds_distinguish_tabs_winners_and_shadowed_rows() {
    use ratatui::{Terminal, backend::TestBackend, style::Color};
    use spore_tui::{
        ClientState, Editor,
        commands::{Interaction, Pending},
        theme::{Theme, Token},
    };
    let colors = Theme::current(true).color(Token::Error) != Color::Reset;
    let mut ui = Interaction::default();
    ui.track("permissions".into(), Pending::PermissionList);
    ui.receive(
        &json!({"id":"permissions","result":{"permissions":{
            "deny_write":["/blocked"],"writable_roots":["/blocked/project"],
            "backend":"bubblewrap", "conflicts":[{
                "winner_list":"deny_write","winner_index":0,
                "shadowed_list":"writable_roots","shadowed_index":0,"message":"write blocked"
            }]
        }}}),
        &mut ClientState::default(),
    );
    for (list, expected) in [
        (List::DenyWrite, Color::Yellow),
        (List::WritableRoots, Color::LightRed),
    ] {
        ui.permissions.as_mut().unwrap().set_tab(list);
        ui.refresh_permission_picker();
        let mut terminal = Terminal::new(TestBackend::new(100, 18)).unwrap();
        let mut state = ClientState::default();
        state.preferences.colors = true;
        terminal
            .draw(|frame| spore_tui::components::draw(frame, &ui, &Editor::default(), &state))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let backgrounds: Vec<_> = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| buffer[(x, y)].bg))
            .collect();
        if colors {
            assert!(
                backgrounds.contains(&Color::Red),
                "conflicting tabs must be red"
            );
            assert!(
                backgrounds.contains(&expected),
                "the conflict row must use {expected:?}"
            );
        } else {
            assert!(!backgrounds.contains(&Color::Red));
            assert!(!backgrounds.contains(&expected));
        }
    }
}
