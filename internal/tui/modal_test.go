package tui

import (
	"encoding/json/jsontext"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestApprovalModalRedactsAndBoundsArguments(t *testing.T) {
	request := &protocol.ApprovalRequest{Name: "bash", Arguments: jsontext.Value(
		`{"z":1.50,"content":"abcd","API_Key":"hunter2","path":"a","command":"ls\u001b[2J","o":{"x":1}}`)}
	rows := approvalArgumentRows(request, 60)
	want := "command: ls[2J|path: a|API_Key: [redacted]|content: 4 bytes|o: [structured value]|z: 1.50"
	if got := strings.Join(rows, "|"); got != want {
		t.Fatal(got)
	}
	request.Arguments = jsontext.Value(`[1]`)
	if got := approvalArgumentRows(request, 60); got[0] != "No named arguments" {
		t.Fatal(got)
	}
	request.Arguments = jsontext.Value(`{"command":"` + strings.Repeat("word ", 200) + `"}`)
	canvas := viewportScreen(t, 80, 24)
	state := greetingState("session")
	state.Approval, state.ApprovalCursor = request, 2
	state.DrawApproval(canvas, canvas.Bounds(), NewTheme(ColorTrueColor, false))
	canvas.Screen.Show()
	text := strings.Join(screenText(canvas), "\n")
	for _, part := range []string{"Approval required", "Tool  bash", "rows hidden", "Allow once", "▸ Deny", "Esc deny"} {
		if !strings.Contains(text, part) {
			t.Fatal(part, text)
		}
	}
	rect := *state.ApprovalArea
	for index := range ApprovalChoices {
		row, ok := ApprovalChoiceRect(rect, index)
		if got, hit := ApprovalChoiceAt(rect, row.X, row.Y); !ok || !hit || got != index {
			t.Fatal(index, row)
		}
	}
	if allow, _ := ApprovalDecision(9); allow {
		t.Fatal("stale cursor allowed")
	}
	for height := range 14 {
		state.DrawApproval(canvas, Rect{0, 0, 20, height}, NewTheme(ColorNone, true))
	}
}

func TestQuestionDrawShowsChoicesAndCustomAnswer(t *testing.T) {
	form := &QuestionForm{Question: protocol.Question{Text: "Which one?", Options: []string{"first", "second"}, AllowCustom: true}}
	canvas := viewportScreen(t, 50, 8)
	theme := NewTheme(ColorTrueColor, false)
	draw := func() string {
		form.Draw(canvas, canvas.Bounds(), theme)
		canvas.Screen.Show()
		return strings.Join(screenText(canvas), "\n")
	}
	text := draw()
	for _, part := range []string{"not a permission grant", "Which one?", "▸ [x] first", "  [ ] second", "Type your own answer"} {
		if !strings.Contains(text, part) {
			t.Fatal(part, text)
		}
	}
	form.editing, form.custom = true, "mine"
	if text = draw(); !strings.Contains(text, "▸ [x] Custom: mine_") {
		t.Fatal(text)
	}
	for height := range 6 {
		form.Draw(canvas, Rect{0, 0, 2 + height, height}, theme)
	}
}
