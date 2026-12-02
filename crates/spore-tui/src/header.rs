use crate::{
    pages::Pager,
    theme::{Theme, Token},
};
use ratatui::text::{Line, Span};
/// Add navigation hints only when the complete hint fits beside the page labels.
pub fn line_at(page: &Pager, theme: Theme, width: u16) -> Line<'static> {
    let mut header = line(page, theme);
    let hint = if theme.ascii {
        "Alt+Left/Right/h/l pages · Alt+End latest · Ctrl+Alt+Left/Right favorites · Ctrl+Home/End top/bottom"
    } else {
        "Alt+←/→/h/l pages · Alt+End latest · Ctrl+Alt+←/→ favorites · Ctrl+Home/End top/bottom"
    };
    if header.width() + 3 + unicode_width::UnicodeWidthStr::width(hint) <= usize::from(width) {
        header.spans.push(Span::styled(
            format!(" · {hint}"),
            theme.style(Token::Muted),
        ));
    }
    header
}

pub fn line(page: &Pager, theme: Theme) -> Line<'static> {
    let (current, total) = page.display_page();
    let mut spans = vec![Span::styled(
        format!("Page {current}/{total}"),
        theme.style(Token::Text),
    )];
    if page.detached {
        let suffix = page
            .detached_ordinal()
            .map(|ordinal| format!(" - Detached [{ordinal}]"))
            .unwrap_or_else(|| " - [DETACHED]".into());
        spans.push(Span::styled(suffix, theme.style(Token::Muted)));
    }
    if page.favorite {
        spans.push(Span::styled(" - FAVORITE", theme.style(Token::Mint)));
    }
    if page.archived == Some(true) {
        spans.push(Span::styled(" - ARCHIVED", theme.style(Token::Muted)));
    }
    Line::from(spans).style(
        theme
            .style(Token::Text)
            .bg(theme.color(Token::SurfaceRaised)),
    )
}
