package tui

// confirmDialogKey answers the risk popup. Enter takes the marked answer, which
// starts at No, so a repeated Enter does not lower protection.
func (w *settingsWindow) confirmDialogKey(key Key) settingsEffect {
	switch {
	case key.IsChar('y') || key.IsChar('Y'):
		return w.answerConfirm(true)
	case key.IsChar('n') || key.IsChar('N') || key.Code == KeyEsc:
		return w.answerConfirm(false)
	case key.Code == KeyEnter:
		return w.answerConfirm(w.confirmYes)
	case key.Code == KeyUp || key.Code == KeyDown || key.Code == KeyTab || key.Code == KeyBackTab:
		w.confirmYes = !w.confirmYes
	}
	return settingsEffect{}
}

func (w *settingsWindow) answerConfirm(yes bool) settingsEffect {
	key := w.confirmKey
	w.confirmKey = ""
	if !yes {
		w.message = "Cancelled. Nothing changed."
		return settingsEffect{}
	}
	w.drafts[key] = w.confirmValue
	w.message = ""
	return w.apply()
}

// drawConfirm shows the risk of a choice over the settings window. A click on
// an answer takes it.
func (a *app) drawConfirm(screen Rect, theme Theme) {
	w := a.settings
	p := pane{a.canvas, drawPanel(a.canvas, PanelBelow(screen, 10, ModalReservedTop), "Warning: less protection", theme, TokenWarning), theme.ASCII}
	answers := []string{"n No, keep the current value (Esc)", "y Yes, save it"}
	rows := textRows(w.confirmText, p.area.Width, theme.Style(TokenWarning).Bold(true))
	// The answers stay visible in a small terminal.
	rows = rows[:min(len(rows), max(0, p.area.Height-len(answers)-1))]
	for index, row := range rows {
		p.line(index, row)
	}
	w.choiceHits = nil
	for index, label := range answers {
		marker, style := "  ", theme.Style(TokenText)
		if (index == 1) == w.confirmYes {
			marker, style = theme.Marker(), theme.Selected()
		}
		row := len(rows) + 1 + index
		if row < p.area.Height {
			p.text(row, marker+label, style)
			w.choiceHits = append(w.choiceHits, hit{index, p.rowRect(row)})
		}
	}
}
