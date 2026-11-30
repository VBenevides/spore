use crate::ClientState;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers as M};
use spore_protocol::Command;
pub fn favorite_toggle(key: KeyEvent) -> bool {
    key.kind == crossterm::event::KeyEventKind::Press
        && key.modifiers == M::CONTROL
        && key.code == KeyCode::Char('s')
}
/// A detached page is read from the session its own agent writes.
fn detached_read(session: &str, index: usize) -> Command {
    Command::ReadInteraction {
        index: Some(index),
        direction: 0,
        offset: 0,
        tail: true,
        session: Some(session.to_owned()),
    }
}
fn command_back(state: &ClientState) -> Command {
    if state.pages.session.is_none() {
        // Leaving the newest main page walks back through the loaded history.
        return Command::ReadInteraction {
            index: state.pages.index,
            direction: -1,
            offset: 0,
            tail: true,
            session: None,
        };
    }
    // Leaving a detached page returns to the previous detached page from
    // the same origin, then to the main page that origin names.
    if let Some((session, index)) = state.pages.previous_detached_target() {
        return detached_read(&session, index);
    }
    Command::ReadInteraction {
        index: state.pages.origin_page(),
        direction: 0,
        offset: 0,
        tail: true,
        session: None,
    }
}

fn main_page_after_origin(state: &ClientState) -> Command {
    match state.pages.origin_page() {
        Some(origin) if origin.saturating_add(1) < state.pages.main_total => {
            Command::ReadInteraction {
                index: Some(origin),
                direction: 1,
                offset: 0,
                tail: true,
                session: None,
            }
        }
        _ => Command::ReadInteraction {
            index: None,
            direction: 0,
            offset: 0,
            tail: true,
            session: None,
        },
    }
}

fn command_forward(state: &ClientState) -> Command {
    // Detached pages are interleaved after the main page they were invoked
    // from, never appended after the newest main page.
    if let Some((session, index)) = state.pages.next_detached_target() {
        return detached_read(&session, index);
    }
    // The last detached page from this origin is followed by the next main
    // page, or by the latest main page when the origin is already the tail.
    if state.pages.session.is_some() {
        return main_page_after_origin(state);
    }
    Command::ReadInteraction {
        index: state.pages.index,
        direction: 1,
        offset: 0,
        tail: true,
        session: None,
    }
}

/// Call only when chat owns focus. These commands never change model context.
pub fn command(key: KeyEvent, state: &ClientState) -> Option<Command> {
    if key.modifiers != M::ALT && key.modifiers != (M::ALT | M::CONTROL) {
        return None;
    }
    if key.code == KeyCode::End && key.modifiers == M::ALT {
        return Some(Command::ReadInteraction {
            index: None,
            direction: 0,
            offset: 0,
            tail: true,
            session: None,
        });
    }
    let direction = match key.code {
        KeyCode::Left | KeyCode::Char('h') => -1,
        KeyCode::Right | KeyCode::Char('l') => 1,
        _ => return None,
    };
    if key.modifiers.contains(M::CONTROL) {
        return Some(Command::ReadFavorite {
            session: state.snapshot["session"].as_str()?.into(),
            prompt_id: state.pages.prompt_id,
            direction,
        });
    }
    if direction < 0 {
        return Some(command_back(state));
    }
    Some(command_forward(state))
}
