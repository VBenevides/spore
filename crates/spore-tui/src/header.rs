use crate::{
    pages::Pager,
    theme::{Theme, Token},
};
use ratatui::text::{Line, Span};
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
