package tui

import (
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

const questionCustomBytes = 2000
const questionCustomPrefixWidth = 14

// QuestionForm owns local answer selection and custom text. It is separate
// from drafts, commands, and permission grants.
type QuestionForm struct {
	Question protocol.Question
	selected int
	choices  []int
	custom   string
	editing  bool
	pending  bool
	scroll   uint16
}

func NewQuestionForm(question protocol.Question) (*QuestionForm, error) {
	if err := question.Validate(); err != nil {
		return nil, err
	}
	return &QuestionForm{Question: question}, nil
}

func (f *QuestionForm) IsPending() bool { return f.pending }
func (f *QuestionForm) IsEditing() bool { return f.editing }
func (f *QuestionForm) Selected() int   { return f.selected }
func (f *QuestionForm) Choices() []int  { return append([]int(nil), f.choices...) }
func (f *QuestionForm) Custom() string  { return f.custom }
func (f *QuestionForm) Scroll() uint16  { return f.scroll }

func (f *QuestionForm) customIndex() int { return len(f.Question.Options) }
func (f *QuestionForm) customSelected() bool {
	return f.Question.AllowCustom && f.selected == f.customIndex()
}
func (f *QuestionForm) lastSelection() int {
	value := len(f.Question.Options)
	if f.Question.AllowCustom {
		value++
	}
	if value > 0 {
		value--
	}
	return value
}

func (f *QuestionForm) answer(cancel bool) (protocol.Command, bool) {
	options := len(f.Question.Options)
	var selections []uint
	if !cancel && !f.editing {
		if f.Question.Multiple {
			for _, index := range f.choices {
				if index >= 0 && index < options {
					selections = append(selections, uint(index))
				}
			}
		} else if f.selected >= 0 && f.selected < options {
			selections = append(selections, uint(f.selected))
		}
	}
	var custom *string
	if !cancel && f.editing && strings.TrimSpace(f.custom) != "" {
		text := f.custom
		custom = &text
	}
	if !cancel && len(selections) == 0 && custom == nil {
		return nil, false
	}
	f.pending = true
	return protocol.AnswerQuestionCommand{QuestionAnswer: protocol.QuestionAnswer{
		QuestionID: f.Question.ID,
		Session:    f.Question.SessionID,
		Selections: selections,
		Custom:     custom,
		Cancel:     cancel,
	}}, true
}

// Paste adds visible characters to an open custom answer without exceeding
// the answer byte bound.
func (f *QuestionForm) Paste(text string) {
	if !f.editing || f.pending {
		return
	}
	for _, character := range text {
		if unicode.IsControl(character) {
			continue
		}
		size := utf8.RuneLen(character)
		if size < 0 || len(f.custom)+size > questionCustomBytes {
			break
		}
		f.custom += string(character)
	}
}

func questionWord(character rune) bool {
	return unicode.IsLetter(character) || unicode.IsNumber(character) || character == '_'
}

func (f *QuestionForm) killWordLeft() {
	characters := []rune(f.custom)
	index := len(characters)
	for index > 0 && !questionWord(characters[index-1]) {
		index--
	}
	for index > 0 && questionWord(characters[index-1]) {
		index--
	}
	f.custom = string(characters[:index])
}

// Key handles one question key. The returned command is sent only when the
// form finishes a non-cancelled or cancelled answer.
func (f *QuestionForm) Key(key Key) (protocol.Command, bool) {
	if f.pending {
		return nil, false
	}
	if command, consumed := f.commandKey(key); consumed {
		return command, command != nil
	}
	if f.editing {
		f.editKey(key)
		return nil, false
	}
	f.navigateKey(key)
	return nil, false
}

// commandKey returns a command and whether the key was consumed.
func (f *QuestionForm) commandKey(key Key) (protocol.Command, bool) {
	if key.Code == KeyEsc {
		if f.editing {
			f.editing = false
			return nil, true
		}
		command, _ := f.answer(true)
		return command, true
	}
	if key.IsChar('c') && key.Ctrl() {
		command, _ := f.answer(true)
		return command, true
	}
	if key.Code != KeyEnter {
		return nil, false
	}
	if !f.editing && f.customSelected() {
		f.editing = true
		return nil, true
	}
	command, ok := f.answer(false)
	if ok {
		return command, true
	}
	return nil, true
}

func (f *QuestionForm) editKey(key Key) {
	switch {
	case key.Code == KeyUp:
		f.editing = false
		if f.selected > 0 {
			f.selected--
		}
	case key.Code == KeyDown:
		f.editing = false
		if f.selected < f.lastSelection() {
			f.selected++
		}
	case key.Code == KeyBackspace && (key.Ctrl() || key.Alt()):
		f.killWordLeft()
	case key.IsChar('w') || key.IsChar('W'):
		if key.Ctrl() && !key.Alt() {
			f.killWordLeft()
		}
	case key.Code == KeyBackspace:
		if f.custom != "" {
			_, size := utf8.DecodeLastRuneInString(f.custom)
			f.custom = f.custom[:len(f.custom)-size]
		}
	case key.Code == KeyTab:
		f.editing = false
	case key.Code == KeyChar && !key.Ctrl() && !key.Alt() && !unicode.IsControl(key.Rune):
		size := utf8.RuneLen(key.Rune)
		if size >= 0 && len(f.custom)+size <= questionCustomBytes {
			f.custom += string(key.Rune)
		}
	}
}

func (f *QuestionForm) navigateKey(key Key) {
	switch {
	case key.Code == KeyPageUp:
		if f.scroll >= 2 {
			f.scroll -= 2
		} else {
			f.scroll = 0
		}
	case key.Code == KeyPageDown:
		if uint32(f.scroll)+2 > 0xffff {
			f.scroll = 0xffff
		} else {
			f.scroll += 2
		}
	case key.Code == KeyUp:
		if f.selected > 0 {
			f.selected--
		}
	case key.Code == KeyDown:
		if f.selected < f.lastSelection() {
			f.selected++
		}
	case key.Code == KeyChar && f.customSelected() && !key.Ctrl() && !key.Alt() && !unicode.IsControl(key.Rune):
		size := utf8.RuneLen(key.Rune)
		if size >= 0 && len(f.custom)+size <= questionCustomBytes {
			f.editing = true
			f.custom += string(key.Rune)
		} else if key.Rune == ' ' && f.Question.Multiple {
			f.toggleChoice()
		}
	case key.IsChar(' ') && f.Question.Multiple:
		f.toggleChoice()
	case key.Code == KeyTab && f.Question.AllowCustom:
		f.editing = true
	}
}

func (f *QuestionForm) toggleChoice() {
	for i, index := range f.choices {
		if index == f.selected {
			f.choices = append(f.choices[:i], f.choices[i+1:]...)
			return
		}
	}
	f.choices = append(f.choices, f.selected)
}

// Click maps a terminal cell to an option or the custom row using the same
// layout as the question renderer. It reports whether selection or editing
// changed.
func (f *QuestionForm) Click(column, row int, area Rect) bool {
	if !insideQuestionBody(area, column, row) {
		return false
	}
	bodyHeight := area.Height - 1
	questionHeight := min(bodyHeight, 2)
	if bodyHeight <= questionHeight {
		return false
	}
	optionsY := area.Y + 1 + questionHeight
	optionsHeight := bodyHeight - questionHeight
	if row < optionsY || row >= optionsY+optionsHeight {
		return false
	}
	width := area.Width - 2
	scroll := f.optionsScroll(optionsHeight, width)
	line := scroll + (row - optionsY)
	if f.selectOption(line) {
		return true
	}
	return f.selectCustom(line, width)
}

func (f *QuestionForm) selectOption(line int) bool {
	if line < 0 || line >= len(f.Question.Options) {
		return false
	}
	changed := f.selected != line || f.editing
	f.selected = line
	f.editing = false
	if f.Question.Multiple {
		found := false
		for i, index := range f.choices {
			if index == line {
				f.choices = append(f.choices[:i], f.choices[i+1:]...)
				found = true
				break
			}
		}
		if !found {
			f.choices = append(f.choices, line)
		}
		changed = true
	}
	return changed
}

func (f *QuestionForm) selectCustom(line, width int) bool {
	if !f.Question.AllowCustom {
		return false
	}
	if line < 0 || line >= f.optionsRows(width) {
		return false
	}
	custom := len(f.Question.Options)
	changed := f.selected != custom || !f.editing
	f.selected = custom
	f.editing = true
	return changed
}

func (f *QuestionForm) activeEntry() int {
	if f.editing {
		return f.customIndex()
	}
	return f.selected
}

func (f *QuestionForm) customRows(width int) []string {
	indent := min(questionCustomPrefixWidth, max(0, width-1))
	body := max(1, width-indent)
	if f.editing {
		body = max(1, body-1)
	}
	return WrapComposer(Sanitize(f.custom), body)
}

func (f *QuestionForm) optionsRows(width int) int {
	custom := 0
	if f.Question.AllowCustom {
		custom = len(f.customRows(width))
	}
	return len(f.Question.Options) + custom
}

func (f *QuestionForm) activeEndRow(width int) int {
	if f.Question.AllowCustom && f.activeEntry() == f.customIndex() {
		rows := f.optionsRows(width)
		if rows > 0 {
			return rows - 1
		}
		return 0
	}
	return f.activeEntry()
}

func (f *QuestionForm) optionsScroll(height, width int) int {
	active := f.activeEndRow(width)
	visible := 0
	if height > 0 {
		visible = height - 1
	}
	if active > visible {
		return active - visible
	}
	return 0
}

func insideQuestionBody(area Rect, column, row int) bool {
	if area.Width <= 2 || area.Height <= 1 {
		return false
	}
	if column < area.X+2 || column >= area.X+area.Width {
		return false
	}
	return row > area.Y && row < area.Y+area.Height
}
