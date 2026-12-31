// Bounded Vim-style composer editing with numeric line addresses, never
// external execution.
package tui

import (
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"
)

type VimMode uint8

const (
	VimNormal VimMode = iota
	VimInsert
	VimVisual
)

func (m VimMode) Label() string {
	switch m {
	case VimInsert:
		return "INSERT"
	case VimVisual:
		return "VISUAL"
	default:
		return "NORMAL"
	}
}

type Vim struct {
	mode            VimMode
	command         *string
	clipboardYank   *string
	notice          *string
	count           int
	operator        *rune
	textObject      *bool
	operatorCount   int
	g               bool
	find            *rune
	replace         *int
	register        string
	linewise        bool
	sequence        []Key
	last            []Key
	dirty           bool
	insertUndo      *int
	composerWidth   *int
	visualColumn    *int
	historyRecalled bool
}

func (v *Vim) Mode() VimMode { return v.mode }

func (v *Vim) SetComposerWidth(width int) {
	width = max(1, width)
	if v.composerWidth == nil || *v.composerWidth != width {
		v.visualColumn = nil
	}
	v.composerWidth = &width
}

func (v *Vim) CommandLine() (string, bool) {
	if v.command == nil {
		return "", false
	}
	return *v.command, true
}

func (v *Vim) TakeClipboardYank() (string, bool) {
	if v.clipboardYank == nil {
		return "", false
	}
	value := *v.clipboardYank
	v.clipboardYank = nil
	return value, true
}

func (v *Vim) TakeNotice() (string, bool) {
	if v.notice == nil {
		return "", false
	}
	value := *v.notice
	v.notice = nil
	return value, true
}

func (v *Vim) TakeHistoryRecall() bool {
	recalled := v.historyRecalled
	v.historyRecalled = false
	return recalled
}

func (v *Vim) commandKey(key Key, editor *Editor) bool {
	switch key.Code {
	case KeyEnter:
		command := ""
		if v.command != nil {
			command = *v.command
			v.command = nil
		}
		if line, ok := v.address(editor, command); ok {
			editor.cursor = v.lineIndex(editor, line)
			editor.anchored = false
			editor.inserting = false
		} else {
			message := "Use :N, :+N, :-N, :., or :$ to move to a draft line."
			v.notice = &message
		}
	case KeyBackspace:
		if v.command != nil && *v.command != "" {
			_, size := utf8.DecodeLastRuneInString(*v.command)
			*v.command = (*v.command)[:len(*v.command)-size]
		}
	case KeyChar:
		if v.command != nil && !unicode.IsControl(key.Rune) && len(*v.command) < 32 {
			*v.command += string(key.Rune)
		}
	}
	return true
}

func vimSaturatingAdd(a, b int) int {
	if b > 0 && a > int(^uint(0)>>1)-b {
		return int(^uint(0) >> 1)
	}
	if b < 0 && a < -int(^uint(0)>>1)-1-b {
		return -int(^uint(0)>>1) - 1
	}
	return a + b
}

func (v *Vim) address(editor *Editor, command string) (int, bool) {
	current := 0
	for i := 0; i < editor.cursor && i < len(editor.buffer); i++ {
		if editor.buffer[i] == '\n' {
			current++
		}
	}
	last := 0
	for _, character := range editor.buffer {
		if character == '\n' {
			last++
		}
	}
	command = strings.TrimSpace(command)
	var line int
	switch command {
	case ".":
		line = current
	case "$":
		line = last
	default:
		if command == "" {
			return 0, false
		}
		relative := 0
		digits := command
		switch command[0] {
		case '+':
			relative, digits = 1, command[1:]
		case '-':
			relative, digits = -1, command[1:]
		}
		if digits == "" {
			return 0, false
		}
		for _, character := range digits {
			if character < '0' || character > '9' {
				return 0, false
			}
		}
		count, err := strconv.Atoi(digits)
		if err != nil {
			return 0, false
		}
		switch relative {
		case 1:
			line = vimSaturatingAdd(current, count)
		case -1:
			if count > current {
				line = 0
			} else {
				line = current - count
			}
		default:
			if count == 0 {
				return 0, false
			}
			line = count - 1
		}
	}
	if line > last {
		line = last
	}
	return line, true
}

// KeyWithCancel keeps editing keys from contributing to host interruption.
func (v *Vim) KeyWithCancel(key Key, editor *Editor, cancel *CancelGuard) bool {
	handled := v.Key(key, editor)
	if handled || v.mode != VimNormal {
		cancel.Reset()
	}
	return handled
}

// Key returns false only for host shortcuts or Esc in Normal mode.
func (v *Vim) Key(key Key, editor *Editor) bool {
	if key.Code != KeyUp && key.Code != KeyDown {
		v.visualColumn = nil
	}
	if key.IsChar('.') && v.awaitsCommand() {
		v.repeatLast(editor)
		return true
	}
	v.historyRecalled = false
	before := editor.BufferRevision()
	if len(v.sequence) < EditCapacity {
		v.sequence = append(v.sequence, key)
	}
	replacing := v.replace != nil
	handled := v.process(key, editor)
	undo := !replacing && v.mode == VimNormal &&
		(key.IsChar('u') || key.IsChar('r') && key.Ctrl())
	v.dirty = v.dirty || editor.BufferRevision() != before && !undo
	if v.commandComplete() {
		if v.dirty {
			v.last = append(v.last[:0], v.sequence...)
		}
		v.sequence = nil
		v.dirty = false
	}
	return handled
}

func (v *Vim) awaitsCommand() bool {
	return v.mode == VimNormal && v.operator == nil && v.command == nil && v.replace == nil
}

func (v *Vim) commandComplete() bool {
	return v.mode == VimNormal && v.operator == nil && v.find == nil && v.replace == nil && !v.g && v.count == 0
}

func (v *Vim) repeatLast(editor *Editor) {
	replay := append([]Key(nil), v.last...)
	count := max(v.count, 1)
	v.count = 0
	for i := 0; i < count; i++ {
		for _, key := range replay {
			v.Key(key, editor)
		}
	}
}

func (v *Vim) insert(editor *Editor) {
	if v.insertUndo == nil {
		start := len(editor.undo)
		v.insertUndo = &start
		editor.record(false)
	}
	v.mode = VimInsert
	editor.anchored = false
}

func (v *Vim) escape(editor *Editor) bool {
	consumed := v.mode != VimNormal || v.operator != nil || v.find != nil || v.replace != nil || v.g || v.count > 0 || v.command != nil
	if v.mode == VimInsert {
		if v.insertUndo != nil {
			start := *v.insertUndo
			if keep := start + 1; len(editor.undo) > keep {
				editor.undo = editor.undo[:keep]
			}
			v.insertUndo = nil
		}
		if editor.cursor > editor.lineStart(editor.cursor) {
			editor.cursor--
		}
	}
	editor.inserting = false
	editor.anchored = false
	v.mode = VimNormal
	v.command = nil
	v.operator = nil
	v.textObject = nil
	v.operatorCount = 0
	v.find = nil
	v.replace = nil
	v.g = false
	v.count = 0
	return consumed
}

func (v *Vim) process(key Key, editor *Editor) bool {
	if key.Code == KeyEsc {
		return v.escape(editor)
	}
	if v.replace != nil {
		value := *v.replace
		v.replace = nil
		v.replaceCharacters(key, value, editor)
		return true
	}
	if key.Mods&KeyModAlt != 0 {
		return false
	}
	if key.Mods&KeyModCtrl != 0 {
		return v.controlKey(key, editor)
	}
	if v.command != nil {
		return v.commandKey(key, editor)
	}
	if v.opensCommandLine(key) {
		v.openCommandLine()
		return true
	}
	if v.mode == VimInsert {
		return v.insertKey(key, editor)
	}
	if v.mode == VimVisual && v.visualArrow(key, editor) {
		return true
	}
	if key.Code == KeyUp || key.Code == KeyDown {
		v.arrowVertical(key, editor)
		return true
	}
	var character rune
	switch key.Code {
	case KeyChar:
		character = key.Rune
	case KeyLeft:
		character = 'h'
	case KeyRight:
		character = 'l'
	default:
		return false
	}
	if !v.pendingKey(character, editor) && !v.prefixKey(character, editor) {
		v.normalKey(character, editor)
	}
	return true
}

func (v *Vim) replaceCharacters(key Key, count int, editor *Editor) {
	var character rune
	switch {
	case key.Code == KeyChar && key.Mods&(KeyModCtrl|KeyModAlt) == 0 && !unicode.IsControl(key.Rune):
		character = key.Rune
	case key.Code == KeyEnter && key.Mods == 0:
		character = '\n'
	case key.Code == KeyTab && key.Mods == 0:
		character = '\t'
	default:
		return
	}
	start := editor.cursor
	if count > editor.lineEnd(start)-start || count <= 0 {
		return
	}
	editor.record(false)
	editor.anchored = false
	if character == '\n' {
		editor.buffer = append(editor.buffer[:start], append([]rune{'\n'}, editor.buffer[start+count:]...)...)
		editor.cursor = start + 1
	} else {
		for index := start; index < start+count; index++ {
			editor.buffer[index] = character
		}
		editor.cursor = start + count - 1
	}
	editor.noteBufferChange()
	v.dirty = true
}

func (v *Vim) controlKey(key Key, editor *Editor) bool {
	redo := v.mode == VimNormal && v.command == nil && key.IsChar('r')
	if redo {
		editor.Redo()
	}
	return redo
}

func (v *Vim) opensCommandLine(key Key) bool {
	return v.mode == VimNormal && v.find == nil && v.textObject == nil && key.IsChar(':')
}

func (v *Vim) openCommandLine() {
	command := ""
	v.command = &command
	v.operator = nil
	v.operatorCount = 0
	v.count = 0
	v.g = false
	v.find = nil
}

func (v *Vim) insertKey(key Key, editor *Editor) bool {
	switch key.Code {
	case KeyChar:
		editor.Insert(key.Rune)
	case KeyBackspace:
		editor.Backspace()
	case KeyDelete:
		editor.Delete()
	case KeyEnter, KeyTab:
		return false
	case KeyLeft:
		editor.Left(false)
	case KeyRight:
		editor.Right(false)
	case KeyUp, KeyDown:
		v.arrowVertical(key, editor)
	case KeyHome:
		if v.composerWidth != nil {
			editor.HomeVisual(*v.composerWidth, false)
		} else {
			editor.Home(false)
		}
	case KeyEnd:
		if v.composerWidth != nil {
			editor.EndVisual(*v.composerWidth, false)
		} else {
			editor.End(false)
		}
	default:
		return false
	}
	return true
}

func (v *Vim) arrowVertical(key Key, editor *Editor) {
	before := editor.Text()
	if key.Code == KeyUp {
		editor.Up(false)
	} else {
		editor.Down(false)
	}
	if editor.Text() != before {
		v.historyRecalled = true
	}
}

func (v *Vim) visualArrow(key Key, editor *Editor) bool {
	if key.Code != KeyLeft && key.Code != KeyRight && key.Code != KeyUp && key.Code != KeyDown {
		return false
	}
	count := v.takeCount()
	switch key.Code {
	case KeyLeft:
		if count > editor.cursor {
			editor.cursor = 0
		} else {
			editor.cursor -= count
		}
	case KeyRight:
		target := vimSaturatingAdd(editor.cursor, count)
		limit := len(editor.buffer) - 1
		if limit < editor.cursor {
			limit = editor.cursor
		}
		editor.cursor = min(target, limit)
	default:
		v.visualVertical(editor, key.Code == KeyDown, count)
	}
	return true
}

func (v *Vim) pendingKey(character rune, editor *Editor) bool {
	if v.textObject != nil {
		around := *v.textObject
		v.textObject = nil
		v.objectKey(character, around, editor)
	} else if v.find != nil {
		motion := *v.find
		v.find = nil
		count := v.takeCount()
		start := editor.cursor
		end := v.findTarget(editor, motion, character, count)
		v.finishMotion(editor, start, end, motion == 'f' || motion == 't')
	} else if character >= '0' && character <= '9' && (character != '0' || v.count > 0) {
		v.count = min(v.count*10+int(character-'0'), 9999)
	} else if v.g {
		v.gKey(character, editor)
	} else {
		return false
	}
	return true
}

func (v *Vim) objectKey(character rune, around bool, editor *Editor) {
	count := v.takeCount()
	start, end, ok := vimTextObjectRange(editor.buffer, editor.cursor, character, around, count)
	if !ok {
		v.operator = nil
		return
	}
	if v.operator != nil {
		operator := *v.operator
		v.operator = nil
		v.operate(editor, operator, start, end, false)
	} else if start < end {
		editor.anchored = true
		editor.anchor = start
		editor.cursor = end - 1
		editor.inserting = false
	}
}

func (v *Vim) gKey(character rune, editor *Editor) {
	v.g = false
	if character != 'g' {
		v.operator = nil
		v.count = 0
		return
	}
	start := editor.cursor
	line := v.takeCount() - 1
	end := v.lineIndex(editor, line)
	if v.operator != nil {
		operator := *v.operator
		v.operator = nil
		v.lineOperation(editor, operator, start, end)
	} else {
		v.finishMotion(editor, start, end, false)
	}
}

func (v *Vim) prefixKey(character rune, editor *Editor) bool {
	if (character == 'i' || character == 'a') && (v.operator != nil || v.mode == VimVisual) {
		around := character == 'a'
		v.textObject = &around
	} else if character == 'g' {
		v.g = true
	} else if character == 'f' || character == 't' || character == 'F' || character == 'T' {
		find := character
		v.find = &find
	} else if v.mode == VimVisual && (character == 'd' || character == 'x' || character == 'c' || character == 'y') {
		anchor := editor.cursor
		if editor.anchored {
			anchor = editor.anchor
		}
		start := min(anchor, editor.cursor)
		end := min(max(anchor, editor.cursor)+1, len(editor.buffer))
		v.operate(editor, character, start, end, false)
	} else if character == 'd' || character == 'c' || character == 'y' {
		v.operatorKey(character, editor)
	} else {
		return false
	}
	return true
}

func (v *Vim) operatorKey(character rune, editor *Editor) {
	if v.operator == nil || *v.operator != character {
		value := character
		v.operator = &value
		v.operatorCount = max(v.count, 1)
		v.count = 0
		return
	}
	count := v.takeCount()
	start := editor.lineStart(editor.cursor)
	end := start
	for i := 0; i < count; i++ {
		end = min(editor.lineEnd(end)+1, len(editor.buffer))
	}
	v.operate(editor, character, start, end, true)
}

func (v *Vim) normalKey(character rune, editor *Editor) {
	explicitCount := v.count > 0
	count := v.takeCount()
	start := editor.cursor
	target, ok := v.motionTarget(character, count, explicitCount, editor)
	if !ok {
		v.actionKey(character, count, editor)
		return
	}
	if (character == 'j' || character == 'k' || character == 'G') && v.operator != nil {
		operator := *v.operator
		v.operator = nil
		v.lineOperation(editor, operator, start, target)
		return
	}
	onWord := start >= 0 && start < len(editor.buffer) && !unicode.IsSpace(editor.buffer[start])
	changeWord := character == 'w' && v.operator != nil && *v.operator == 'c' && onWord
	v.finishMotion(editor, start, target, character == 'e' || character == '$' || changeWord)
}

func (v *Vim) motionTarget(character rune, count int, explicitCount bool, editor *Editor) (int, bool) {
	start := editor.cursor
	switch character {
	case 'h':
		lineStart := editor.lineStart(start)
		target := start - count
		if count > start {
			target = 0
		}
		return max(target, lineStart), true
	case 'l':
		limit := editor.lineEnd(start) - 1
		if limit < start {
			limit = start
		}
		return min(vimSaturatingAdd(start, count), limit), true
	case 'j', 'k':
		delta := 1
		if character == 'k' {
			delta = -1
		}
		for i := 0; i < count; i++ {
			v.vertical(editor, delta)
		}
		return editor.cursor, true
	case 'w', 'b', 'e':
		return v.wordTarget(character, count, editor), true
	case '0':
		return editor.lineStart(start), true
	case '$':
		lineStart := editor.lineStart(start)
		limit := editor.lineEnd(start) - 1
		if limit < lineStart {
			limit = lineStart
		}
		return limit, true
	case 'G':
		if explicitCount {
			return v.lineIndex(editor, count-1), true
		}
		return editor.lineStart(len(editor.buffer)), true
	default:
		return 0, false
	}
}

func (v *Vim) wordTarget(character rune, count int, editor *Editor) int {
	target := editor.cursor
	for i := 0; i < count; i++ {
		onWord := target >= 0 && target < len(editor.buffer) && !unicode.IsSpace(editor.buffer[target])
		motion := character
		if character == 'w' && v.operator != nil && *v.operator == 'c' && onWord {
			motion = 'e'
		}
		target = vimWord(editor, target, motion)
	}
	return target
}

func (v *Vim) actionKey(character rune, count int, editor *Editor) {
	start := editor.cursor
	switch character {
	case 'r':
		if v.mode == VimNormal && v.operator == nil {
			value := count
			v.replace = &value
		} else {
			v.operator = nil
		}
	case 'v':
		v.toggleVisual(editor)
	case 'i', 'a', 'I', 'A', 'o', 'O':
		v.openInsert(character, editor)
	case 'x':
		end := min(vimSaturatingAdd(start, count), editor.lineEnd(start))
		v.operate(editor, 'd', start, end, false)
	case 'p':
		v.paste(count, editor)
	case 'u':
		for i := 0; i < count; i++ {
			editor.Undo()
		}
	default:
		v.operator = nil
	}
}

func (v *Vim) toggleVisual(editor *Editor) {
	if v.mode == VimVisual {
		v.mode = VimNormal
		editor.anchored = false
	} else {
		v.mode = VimVisual
		editor.anchored = true
		editor.anchor = editor.cursor
	}
}

func (v *Vim) openInsert(character rune, editor *Editor) {
	start := editor.cursor
	switch character {
	case 'a':
		editor.cursor = min(start+1, editor.lineEnd(start))
	case 'I':
		editor.cursor = editor.lineStart(start)
		for editor.cursor < len(editor.buffer) {
			current := editor.buffer[editor.cursor]
			if current == '\n' || !unicode.IsSpace(current) {
				break
			}
			editor.cursor++
		}
	case 'A':
		editor.cursor = editor.lineEnd(start)
	case 'o':
		v.openLine(true, editor)
	case 'O':
		v.openLine(false, editor)
	}
	v.insert(editor)
}

func (v *Vim) openLine(below bool, editor *Editor) {
	start := editor.cursor
	v.insert(editor)
	if below {
		editor.cursor = editor.lineEnd(start)
	} else {
		editor.cursor = editor.lineStart(start)
	}
	editor.Insert('\n')
	if !below && editor.cursor > 0 {
		editor.cursor--
	}
}

func (v *Vim) paste(count int, editor *Editor) {
	if v.register == "" {
		return
	}
	start := editor.cursor
	// A paste only adds text, so a Visual anchor stays valid. record drops an
	// empty one.
	anchored := editor.anchored
	editor.record(false)
	editor.anchored = anchored
	if v.linewise {
		editor.cursor = min(editor.lineEnd(start)+1, len(editor.buffer))
	} else {
		editor.cursor = min(start+1, len(editor.buffer))
	}
	payload := v.pastePayload(editor)
	available := max(0, EditCapacity-len(editor.buffer))
	var inserted []rune
	if payload != "" && available > 0 {
		for repeat := 0; repeat < count && len(inserted) < available; repeat++ {
			for _, character := range payload {
				if len(inserted) >= available {
					break
				}
				inserted = append(inserted, character)
			}
		}
	}
	if len(inserted) > 0 {
		editor.buffer = append(editor.buffer[:editor.cursor], append(inserted, editor.buffer[editor.cursor:]...)...)
		editor.cursor += len(inserted)
		editor.noteBufferChange()
	}
	if editor.cursor > 0 {
		editor.cursor--
	}
}

func (v *Vim) pastePayload(editor *Editor) string {
	payload := v.register
	if !v.linewise {
		return payload
	}
	if !strings.HasSuffix(payload, "\n") {
		payload += "\n"
	}
	if editor.cursor == len(editor.buffer) && len(editor.buffer) > 0 && editor.buffer[len(editor.buffer)-1] != '\n' {
		payload = "\n" + payload[:len(payload)-1]
	}
	return payload
}

func (v *Vim) lineOperation(editor *Editor, operator rune, start, target int) {
	from := editor.lineStart(min(start, target))
	to := min(editor.lineEnd(max(start, target))+1, len(editor.buffer))
	v.operate(editor, operator, from, to, true)
}

func (v *Vim) takeCount() int {
	count := max(v.count, 1) * max(v.operatorCount, 1)
	v.count = 0
	v.operatorCount = 0
	return min(count, 9999)
}

func (v *Vim) lineIndex(editor *Editor, line int) int {
	index := 0
	for i := 0; i < line; i++ {
		index = min(editor.lineEnd(index)+1, len(editor.buffer))
	}
	return index
}

func (v *Vim) visualVertical(editor *Editor, down bool, count int) {
	if v.composerWidth == nil {
		delta := -1
		if down {
			delta = 1
		}
		for i := 0; i < count; i++ {
			v.vertical(editor, delta)
		}
		return
	}
	width := *v.composerWidth
	caret := CaretPosition(Sanitize(editor.BeforeCursor()), width)
	row, column := caret.Row, caret.Column
	if v.visualColumn == nil {
		value := column
		v.visualColumn = &value
	} else {
		column = *v.visualColumn
	}
	lastRow := CaretPosition(Sanitize(editor.Text()), width).Row
	targetRow := row - count
	if targetRow < 0 {
		targetRow = 0
	}
	if down {
		targetRow = min(vimSaturatingAdd(row, count), lastRow)
	}
	if targetRow != row {
		anchored, anchor := editor.anchored, editor.anchor
		editor.PlaceCaret(targetRow, column, width)
		editor.anchored = anchored
		editor.anchor = anchor
	}
}

func (v *Vim) vertical(editor *Editor, delta int) {
	start := editor.lineStart(editor.cursor)
	column := editor.cursor - start
	var next int
	if delta < 0 {
		if start == 0 {
			return
		}
		next = editor.lineStart(start - 1)
	} else {
		end := editor.lineEnd(editor.cursor)
		if end == len(editor.buffer) {
			return
		}
		next = end + 1
	}
	editor.cursor = min(next+column, editor.lineEnd(next))
}

func vimWord(editor *Editor, at int, motion rune) int {
	b := editor.buffer
	if len(b) == 0 {
		return 0
	}
	if at > len(b)-1 {
		at = len(b) - 1
	}
	switch motion {
	case 'b':
		return vimWordBack(b, at)
	case 'w':
		return vimWordForward(b, at)
	default:
		return vimWordEnd(b, at)
	}
}

func vimWordBack(b []rune, at int) int {
	if at > 0 {
		at--
	}
	for at > 0 && vimClass(b[at]) == 0 {
		at--
	}
	kind := vimClass(b[at])
	for at > 0 && vimClass(b[at-1]) == kind {
		at--
	}
	return at
}

func vimWordForward(b []rune, at int) int {
	kind := vimClass(b[at])
	for at < len(b) && vimClass(b[at]) == kind {
		at++
	}
	for at < len(b) && vimClass(b[at]) == 0 {
		at++
	}
	return at
}

func vimWordEnd(b []rune, at int) int {
	at = min(at+1, len(b)-1)
	for at < len(b)-1 && vimClass(b[at]) == 0 {
		at++
	}
	kind := vimClass(b[at])
	for at < len(b)-1 && vimClass(b[at+1]) == kind {
		at++
	}
	return at
}

func (v *Vim) findTarget(editor *Editor, motion, needle rune, count int) int {
	at := editor.cursor
	original := editor.cursor
	for i := 0; i < count; i++ {
		next := -1
		if motion == 'f' || motion == 't' {
			end := editor.lineEnd(at)
			for index := at + 1; index < end; index++ {
				if editor.buffer[index] == needle {
					next = index
					break
				}
			}
		} else {
			start := editor.lineStart(at)
			for index := at - 1; index >= start; index-- {
				if editor.buffer[index] == needle {
					next = index
					break
				}
			}
		}
		if next < 0 {
			return original
		}
		at = next
	}
	switch motion {
	case 't':
		if at > 0 {
			at--
		} else {
			at = 0
		}
	case 'T':
		at = min(at+1, len(editor.buffer))
	}
	return at
}

func (v *Vim) finishMotion(editor *Editor, start, target int, inclusive bool) {
	if v.operator != nil {
		operator := *v.operator
		v.operator = nil
		from := min(start, target)
		to := max(start, target)
		if inclusive {
			to++
		}
		to = min(to, len(editor.buffer))
		v.operate(editor, operator, from, to, false)
	} else {
		editor.cursor = min(target, len(editor.buffer))
		editor.inserting = false
	}
}

func (v *Vim) operate(editor *Editor, operator rune, start, end int, linewise bool) {
	v.operator = nil
	start = max(0, min(start, len(editor.buffer)))
	end = max(start, min(end, len(editor.buffer)))
	v.register = string(editor.buffer[start:end])
	if operator == 'y' && start < end {
		yank := editor.expandedRange(start, end)
		v.clipboardYank = &yank
	}
	v.linewise = linewise
	editor.anchored = false
	v.mode = VimNormal
	if operator != 'y' {
		if operator == 'c' {
			v.insert(editor)
		} else {
			editor.record(false)
		}
		deleteEnd := end
		if linewise && operator == 'c' && end > start && end > 0 && editor.buffer[end-1] == '\n' {
			deleteEnd--
		}
		if start < deleteEnd {
			editor.buffer = append(editor.buffer[:start], editor.buffer[deleteEnd:]...)
			editor.noteBufferChange()
		}
	}
	editor.cursor = min(start, len(editor.buffer))
}

func (e *Editor) noteBufferChange() {
	e.bufferRevision++
}

func (e *Editor) expandedRange(start, end int) string {
	start = max(0, min(start, len(e.buffer)))
	end = max(start, min(end, len(e.buffer)))
	return expandPastes(string(e.buffer[start:end]), e.pastes)
}
