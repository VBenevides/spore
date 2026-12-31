package tui

import (
	"github.com/gdamore/tcell/v2"
)

type mousePhase int

const (
	mouseMove mousePhase = iota
	mouseDown
	mouseDrag
	mouseUp
	mouseWheel
)

// mouse handles one event and reports whether the frame can change.
func (a *app) mouse(event *tcell.EventMouse) bool {
	s := a.state
	x, y := event.Position()
	buttons := event.Buttons()
	wheel := buttons&(tcell.WheelUp|tcell.WheelDown) != 0
	phase := mouseWheel
	if !wheel {
		// A wheel report has no button state, so it does not end a drag.
		held, now := a.pressed, buttons&tcell.Button1 != 0
		a.pressed = now
		switch {
		case now && !held:
			phase = mouseDown
		case now:
			phase = mouseDrag
		case held:
			phase = mouseUp
		default:
			phase = mouseMove
		}
	}
	switch {
	case s.Approval != nil:
		a.anchor = nil
		if phase == mouseDown && s.ApprovalArea != nil {
			if index, ok := ApprovalChoiceAt(*s.ApprovalArea, x, y); ok {
				s.ApprovalCursor = index
				a.decide(ApprovalDecision(index))
			}
		}
	case s.ProxyStatus != nil && a.confirm == nil:
		a.anchor = nil
		a.proxyMouse(phase, buttons, x, y)
	case a.menuOpen():
		a.anchor = nil
		if phase != mouseDown && phase != mouseWheel {
			return false
		}
		click := phase == mouseDown
		if click {
			a.loginClick(x, y)
		}
		a.panelMouse(buttons, click, x, y)
		if a.picker != nil && a.confirm == nil {
			switch buttons {
			case tcell.WheelUp:
				a.picker.move(-1)
			case tcell.WheelDown:
				a.picker.move(1)
			}
		}
	case s.Question != nil:
		a.anchor = nil
		switch {
		case wheel:
			a.wheelTranscript(buttons)
		case phase == mouseDown && s.QuestionArea != nil:
			s.Question.Click(x, y, *s.QuestionArea)
		}
	default:
		return a.chatMouse(phase, buttons, x, y)
	}
	return phase != mouseMove
}

func (a *app) wheelTranscript(buttons tcell.ButtonMask) {
	if buttons&tcell.WheelUp != 0 {
		a.state.ScrollUp(wheelRows)
	} else {
		a.state.ScrollDown(wheelRows)
	}
}

func (a *app) chatMouse(phase mousePhase, buttons tcell.ButtonMask, x, y int) bool {
	s := a.state
	composer := s.ComposerArea
	inComposer := func(margin int) bool {
		return composer != nil && x >= composer.X-s.ComposerGutter && x < composer.X+composer.Width+margin &&
			y >= composer.Y && y < composer.Y+composer.Height
	}
	switch phase {
	case mouseWheel:
		// The selection follows the content, so a scroll keeps a held drag.
		if !inComposer(1) {
			a.wheelTranscript(buttons)
			break
		}
		next := max(0, s.ComposerScroll-wheelRows)
		if buttons&tcell.WheelDown != 0 {
			next = min(s.ComposerScroll+wheelRows, s.ComposerMaxScroll)
		}
		s.ComposerManualScroll = &next
	case mouseDown:
		a.anchor = nil
		switch {
		case s.ScrollHintAt(x, y):
			s.ScrollPageBottom()
		case inComposer(0):
			a.editor.PlaceCaret(y-composer.Y+s.ComposerScroll, max(0, x-composer.X), composer.Width)
			s.TranscriptFocused = false
			s.ClearSelection()
		default:
			a.anchor = s.FocusTranscriptAt(x, y)
			s.TranscriptSelection = nil
			if a.anchor != nil {
				s.TranscriptSelection = &TranscriptSelection{*a.anchor, *a.anchor}
			}
		}
	case mouseDrag:
		if end := s.TranscriptCellClamped(x, y); a.anchor != nil && end != nil {
			s.TranscriptSelection = &TranscriptSelection{*a.anchor, *end}
		}
	case mouseUp:
		start := a.anchor
		a.anchor = nil
		if start == nil {
			break
		}
		end := s.TranscriptCellClamped(x, y)
		if end == nil {
			end = start
		}
		if *start != *end {
			s.TranscriptSelection = &TranscriptSelection{*start, *end}
			a.copyTranscript()
			break
		}
		s.TranscriptSelection = nil
		if target, ok := s.LinkTargetAt(x, y); ok {
			a.copySelection(target)
		} else {
			s.ToggleBlockAt(x, y)
		}
	case mouseMove:
		// The pointer focuses the block under it, without a repaint.
		s.Blocks.FocusAt(x, y)
		return false
	}
	return true
}

// proxyMouse selects panel text, scrolls, and opens the request log.
func (a *app) proxyMouse(phase mousePhase, buttons tcell.ButtonMask, x, y int) {
	s := a.state
	point := CellPoint{x, y}
	switch phase {
	case mouseWheel:
		s.Selection = nil
		a.panelMouse(buttons, false, x, y)
	case mouseDown:
		if proxyLogsHit(a.canvas.Bounds(), x, y) {
			s.ClearSelection()
			a.proxyKey(CharKey('l', 0))
			return
		}
		s.Selection = &ScreenSelection{point, point}
	case mouseDrag:
		if s.Selection != nil {
			s.Selection.End = point
		}
	case mouseUp:
		if s.Selection == nil {
			return
		}
		if s.Selection.End = point; s.Selection.Start == point {
			s.Selection = nil
			return
		}
		a.copyScreen(*s.Selection)
	}
}

func proxyLogsHit(screen Rect, x, y int) bool {
	rect := proxyRect(screen)
	return x > rect.X && x < rect.X+7 && y == rect.Y+rect.Height-3 &&
		rect.Width >= proxyMinWidth+2 && rect.Height >= proxyMinHeight+2
}
