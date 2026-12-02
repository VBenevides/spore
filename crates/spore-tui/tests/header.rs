use ratatui::{Terminal, backend::TestBackend};
use spore_tui::{
    ClientState, Editor, header,
    pages::{DetachedPage, Pager},
    theme::{ColorMode, Theme},
};
#[test]
fn header_has_only_confirmed_page_labels_and_optional_markers() {
    let theme = Theme::new(ColorMode::TrueColor, false);
    for (detached, favorite, archived, suffix) in [
        (false, false, None, ""),
        (true, false, None, " - [DETACHED]"),
        (false, true, None, " - FAVORITE"),
        (false, false, Some(false), ""),
        (false, false, Some(true), " - ARCHIVED"),
        (true, true, None, " - [DETACHED] - FAVORITE"),
        (true, false, Some(true), " - [DETACHED] - ARCHIVED"),
        (
            true,
            true,
            Some(true),
            " - [DETACHED] - FAVORITE - ARCHIVED",
        ),
    ] {
        let p = Pager {
            index: Some(12),
            total: 9999,
            detached,
            favorite,
            archived,
            ..Default::default()
        };
        assert_eq!(
            header::line(&p, theme).to_string(),
            format!("Page 13/9999{suffix}")
        );
    }
    assert_eq!(
        header::line(&Pager::default(), theme).to_string(),
        "Page 0/0"
    );
}
#[test]
fn navigation_hints_fit_without_displacing_page_markers() {
    let page = Pager {
        favorite: true,
        archived: Some(true),
        ..Default::default()
    };
    for ascii in [false, true] {
        for mode in [ColorMode::TrueColor, ColorMode::None] {
            let theme = Theme::new(mode, ascii);
            let wide = header::line_at(&page, theme, 200).to_string();
            for label in [
                "FAVORITE",
                "ARCHIVED",
                "Alt+End",
                "Ctrl+Alt+",
                "Ctrl+Home/End",
                "/h/l",
            ] {
                assert!(wide.contains(label), "{wide}");
            }
            if ascii {
                assert!(wide.contains("Alt+Left/Right/h/l"));
                assert!(!wide.contains('←'));
            }
            for width in [40, 60, 80] {
                let narrow = header::line_at(&page, theme, width);
                assert_eq!(narrow.to_string(), header::line(&page, theme).to_string());
                assert!(narrow.width() <= usize::from(width));
            }
        }
    }
}

#[test]
fn header_names_only_the_page_the_reader_holds() {
    let theme = Theme::new(ColorMode::TrueColor, false);
    let p = Pager {
        index: Some(99),
        total: 101,
        detached_pages: vec![DetachedPage {
            session: "side-session".into(),
            index: Some(100),
            total: 102,
            origin: 99,
            origin_total: 101,
            ordinal: 1,
        }],
        ..Default::default()
    };
    // A registered detached page does not change the header of the main page
    // the reader holds.
    assert_eq!(header::line(&p, theme).to_string(), "Page 100/101");
}
#[test]
fn a_detached_page_shows_its_origin_page_and_ordinal() {
    let theme = Theme::new(ColorMode::TrueColor, false);
    let mut p = Pager {
        index: Some(0),
        total: 3,
        detached: true,
        main_total: 9999,
        view_detached: Some("side-session".into()),
        detached_pages: vec![DetachedPage {
            session: "side-session".into(),
            index: Some(1),
            total: 2,
            origin: 12,
            origin_total: 9999,
            ordinal: 1,
        }],
        ..Default::default()
    };
    assert_eq!(
        header::line(&p, theme).to_string(),
        "Page 13/9999 - Detached [1]"
    );
    // The denominator follows the main session, not the side session's total.
    p.main_total = 10_001;
    assert_eq!(
        header::line(&p, theme).to_string(),
        "Page 13/10001 - Detached [1]"
    );
    // An unregistered detached page keeps the generic marker.
    p.view_detached = Some("unknown-session".into());
    assert_eq!(header::line(&p, theme).to_string(), "Page 1/3 - [DETACHED]");
}
#[test]
fn bar_fills_its_row_without_overwriting_chat_or_showing_branding() {
    for width in [1, 18, 45, 80, 120] {
        let mut state = ClientState::default();
        state.preferences.colors = false;
        state.entries.push(spore_tui::Entry {
            role: "assistant".into(),
            text: "sentinel chat".into(),
            turn: None,
            tool_id: None,
            images: Vec::new(),
        });
        state.pages.index = Some(0);
        state.pages.total = 1;
        state.pages.favorite = true;
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal
            .draw(|f| spore_tui::ui::draw(f, &state, &Editor::default(), 0))
            .unwrap();
        let bar = (0..width)
            .map(|x| terminal.backend().buffer()[(x, 0)].symbol())
            .collect::<String>();
        assert!(!bar.contains("Spore"));
        assert!(!bar.contains("Working"));
        assert!(!bar.contains("Elapsed"));
        if width >= 45 {
            assert!(bar.contains("Page 1/1 - FAVORITE"));
        }
    }
}
