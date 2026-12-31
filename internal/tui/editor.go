package tui

import (
	"errors"
	"fmt"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"
)

const EditCapacity = 65536
const undoLimit = 64
const pasteBudget = 1 << 20

type editorSnapshot struct {
	buffer []rune
	cursor int
}
type pastePayload struct{ marker, text string }

// Editor uses Unicode scalar indices, matching the original composer's editing
// semantics. The renderer separately measures graphemes and terminal cells.
// Its zero value is an empty editor. It must not be copied after use.
type Editor struct {
	buffer                   []rune
	cursor                   int
	revision, bufferRevision uint64
	anchor                   int
	anchored                 bool
	history                  []string
	selected                 int
	browsing                 bool
	draft                    string
	draftPastes              []pastePayload
	kill                     string
	undo, redo               []editorSnapshot
	inserting                bool
	pastes                   []pastePayload
	layoutCache              editorLayoutCache
}

func (e *Editor) Text() string             { return string(e.buffer) }
func (e *Editor) BeforeCursor() string     { return string(e.buffer[:e.cursor]) }
func (e *Editor) Cursor() int              { return e.cursor }
func (e *Editor) Revision() uint64         { return e.revision }
func (e *Editor) BufferRevision() uint64   { return e.bufferRevision }
func (e *Editor) Multiline() bool          { return slices.Contains(e.buffer, '\n') }
func (e *Editor) snapshot() editorSnapshot { return editorSnapshot{slices.Clone(e.buffer), e.cursor} }
func (e *Editor) restore(s editorSnapshot) {
	e.revision++
	e.bufferRevision++
	e.buffer = s.buffer
	e.cursor = min(s.cursor, len(e.buffer))
	e.browsing = false
	e.anchored = false
	e.inserting = false
}
func pushSnapshot(stack *[]editorSnapshot, s editorSnapshot) {
	*stack = append(*stack, s)
	if len(*stack) > undoLimit {
		copy(*stack, (*stack)[1:])
		*stack = (*stack)[:undoLimit]
	}
}
func (e *Editor) record(coalesce bool) {
	// A shift movement clamped at a boundary can leave an empty selection.
	// Its anchor must not survive a mutation and point beyond the new buffer.
	if !e.HasSelection() {
		e.anchored = false
	}
	e.revision++
	if coalesce && e.inserting {
		return
	}
	pushSnapshot(&e.undo, e.snapshot())
	e.redo = nil
	e.inserting = coalesce
}
func (e *Editor) Selection() (start, end int, ok bool) {
	if !e.anchored || e.anchor == e.cursor {
		return 0, 0, false
	}
	return min(e.anchor, e.cursor), max(e.anchor, e.cursor), true
}
func (e *Editor) HasSelection() bool { _, _, ok := e.Selection(); return ok }
func (e *Editor) SelectedText() (string, bool) {
	a, b, ok := e.Selection()
	if !ok {
		return "", false
	}
	return expandPastes(string(e.buffer[a:b]), e.pastes), true
}
func (e *Editor) SelectAll() { e.anchored = len(e.buffer) > 0; e.anchor = 0; e.cursor = len(e.buffer) }
func (e *Editor) MoveTo(index int, extend bool) {
	index = max(0, min(index, len(e.buffer)))
	if extend {
		if !e.anchored {
			e.anchor = e.cursor
			e.anchored = true
		}
	} else {
		e.anchored = false
	}
	e.cursor = index
}
func (e *Editor) dropSelection() {
	if a, b, ok := e.Selection(); ok {
		e.buffer = slices.Delete(e.buffer, a, b)
		e.cursor = a
		e.bufferRevision++
	}
	e.anchored = false
}
func (e *Editor) Insert(c rune) {
	if !utf8.ValidRune(c) {
		return
	}
	replacing := e.HasSelection()
	if !replacing && len(e.buffer) >= EditCapacity {
		return
	}
	if replacing {
		e.record(false)
		e.dropSelection()
		e.inserting = true
	} else {
		e.record(true)
	}
	if len(e.buffer) < EditCapacity {
		e.buffer = slices.Insert(e.buffer, e.cursor, c)
		e.bufferRevision++
		e.cursor++
	}
}
func (e *Editor) ReplaceRange(start, end int, text string) int {
	start = max(0, min(start, len(e.buffer)))
	end = min(max(start, end), len(e.buffer))
	available := EditCapacity - (len(e.buffer) - (end - start))
	inserted := []rune(text)
	inserted = inserted[:min(len(inserted), available)]
	e.record(false)
	e.buffer = slices.Replace(e.buffer, start, end, inserted...)
	e.bufferRevision++
	e.cursor = start + len(inserted)
	e.anchored = false
	e.browsing = false
	return len(inserted)
}
func (e *Editor) Backspace() {
	if e.HasSelection() {
		e.record(false)
		e.dropSelection()
	} else if e.cursor > 0 {
		e.record(false)
		e.cursor--
		e.buffer = slices.Delete(e.buffer, e.cursor, e.cursor+1)
		e.bufferRevision++
	}
}
func (e *Editor) Delete() {
	if e.HasSelection() {
		e.record(false)
		e.dropSelection()
	} else if e.cursor < len(e.buffer) {
		e.record(false)
		e.buffer = slices.Delete(e.buffer, e.cursor, e.cursor+1)
		e.bufferRevision++
	}
}
func (e *Editor) Left(extend bool)  { e.MoveTo(e.cursor-1, extend) }
func (e *Editor) Right(extend bool) { e.MoveTo(e.cursor+1, extend) }
func (e *Editor) lineStart(index int) int {
	for index > 0 && e.buffer[index-1] != '\n' {
		index--
	}
	return index
}
func (e *Editor) lineEnd(index int) int {
	for index < len(e.buffer) && e.buffer[index] != '\n' {
		index++
	}
	return index
}
func (e *Editor) Home(extend bool)        { e.MoveTo(e.lineStart(e.cursor), extend) }
func (e *Editor) End(extend bool)         { e.MoveTo(e.lineEnd(e.cursor), extend) }
func (e *Editor) BufferStart(extend bool) { e.MoveTo(0, extend) }
func (e *Editor) BufferEnd(extend bool)   { e.MoveTo(len(e.buffer), extend) }
func editorWord(c rune) bool {
	return c == '_' || unicode.IsLetter(c) || unicode.IsNumber(c) || unicode.Is(unicode.Properties["Other_Alphabetic"], c)
}
func (e *Editor) wordLeft(index int) int {
	for index > 0 && !editorWord(e.buffer[index-1]) {
		index--
	}
	for index > 0 && editorWord(e.buffer[index-1]) {
		index--
	}
	return index
}
func (e *Editor) wordRight(index int) int {
	if index < len(e.buffer) && editorWord(e.buffer[index]) {
		for index < len(e.buffer) && editorWord(e.buffer[index]) {
			index++
		}
	} else {
		for index < len(e.buffer) && !editorWord(e.buffer[index]) {
			index++
		}
		for index < len(e.buffer) && editorWord(e.buffer[index]) {
			index++
		}
	}
	return index
}
func (e *Editor) WordLeft(extend bool)  { e.MoveTo(e.wordLeft(e.cursor), extend) }
func (e *Editor) WordRight(extend bool) { e.MoveTo(e.wordRight(e.cursor), extend) }
func (e *Editor) take(a, b int) {
	if a >= b {
		return
	}
	e.record(false)
	e.kill = string(e.buffer[a:b])
	e.buffer = slices.Delete(e.buffer, a, b)
	e.bufferRevision++
	e.cursor = a
	e.anchored = false
}
func (e *Editor) takeSelection() bool {
	if a, b, ok := e.Selection(); ok {
		e.take(a, b)
		return true
	}
	return false
}
func (e *Editor) KillWordLeft() {
	if !e.takeSelection() {
		e.take(e.wordLeft(e.cursor), e.cursor)
	}
}
func (e *Editor) KillWordRight() {
	if !e.takeSelection() {
		e.take(e.cursor, e.wordRight(e.cursor))
	}
}
func (e *Editor) KillToLineStart() {
	if e.takeSelection() {
		return
	}
	start := e.lineStart(e.cursor)
	if start == e.cursor && start > 0 {
		start--
	}
	e.take(start, e.cursor)
}
func (e *Editor) KillToLineEnd() {
	if !e.takeSelection() {
		e.take(e.cursor, e.lineEnd(e.cursor))
	}
}
func (e *Editor) KillText() string { return e.kill }
func (e *Editor) Yank() {
	text := []rune(e.kill)
	a, b, _ := e.Selection()
	if len(text) == 0 || len(e.buffer)-(b-a)+len(text) > EditCapacity {
		return
	}
	e.record(false)
	e.dropSelection()
	e.buffer = slices.Insert(e.buffer, e.cursor, text...)
	e.cursor += len(text)
	e.bufferRevision++
}
func (e *Editor) Undo() bool {
	if len(e.undo) == 0 {
		return false
	}
	s := e.undo[len(e.undo)-1]
	e.undo = e.undo[:len(e.undo)-1]
	pushSnapshot(&e.redo, e.snapshot())
	e.restore(s)
	return true
}
func (e *Editor) Redo() bool {
	if len(e.redo) == 0 {
		return false
	}
	s := e.redo[len(e.redo)-1]
	e.redo = e.redo[:len(e.redo)-1]
	pushSnapshot(&e.undo, e.snapshot())
	e.restore(s)
	return true
}
func (e *Editor) lineUp() (int, bool) {
	start := e.lineStart(e.cursor)
	if start == 0 {
		return 0, false
	}
	end := start - 1
	return min(e.lineStart(end)+e.cursor-start, end), true
}
func (e *Editor) lineDown() (int, bool) {
	end := e.lineEnd(e.cursor)
	if end == len(e.buffer) {
		return 0, false
	}
	return min(end+1+e.cursor-e.lineStart(e.cursor), e.lineEnd(end+1)), true
}
func (e *Editor) Up(extend bool) {
	index, ok := e.lineUp()
	if extend {
		if !e.Multiline() {
			index, ok = 0, true
		}
		if ok {
			e.MoveTo(index, true)
		}
	} else if ok {
		e.MoveTo(index, false)
	} else {
		e.PreviousHistory()
	}
}
func (e *Editor) Down(extend bool) {
	index, ok := e.lineDown()
	if extend {
		if !e.Multiline() {
			index, ok = len(e.buffer), true
		}
		if ok {
			e.MoveTo(index, true)
		}
	} else if ok {
		e.MoveTo(index, false)
	} else {
		e.NextHistory()
	}
}
func (e *Editor) Clear() {
	e.revision++
	e.bufferRevision++
	e.buffer = nil
	e.pastes = nil
	e.cursor = 0
	e.anchored = false
	e.browsing = false
	e.undo = nil
	e.redo = nil
	e.inserting = false
}
func (e *Editor) set(text string, pastes []pastePayload) {
	e.revision++
	e.bufferRevision++
	e.buffer = []rune(text)
	e.pastes = slices.Clone(pastes)
	e.cursor = len(e.buffer)
	e.anchored = false
	e.undo = nil
	e.redo = nil
	e.inserting = false
}
func boundedEditorText(text string, limit int) string {
	text = Sanitize(text)
	if len(text) <= limit {
		return text
	}
	for limit > 0 && !utf8.RuneStart(text[limit]) {
		limit--
	}
	return text[:limit]
}
func rememberEditorHistory(history []string, text string) []string {
	text = boundedEditorText(text, 16*1024)
	if text == "" || len(history) > 0 && history[len(history)-1] == text {
		return history
	}
	history = append(history, text)
	total := 0
	start := len(history)
	for start > 0 && len(history)-start < 100 && total+len(history[start-1]) <= 128*1024 {
		start--
		total += len(history[start])
	}
	return slices.Clone(history[start:])
}
func (e *Editor) LoadHistory(entries []string) {
	if e.browsing {
		e.browsing = false
		e.set(e.draft, e.draftPastes)
		e.draft = ""
		e.draftPastes = nil
	}
	e.history = nil
	for _, entry := range entries {
		e.history = rememberEditorHistory(e.history, entry)
	}
}
func (e *Editor) RestoreDraft(text string) {
	if text = boundedEditorText(text, 32*1024); text != "" {
		e.set(text, nil)
	}
}
func (e *Editor) Remember() { e.history = rememberEditorHistory(e.history, e.ExpandedText()) }
func (e *Editor) PreviousHistory() {
	if len(e.history) == 0 {
		return
	}
	if !e.browsing {
		e.draft = e.Text()
		e.draftPastes = slices.Clone(e.pastes)
		e.selected = len(e.history)
	}
	e.browsing = true
	e.selected = max(0, e.selected-1)
	e.set(e.history[e.selected], nil)
}
func (e *Editor) NextHistory() {
	if !e.browsing {
		return
	}
	if e.selected+1 < len(e.history) {
		e.selected++
		e.set(e.history[e.selected], nil)
	} else {
		e.browsing = false
		e.set(e.draft, e.draftPastes)
	}
}
func NormalizeNewlines(text string) string {
	return strings.ReplaceAll(strings.ReplaceAll(text, "\r\n", "\n"), "\r", "\n")
}
func expandPastes(text string, pastes []pastePayload) string {
	if len(pastes) == 0 {
		return text
	}
	used := make([]bool, len(pastes))
	var out strings.Builder
	for {
		start := strings.IndexByte(text, '[')
		if start < 0 {
			break
		}
		out.WriteString(text[:start])
		text = text[start:]
		found := false
		for i, p := range pastes {
			if !used[i] && strings.HasPrefix(text, p.marker) {
				used[i] = true
				out.WriteString(p.text)
				text = text[len(p.marker):]
				found = true
				break
			}
		}
		if !found {
			out.WriteByte('[')
			text = text[1:]
		}
	}
	out.WriteString(text)
	return out.String()
}
func (e *Editor) ExpandedText() string { return expandPastes(e.Text(), e.pastes) }

// InsertPaste fails atomically rather than silently truncating a large payload.
// Removed markers retain their payload until Clear so undo never loses data.
func (e *Editor) InsertPaste(text string) error {
	if len(text) > pasteBudget || !utf8.ValidString(text) {
		return errors.New("paste exceeds the text budget or is not UTF-8")
	}
	text = NormalizeNewlines(text)
	characters := utf8.RuneCountInString(text)
	marker := ""
	if characters > 1000 || len(e.buffer)+characters > EditCapacity {
		lines := strings.Count(text, "\n")
		if text != "" && !strings.HasSuffix(text, "\n") {
			lines++
		}
		marker = fmt.Sprintf("[Pasted text - %d words - %d lines]", len(strings.Fields(text)), lines)
	}
	if marker != "" {
		total := len(text)
		for _, p := range e.pastes {
			total += len(p.text)
		}
		if total > pasteBudget {
			return errors.New("paste payload budget exceeded")
		}
		a, b, _ := e.Selection()
		if len(e.buffer)-(b-a)+utf8.RuneCountInString(marker) > EditCapacity {
			return errors.New("composer is full")
		}
	}
	if e.HasSelection() {
		e.record(false)
		e.dropSelection()
		e.inserting = true
	}
	if marker != "" {
		e.revision++
		e.pastes = append(e.pastes, pastePayload{marker, text})
		text = marker
	}
	for _, c := range text {
		e.Insert(c)
	}
	return nil
}
func (e *Editor) InsertAttachmentMarker(index int) {
	before := e.cursor > 0 && !unicode.IsSpace(e.buffer[e.cursor-1])
	after := e.cursor == len(e.buffer) || !unicode.IsSpace(e.buffer[e.cursor])
	if before {
		e.Insert(' ')
	}
	for _, c := range fmt.Sprintf("[Image %d]", index) {
		e.Insert(c)
	}
	if after {
		e.Insert(' ')
	}
}
