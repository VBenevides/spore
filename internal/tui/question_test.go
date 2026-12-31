package tui

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func testQuestion(options []string, multiple, allowCustom bool) protocol.Question {
	return protocol.Question{
		ID:          "question-1",
		SessionID:   "sess",
		Text:        "Choose an answer",
		Options:     options,
		Multiple:    multiple,
		AllowCustom: allowCustom,
	}
}

func answerFrom(t *testing.T, command protocol.Command, ok bool) protocol.QuestionAnswer {
	t.Helper()
	if !ok {
		t.Fatal("answer command missing")
	}
	answer, isAnswer := command.(protocol.AnswerQuestionCommand)
	if !isAnswer {
		t.Fatalf("wrong command %T", command)
	}
	return answer.QuestionAnswer
}

func TestQuestionFormValidationAndStopKeys(t *testing.T) {
	for _, invalid := range []protocol.Question{
		testQuestion(nil, false, false),
		testQuestion([]string{"one", "one"}, false, false),
		testQuestion([]string{"bad\x1b"}, false, false),
		{ID: "question-1", SessionID: "bad/session", Text: "x", Options: []string{"one"}},
	} {
		if form, err := NewQuestionForm(invalid); err == nil || form != nil {
			t.Fatal("invalid question accepted", invalid)
		}
	}
	form, err := NewQuestionForm(testQuestion([]string{"one", "two"}, false, false))
	if err != nil {
		t.Fatal(err)
	}
	if form.IsEditing() || form.IsPending() || form.Selected() != 0 {
		t.Fatal("initial form state")
	}
	form.Key(NamedKey(KeyDown, 0))
	form.Key(NamedKey(KeyDown, 0))
	if form.Selected() != 1 {
		t.Fatal("down clamp", form.Selected())
	}
	form.Key(NamedKey(KeyUp, 0))
	if form.Selected() != 0 {
		t.Fatal("up", form.Selected())
	}
	form.Key(CharKey('x', 0))
	if form.Selected() != 0 || form.IsEditing() {
		t.Fatal("option navigation should not edit", form.Selected(), form.IsEditing())
	}
	command, ok := form.Key(NamedKey(KeyEnter, 0))
	answer := answerFrom(t, command, ok)
	if answer.QuestionID != "question-1" || answer.Session != "sess" || len(answer.Selections) != 1 || answer.Selections[0] != 0 || answer.Custom != nil || answer.Cancel {
		t.Fatal(answer)
	}
	if !form.IsPending() {
		t.Fatal("answer did not lock form")
	}
	for _, key := range []Key{NamedKey(KeyEsc, 0), NamedKey(KeyEnter, 0), CharKey('c', KeyModCtrl), CharKey('a', 0)} {
		if command, ok := form.Key(key); ok || command != nil || form.IsPending() && form.Scroll() != 0 {
			t.Fatal("pending form accepted input", key)
		}
	}
	form.Paste("late paste")
	if form.Custom() != "" {
		t.Fatal("pending form accepted paste")
	}

	// Esc in navigation cancels immediately; Ctrl+C cancels with any modifiers.
	for _, key := range []Key{NamedKey(KeyEsc, 0), CharKey('c', KeyModCtrl), CharKey('c', KeyModCtrl|KeyModAlt)} {
		cancelForm, err := NewQuestionForm(testQuestion([]string{"one"}, false, false))
		if err != nil {
			t.Fatal(err)
		}
		command, ok := cancelForm.Key(key)
		answer := answerFrom(t, command, ok)
		if !answer.Cancel || len(answer.Selections) != 0 || answer.Custom != nil || !cancelForm.IsPending() {
			t.Fatal("cancel answer", answer, cancelForm.IsPending())
		}
	}
}

func TestQuestionFormMultipleChoicesAndEmptySubmit(t *testing.T) {
	form, err := NewQuestionForm(testQuestion([]string{"one", "two", "three"}, true, true))
	if err != nil {
		t.Fatal(err)
	}
	if command, ok := form.Key(NamedKey(KeyEnter, 0)); ok || command != nil || form.IsPending() {
		t.Fatal("empty multiple answer submitted", command, ok, form.IsPending())
	}
	form.Key(CharKey(' ', 0))
	form.Key(NamedKey(KeyDown, 0))
	form.Key(CharKey(' ', 0))
	form.Key(NamedKey(KeyDown, 0))
	form.Key(CharKey(' ', 0))
	form.Key(NamedKey(KeyUp, 0))
	form.Key(NamedKey(KeyUp, 0))
	form.Key(CharKey(' ', 0))
	if got := form.Choices(); len(got) != 2 || got[0] != 1 || got[1] != 2 {
		t.Fatal("choice order", got)
	}
	command, ok := form.Key(NamedKey(KeyEnter, 0))
	answer := answerFrom(t, command, ok)
	if len(answer.Selections) != 2 || answer.Selections[0] != 1 || answer.Selections[1] != 2 || answer.Custom != nil || answer.Cancel {
		t.Fatal(answer)
	}
	// Enter on the custom row opens editing instead of submitting.
	other, err := NewQuestionForm(testQuestion([]string{"one"}, false, true))
	if err != nil {
		t.Fatal(err)
	}
	other.Key(NamedKey(KeyDown, 0))
	if !other.customSelected() {
		t.Fatal("custom row not selected")
	}
	if command, ok := other.Key(NamedKey(KeyEnter, 0)); ok || command != nil || !other.IsEditing() || other.IsPending() {
		t.Fatal("Enter should open custom editing", command, ok)
	}
}

func TestQuestionFormCustomEditingBoundsAndWordKill(t *testing.T) {
	form, err := NewQuestionForm(testQuestion([]string{"one", "two"}, false, true))
	if err != nil {
		t.Fatal(err)
	}
	// Typing while a normal option is selected does nothing.
	form.Key(CharKey('z', 0))
	if form.IsEditing() || form.Custom() != "" {
		t.Fatal("typing should not start custom on an option")
	}
	// Tab can open custom editing from any row.
	form.Key(NamedKey(KeyTab, 0))
	if !form.IsEditing() {
		t.Fatal("Tab did not start editing")
	}
	form.Key(NamedKey(KeyEsc, 0))
	if form.IsEditing() {
		t.Fatal("Esc should leave editing first")
	}
	if command, ok := form.Key(NamedKey(KeyEsc, 0)); !ok {
		t.Fatal("second Esc should cancel", command)
	}
	// Selecting custom and typing starts editing with the typed character.
	form, err = NewQuestionForm(testQuestion([]string{"one", "two"}, false, true))
	if err != nil {
		t.Fatal(err)
	}
	form.Key(NamedKey(KeyDown, 0))
	form.Key(NamedKey(KeyDown, 0))
	form.Key(CharKey('h', 0))
	if !form.IsEditing() || form.Selected() != 2 || form.Custom() != "h" {
		t.Fatal("custom typing", form.IsEditing(), form.Selected(), form.Custom())
	}
	form.Key(CharKey('\n', 0))
	form.Key(CharKey('i', KeyModCtrl))
	form.Key(CharKey('i', KeyModAlt))
	form.Paste("i\nj\tk\x1b")
	if form.Custom() != "hijk" {
		t.Fatal("paste controls or typing ignored", form.Custom())
	}
	// Backspace removes one scalar, including a multi-byte glyph.
	form.Paste("界")
	form.Key(NamedKey(KeyBackspace, 0))
	if form.Custom() != "hijk" {
		t.Fatal("backspace scalar", form.Custom())
	}
	// Ctrl+W kills trailing punctuation, then one word, leaving earlier delimiters.
	form.Paste(" hello world!!")
	form.Key(CharKey('w', KeyModCtrl))
	if form.Custom() != "hijk hello " {
		t.Fatal("Ctrl+W word kill", form.Custom())
	}
	form.Key(CharKey('W', KeyModCtrl))
	if form.Custom() != "hijk " {
		t.Fatal("Ctrl+W uppercase kill", form.Custom())
	}
	form.Key(CharKey('w', KeyModCtrl))
	if form.Custom() != "" {
		t.Fatal("Ctrl+W final word", form.Custom())
	}
	form.Paste("one two")
	form.Key(NamedKey(KeyBackspace, KeyModCtrl))
	if form.Custom() != "one " {
		t.Fatal("Ctrl+Backspace kill", form.Custom())
	}
	form.Paste("three")
	form.Key(NamedKey(KeyBackspace, KeyModAlt))
	if form.Custom() != "one " {
		t.Fatal("Alt+Backspace kill", form.Custom())
	}
	// Ctrl+Alt+W is not the kill binding and Ctrl/Alt characters do not insert.
	form.Paste("four")
	form.Key(CharKey('w', KeyModCtrl|KeyModAlt))
	form.Key(CharKey('x', KeyModCtrl))
	form.Key(CharKey('x', KeyModAlt))
	if form.Custom() != "one four" {
		t.Fatal("blocked edit inserted text", form.Custom())
	}
	// Up/Down leave editing and move the selected option.
	form.Key(NamedKey(KeyDown, 0))
	if form.IsEditing() || form.Selected() != 2 {
		t.Fatal("down from editing", form.IsEditing(), form.Selected())
	}
	form.Key(NamedKey(KeyUp, 0))
	if form.IsEditing() || form.Selected() != 1 {
		t.Fatal("up", form.IsEditing(), form.Selected())
	}
	// Typing opens editing and Enter submits the custom text while editing.
	form.Key(NamedKey(KeyDown, 0))
	form.Key(CharKey(' ', 0))
	if !form.IsEditing() || !strings.HasPrefix(form.Custom(), "one four ") {
		t.Fatal("space on selected custom", form.IsEditing(), form.Custom())
	}
	command, ok := form.Key(NamedKey(KeyEnter, 0))
	answer := answerFrom(t, command, ok)
	if answer.Custom == nil || *answer.Custom != "one four " || len(answer.Selections) != 0 || answer.Cancel {
		t.Fatal("custom answer", answer)
	}
	// Tab leaves editing while keeping the custom row selected; Enter then
	// reopens editing instead of submitting the text.
	tabForm, _ := NewQuestionForm(testQuestion([]string{"one"}, false, true))
	tabForm.Key(NamedKey(KeyDown, 0))
	tabForm.Key(NamedKey(KeyTab, 0))
	tabForm.Key(CharKey('x', 0))
	tabForm.Key(NamedKey(KeyTab, 0))
	if tabForm.IsEditing() {
		t.Fatal("Tab should close editing")
	}
	if command, ok := tabForm.Key(NamedKey(KeyEnter, 0)); ok || command != nil || !tabForm.IsEditing() {
		t.Fatal("Enter should reopen custom editing", command, ok, tabForm.IsEditing())
	}
	tabForm.Key(CharKey('y', 0))
	command, ok = tabForm.Key(NamedKey(KeyEnter, 0))
	if answer := answerFrom(t, command, ok); answer.Custom == nil || *answer.Custom != "xy" {
		t.Fatal("reopened custom answer", answer)
	}
	// Whitespace-only custom answers do not submit and leave the form open.
	blank, _ := NewQuestionForm(testQuestion([]string{"one"}, false, true))
	blank.Key(NamedKey(KeyDown, 0))
	blank.Key(NamedKey(KeyDown, 0))
	blank.Key(CharKey(' ', 0))
	if !blank.IsEditing() {
		t.Fatal("blank custom not editing")
	}
	if command, ok := blank.Key(NamedKey(KeyEnter, 0)); ok || command != nil || blank.IsPending() {
		t.Fatal("blank custom submitted", command, ok)
	}
	// The byte bound counts UTF-8 bytes; a partial paste stops at the bound.
	limit, _ := NewQuestionForm(testQuestion([]string{"one"}, false, true))
	limit.Key(NamedKey(KeyTab, 0))
	limit.Paste(strings.Repeat("x", questionCustomBytes+100))
	if len(limit.Custom()) != questionCustomBytes {
		t.Fatal("custom byte cap", len(limit.Custom()))
	}
	command, ok = limit.Key(NamedKey(KeyEnter, 0))
	if answer := answerFrom(t, command, ok); answer.Custom == nil || len(*answer.Custom) != questionCustomBytes {
		t.Fatal("capped custom answer", answer)
	}
	// A multi-byte character that would cross the bound is not inserted.
	wide, _ := NewQuestionForm(testQuestion([]string{"one"}, false, true))
	wide.Key(NamedKey(KeyTab, 0))
	wide.Paste(strings.Repeat("a", questionCustomBytes-1))
	wide.Key(CharKey('界', 0))
	if len(wide.Custom()) != questionCustomBytes-1 {
		t.Fatal("wide character split at cap", len(wide.Custom()))
	}
	wide.Key(CharKey(' ', 0))
	if len(wide.Custom()) != questionCustomBytes || !strings.HasSuffix(wide.Custom(), " ") {
		t.Fatal("remaining byte should accept space", len(wide.Custom()))
	}
	// Editing a multiple question submits only custom text, not checked options.
	many, _ := NewQuestionForm(testQuestion([]string{"one", "two"}, true, true))
	many.Key(CharKey(' ', 0))
	many.Key(NamedKey(KeyTab, 0))
	many.Key(CharKey('c', 0))
	command, ok = many.Key(NamedKey(KeyEnter, 0))
	if answer := answerFrom(t, command, ok); answer.Custom == nil || *answer.Custom != "c" || len(answer.Selections) != 0 {
		t.Fatal("multiple custom answer", answer)
	}
}

func TestQuestionFormScrollClickGeometryAndRows(t *testing.T) {
	form, err := NewQuestionForm(testQuestion([]string{"one", "two"}, false, true))
	if err != nil {
		t.Fatal(err)
	}
	form.Key(NamedKey(KeyPageDown, 0))
	form.Key(NamedKey(KeyPageDown, 0))
	form.Key(NamedKey(KeyPageUp, 0))
	if form.Scroll() != 2 {
		t.Fatal("page scroll", form.Scroll())
	}
	form.Key(NamedKey(KeyPageUp, 0))
	form.Key(NamedKey(KeyPageUp, 0))
	if form.Scroll() != 0 {
		t.Fatal("scroll floor", form.Scroll())
	}
	for i := 0; i < 32770; i++ {
		form.Key(NamedKey(KeyPageDown, 0))
	}
	if form.Scroll() != 0xffff {
		t.Fatal("scroll ceiling", form.Scroll())
	}
	form.scroll = 0

	area := Rect{X: 0, Y: 0, Width: 20, Height: 10}
	// Row 3 is the first option, row 4 the second, row 5 the custom row.
	if form.Click(0, 3, area) || form.Click(2, 0, area) || form.Click(21, 4, area) || form.Click(2, 10, area) {
		t.Fatal("outside or title click accepted")
	}
	if !form.Click(2, 4, area) || form.Selected() != 1 || form.IsEditing() {
		t.Fatal("click option two", form.Selected(), form.IsEditing())
	}
	if !form.Click(2, 3, area) || form.Selected() != 0 || form.IsEditing() {
		t.Fatal("click option one", form.Selected(), form.IsEditing())
	}
	// Re-clicking an already selected single option falls through the shared
	// custom-row selector, as in the reference implementation.
	if !form.Click(2, 3, area) || form.Selected() != 2 || !form.IsEditing() {
		t.Fatal("same-option fallthrough", form.Selected(), form.IsEditing())
	}
	// The custom row follows wrapped custom text rows.
	fresh, _ := NewQuestionForm(testQuestion([]string{"one"}, false, true))
	if !fresh.Click(2, 4, area) || fresh.Selected() != 1 || !fresh.IsEditing() {
		t.Fatal("click custom row", fresh.Selected(), fresh.IsEditing())
	}
	if fresh.Click(2, 5, area) {
		t.Fatal("click past custom row changed state")
	}
	// Multiple clicks toggle a row and always report a change.
	multi, _ := NewQuestionForm(testQuestion([]string{"one", "two"}, true, true))
	if !multi.Click(2, 3, area) || len(multi.Choices()) != 1 || multi.Choices()[0] != 0 {
		t.Fatal("multiple click checked", multi.Choices())
	}
	if !multi.Click(2, 3, area) || len(multi.Choices()) != 0 {
		t.Fatal("multiple click unchecked", multi.Choices())
	}
	// Tiny areas reject all clicks without underflow.
	for _, tiny := range []Rect{{0, 0, 2, 10}, {0, 0, 20, 1}, {0, 0, 0, 0}} {
		if form.Click(0, 0, tiny) {
			t.Fatal("tiny click accepted")
		}
	}
	if form.optionsRows(20) != 3 {
		t.Fatal("empty custom row count", form.optionsRows(20))
	}
	// Wrapped custom text counts rows and scrolls the active entry into view.
	form, _ = NewQuestionForm(testQuestion([]string{"one"}, false, true))
	form.selected = 1
	form.editing = true
	form.custom = strings.Repeat("word ", 30)
	if got := form.customRows(20); len(got) < 5 {
		t.Fatal("custom wrapping rows", len(got))
	}
	rows := form.optionsRows(20)
	if rows <= 2 {
		t.Fatal("options rows should include wrapped custom", rows)
	}
	if active := form.activeEndRow(20); active != rows-1 {
		t.Fatal("active custom end row", active, rows)
	}
	if scroll := form.optionsScroll(3, 20); scroll != rows-3 {
		t.Fatal("options scroll follows custom end", scroll, rows)
	}
	// A tiny width clamps the prefix indent and still returns one row.
	if got := form.customRows(1); len(got) == 0 {
		t.Fatal("width one custom rows")
	}
	if got := form.customRows(10); len(got) < 5 {
		t.Fatal("narrow custom wrapping", len(got))
	}
}
