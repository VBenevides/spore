use serde_json::json;
use spore_tui::{
    ClientState,
    commands::{Interaction, Pending},
    footer::{Segment, StatusPreset},
    settings::Preferences,
    theme::{ThemeName, set_active_theme},
};
#[test]
fn preferences_load_without_opening_settings_and_invalid_values_do_not_apply() {
    let mut p = Preferences::default();
    p.read(&json!({"entries":[{"key":"interface.colors","value":false},{"key":"interface.tool_details","value":true},{"key":"interface.footer_details","value":"bad"}]}));
    assert!(!p.colors);
    assert!(p.tool_details);
    assert!(p.footer_details);
    let mut ui = Interaction::default();
    let mut state = ClientState::default();
    ui.track("settings".into(), Pending::Settings);
    ui.receive(&json!({"id":"settings","result":{"revision":0,"entries":[{"key":"interface.colors","group":"Interface","value":false,"saved":false,"source":"saved","scope":"user default","application":"immediate","restriction":null,"choices":[true,false]}]}}),&mut state);
    assert!(ui.settings.is_none());
    assert!(!state.preferences.colors);
}

#[test]
fn preferences_parse_theme_preset_and_canonical_segments() {
    let mut p = Preferences::default();
    p.read(&json!({"entries":[
        {"key":"interface.theme","value":"light"},
        {"key":"interface.status_preset","value":"custom"},
        {"key":"interface.status_segments","value":["cost","mode","cost","bogus"]}
    ]}));
    assert_eq!(p.theme, ThemeName::Light);
    assert_eq!(p.status_preset, StatusPreset::Custom);
    assert_eq!(p.status_segments, vec![Segment::Mode, Segment::Cost]);
    assert!(p.theme().light);
    set_active_theme(None);

    p.read(&json!({"entries":[
        {"key":"interface.theme","value":"neon"},
        {"key":"interface.status_preset","value":"huge"},
        {"key":"interface.status_segments","value":"not-a-list"}
    ]}));
    assert_eq!(p.theme, ThemeName::Light);
    assert_eq!(p.status_preset, StatusPreset::Custom);
    assert_eq!(p.status_segments, vec![Segment::Mode, Segment::Cost]);

    p.read(&json!({"entries":[
        {"key":"interface.theme","value":"system"},
        {"key":"interface.status_segments","value":["tokens","provider","cache-hit"]}
    ]}));
    assert_eq!(p.theme, ThemeName::System);
    assert_eq!(
        p.status_segments,
        vec![Segment::Provider, Segment::CacheHit, Segment::Tokens]
    );
    set_active_theme(None);
}

#[test]
fn empty_custom_segments_are_allowed_but_invalid_lists_keep_previous() {
    let mut p = Preferences::default();
    p.read(&json!({"entries":[{"key":"interface.status_segments","value":[]}]}));
    assert!(p.status_segments.is_empty());
    assert_eq!(
        spore_tui::footer::active_segments(StatusPreset::Custom, &p.status_segments),
        spore_tui::footer::MINIMAL_SEGMENTS
    );
    p.read(&json!({"entries":[{"key":"interface.status_segments","value":["nope"]}]}));
    assert!(p.status_segments.is_empty());
}
