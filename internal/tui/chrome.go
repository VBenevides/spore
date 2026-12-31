package tui

import (
	"path/filepath"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/gdamore/tcell/v2"
)

// ChromeInput is the interaction state that changes the row plan.
type ChromeInput struct {
	// Chat is true when no menu or modal owns the input.
	Chat bool
	// Attachments is true when the next prompt has pending attachments.
	Attachments bool
	// PopupHeight is the completion popup height, or zero when it is closed.
	PopupHeight int
}

// LayoutPlan is the fixed rows of one frame. Preview and Queue are empty when
// the frame does not show them.
type LayoutPlan struct {
	Header, Transcript, Preview, Queue, Status, Composer, Footer, Hint Rect
}

// PlanLayout divides the screen. On a short screen the hint, composer, and
// footer keep their rows first, and the transcript gets what remains.
func PlanLayout(state *ClientState, editor *Editor, input ChromeInput, area Rect) LayoutPlan {
	inner := max(0, area.Width-2)
	gutter := composerGutterWidth(editor.Text(), inner, state.Preferences.ComposerLineNumbers)
	inputRows := editor.WrappedInput(max(1, inner-gutter)).End.Row + 1
	composer := min(max(inputRows, 1), 8) + 2
	if state.Question != nil {
		rows := 3 + len(state.Question.Question.Options)
		if state.Question.Question.AllowCustom {
			rows++
		}
		composer = min(max(rows, 4), 13)
	}
	queue := 0
	if input.Chat && state.Question == nil && len(state.Queued) > 0 {
		queue = 1 + min(len(state.Queued), 3)
	}
	footer := FooterDataRowsAt(state, area.Height)
	fixed := 1 + 3 + queue + composer + footer + 1
	preview, spacer := 0, 0
	if input.Attachments {
		preview = min(max(0, area.Height-fixed-1), 12)
	}
	// The popup grows up from the composer and must not cover the preview.
	composerTop := area.Y + max(0, area.Height-1-footer-composer)
	if preview > 0 && composerTop >= input.PopupHeight {
		room := max(0, area.Height-fixed-preview)
		spacer = min(max(0, input.PopupHeight-3-queue), max(0, room-1))
	}
	remaining := max(0, area.Height)
	take := func(rows int) int {
		rows = min(rows, remaining)
		remaining -= rows
		return rows
	}
	hintRows := take(1)
	composerRows := take(composer)
	footerRows := take(footer)
	headerRows := take(1)
	statusRows := take(3)
	queueRows := take(queue)
	y := area.Y
	row := func(height int) Rect {
		rect := Rect{area.X, y, area.Width, height}
		y += height
		return rect
	}
	var plan LayoutPlan
	plan.Header = row(headerRows)
	plan.Transcript = row(remaining - preview - spacer)
	plan.Preview = row(preview)
	row(spacer)
	plan.Queue = row(queueRows)
	plan.Status = row(statusRows)
	plan.Composer = row(composerRows)
	plan.Footer = row(footerRows)
	plan.Hint = row(hintRows)
	return plan
}

// ellipsize clips sanitized text to the width and marks the cut.
func ellipsize(text string, width int, ascii bool) string {
	width = max(1, width)
	text = Sanitize(text)
	if cellSum(text) <= width {
		return text
	}
	mark := "…"
	if ascii {
		mark = "..."
		if width == 1 {
			mark = "."
		}
	}
	budget := max(0, width-cellSum(mark))
	used := 0
	for index, c := range text {
		if used += runeCellWidth(c); used > budget {
			return text[:index] + mark
		}
	}
	return text + mark
}

// DrawQueue shows the newest three queued prompts.
func (s *ClientState) DrawQueue(canvas Canvas, area Rect, theme Theme) {
	count := len(s.Queued)
	if count == 0 || area.Height <= 0 {
		return
	}
	separator := "·"
	if theme.ASCII {
		separator = "|"
	}
	header := "Queue (" + strconv.Itoa(count) + ") " + separator + " Alt+Up recalls the last"
	lines := []ViewLine{PlainViewLine(ellipsize(header, area.Width, theme.ASCII), theme.Style(TokenMuted))}
	for i := max(0, count-3); i < count; i++ {
		message := strings.Join(strings.Fields(s.Queued[i].Text), " ")
		row := "[" + strconv.Itoa(i+1) + "/" + strconv.Itoa(count) + "] " + message
		lines = append(lines, PlainViewLine(ellipsize(row, area.Width, theme.ASCII), theme.Style(TokenCyan)))
	}
	for i, line := range lines {
		if i < area.Height {
			canvas.drawPatched(area.X, area.Y+i, area.Width, line)
		}
	}
}

// DrawStatusStrip shows the working status and the newest notice.
func (s *ClientState) DrawStatusStrip(canvas Canvas, area Rect, theme Theme, now time.Time) {
	row := func(offset int, line ViewLine) {
		if offset < area.Height {
			canvas.drawPatched(area.X, area.Y+offset, area.Width, WordWrapLine(line, area.Width)[0])
		}
	}
	if s.Busy || s.IsCompacting() {
		row(0, PlainViewLine(strings.Repeat(theme.Separator(), max(0, area.Width)), theme.Style(TokenDivider)))
		row(1, PlainViewLine(Sanitize(s.WorkingStatus(now)), theme.Style(TokenCyan)))
	}
	if len(s.Notes) > 0 {
		lines := WordWrapLine(ViewLine{{"[notice] ", theme.Style(TokenCyan)}, {Sanitize(s.Notes[len(s.Notes)-1]), tcell.StyleDefault}}, area.Width)
		// An idle strip has no working rows, so a long notice grows upward.
		rows := 1
		if !s.Busy && !s.IsCompacting() {
			rows = min(len(lines), 3)
		}
		for i := range rows {
			row(3-rows+i, lines[i])
		}
	}
}

// DrawScrollHint offers the way back on the last transcript row. It publishes
// the click area again in each frame.
func (s *ClientState) DrawScrollHint(canvas Canvas, area Rect, theme Theme, panels []Rect) {
	s.ScrollHint = nil
	if area.Height <= 0 || s.ScrolledBack() == 0 {
		return
	}
	separator, arrow := "·", "↓ "
	if theme.ASCII {
		separator, arrow = "|", ""
	}
	label := "Jump to end of page"
	if s.pager().FollowLatest {
		label = "Jump to latest message"
	}
	text := arrow + label + " " + separator + " Ctrl+End"
	width := min(len([]rune(text))+4, area.Width)
	pill := Rect{area.X + (area.Width-width)/2, area.Y + area.Height - 1, width, 1}
	for _, panel := range panels {
		if overlapsRect(pill, panel) {
			return
		}
	}
	s.ScrollHint = &pill
	style := theme.Style(TokenText).Background(theme.Color(TokenSurfaceRaised))
	canvas.Clear(pill, style)
	padded := "  " + text + "  "
	offset := max(0, (width-cellSum(padded))/2)
	canvas.Line(Rect{pill.X + offset, pill.Y, width - offset, 1}, padded, style)
}

// windowTitle names the workspace directory in the terminal title.
func windowTitle(workspace string) string {
	if resolved, err := filepath.EvalSymlinks(workspace); err == nil {
		workspace = resolved
	}
	name := strings.Map(func(c rune) rune {
		if unicode.IsControl(c) {
			return -1
		}
		return c
	}, filepath.Base(workspace))
	if workspace == "" || name == "/" || name == "." {
		return "spore"
	}
	return "spore — " + name
}

// syncTitle updates the title when the session names another workspace. The
// screen restores the earlier title when it closes.
func (a *app) syncTitle() {
	workspace, ok := snapshotString(a.state.Snapshot["workspace"])
	if ok && workspace != a.titled {
		a.titled = workspace
		a.canvas.Screen.SetTitle(windowTitle(workspace))
	}
}

// fitText clips footer and hint text with three dots.
func fitText(text string, width int) string {
	text = Sanitize(text)
	if cellSum(text) <= width {
		return text
	}
	if width < 3 {
		return strings.Repeat(".", max(0, width))
	}
	used := 0
	for index, c := range text {
		if used += runeCellWidth(c); used > width-3 {
			return strings.TrimRight(text[:index], " ") + "..."
		}
	}
	return text + "..."
}
