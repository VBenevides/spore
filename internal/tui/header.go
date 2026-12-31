package tui

import "github.com/gdamore/tcell/v2"

// HeaderLine renders the page position and status markers for the transcript header.
func HeaderLine(page *Pager, theme Theme) ViewLine {
	background := theme.Color(TokenSurfaceRaised)
	spanStyle := func(token Token) tcell.Style {
		return theme.Style(token).Background(background)
	}
	if page == nil {
		page = NewPager()
	}
	current, total := page.DisplayPage()
	line := ViewLine{{
		Text:  "Page " + itoa(int(current)) + "/" + itoa(int(total)),
		Style: spanStyle(TokenText),
	}}
	if page.Detached {
		suffix := " - [DETACHED]"
		if entry := page.ViewingDetachedEntry(); entry != nil {
			suffix = " - Detached [" + itoa(int(entry.Ordinal)) + "]"
		}
		line = append(line, ViewSpan{suffix, spanStyle(TokenMuted)})
	}
	if page.Favorite {
		line = append(line, ViewSpan{" - FAVORITE", spanStyle(TokenMint)})
	}
	if page.Archived != nil && *page.Archived {
		line = append(line, ViewSpan{" - ARCHIVED", spanStyle(TokenMuted)})
	}
	return line
}

// HeaderLineAt adds navigation hints only when the full hint fits.
func HeaderLineAt(page *Pager, theme Theme, width int) ViewLine {
	line := HeaderLine(page, theme)
	hint := "Alt+←/→/h/l pages · Alt+End latest · Ctrl+Alt+←/→ favorites · Ctrl+Home/End top/bottom"
	if theme.ASCII {
		hint = "Alt+Left/Right/h/l pages · Alt+End latest · Ctrl+Alt+Left/Right favorites · Ctrl+Home/End top/bottom"
	}
	if ViewLineWidth(line)+3+DisplayWidth(hint) <= width {
		line = append(line, ViewSpan{
			Text:  " · " + hint,
			Style: theme.Style(TokenMuted).Background(theme.Color(TokenSurfaceRaised)),
		})
	}
	return line
}
