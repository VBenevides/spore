use ratatui::layout::Rect;
use spore_tui::components::picker_mouse_index;

#[test]
fn wide_screen_maps_rows_to_visible_entries() {
    let screen = Rect::new(0, 0, 120, 40);
    assert_eq!(picker_mouse_index(screen, 0, 30, 11), Some(0));
    assert_eq!(picker_mouse_index(screen, 0, 30, 26), Some(15));
    assert_eq!(picker_mouse_index(screen, 0, 30, 27), None);
    assert_eq!(picker_mouse_index(screen, 0, 30, 10), None);
    assert_eq!(picker_mouse_index(screen, 0, 30, 9), None);
    assert_eq!(picker_mouse_index(screen, 0, 30, 30), None);
}

#[test]
fn narrow_screen_keeps_the_same_first_and_last_rows() {
    let screen = Rect::new(0, 0, 40, 40);
    assert_eq!(picker_mouse_index(screen, 0, 30, 11), Some(0));
    assert_eq!(picker_mouse_index(screen, 0, 30, 26), Some(15));
    assert_eq!(picker_mouse_index(screen, 0, 30, 27), None);
    assert_eq!(picker_mouse_index(screen, 0, 30, 10), None);
}

#[test]
fn selected_entry_scrolls_the_visible_window() {
    let screen = Rect::new(0, 0, 120, 40);
    assert_eq!(picker_mouse_index(screen, 20, 30, 11), Some(5));
}

#[test]
fn e6_eighty_percent_width_keeps_mouse_rows_aligned() {
    let screen = Rect::new(0, 0, 100, 40);
    assert_eq!(picker_mouse_index(screen, 0, 30, 11), Some(0));
    assert_eq!(picker_mouse_index(screen, 0, 30, 26), Some(15));
    assert_eq!(picker_mouse_index(screen, 0, 30, 27), None);
}

#[test]
fn e7_short_screen_keeps_mouse_rows_aligned() {
    let screen = Rect::new(0, 0, 60, 20);
    assert_eq!(picker_mouse_index(screen, 0, 30, 4), Some(0));
    assert_eq!(picker_mouse_index(screen, 0, 30, 11), Some(7));
    assert_eq!(picker_mouse_index(screen, 0, 30, 12), None);
    assert_eq!(picker_mouse_index(screen, 0, 30, 3), None);
}

#[test]
fn empty_list_or_empty_screen_returns_none() {
    let screen = Rect::new(0, 0, 120, 40);
    assert_eq!(picker_mouse_index(screen, 0, 0, 11), None);
    assert_eq!(picker_mouse_index(Rect::new(0, 0, 0, 0), 0, 30, 11), None);
}
