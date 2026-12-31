package tui

import (
	"strings"
	"testing"
)

func vimSetup(text string) (*Vim, *Editor) {
	editor := &Editor{}
	for _, character := range text {
		editor.Insert(character)
	}
	editor.BufferStart(false)
	return &Vim{}, editor
}

func vimSetupAt(text string, cursor int) (*Vim, *Editor) {
	vim, editor := vimSetup(text)
	for i := 0; i < cursor; i++ {
		editor.Right(false)
	}
	return vim, editor
}

func vimKeys(vim *Vim, editor *Editor, text string) {
	for _, character := range text {
		vim.Key(CharKey(character, 0), editor)
	}
}

func vimEscape(vim *Vim, editor *Editor) bool {
	return vim.Key(NamedKey(KeyEsc, 0), editor)
}

func vimArrow(vim *Vim, editor *Editor, code KeyCode) bool {
	return vim.Key(NamedKey(code, 0), editor)
}

func TestVimMotionsCountsOperatorsAndFind(t *testing.T) {
	for _, item := range []struct{ command, expected string }{
		{"dw", "two three"},
		{"2dw", "three"},
		{"d2w", "three"},
		{"x", "ne two three"},
		{"d$", ""},
	} {
		vim, editor := vimSetup("one two three")
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.expected {
			t.Fatal(item.command, editor.Text())
		}
	}
	vim, editor := vimSetup("one two three")
	for _, step := range []struct {
		keys, before string
	}{
		{"w", "one "},
		{"e", "one tw"},
		{"b", "one "},
		{"0ft", "one "},
		{"$F ", "one two"},
		{"0tt", "one"},
		{"$T ", "one two "},
	} {
		vimKeys(vim, editor, step.keys)
		if editor.BeforeCursor() != step.before {
			t.Fatal(step.keys, editor.BeforeCursor())
		}
	}
}

func TestVimInsertionChangeVisualRepeatUndo(t *testing.T) {
	vim, editor := vimSetup("one two")
	vimKeys(vim, editor, "cwnew")
	if vim.Mode() != VimInsert {
		t.Fatal("change word mode", vim.Mode())
	}
	if !vimEscape(vim, editor) || editor.Text() != "new two" {
		t.Fatal("change word result", editor.Text())
	}
	vimKeys(vim, editor, "u")
	if editor.Text() != "one two" {
		t.Fatal("change word undo", editor.Text())
	}
	vim, editor = vimSetup("abc def")
	vimKeys(vim, editor, "x.")
	if editor.Text() != "c def" {
		t.Fatal("dot repeat", editor.Text())
	}
	vimKeys(vim, editor, "vld")
	if editor.Text() != "def" {
		t.Fatal("visual delete", editor.Text())
	}
	vim, editor = vimSetup("abc")
	vimKeys(vim, editor, "ihello")
	vimEscape(vim, editor)
	vimKeys(vim, editor, "u")
	if editor.Text() != "abc" {
		t.Fatal("insert undo", editor.Text())
	}
	vim.Key(CharKey('r', KeyModCtrl), editor)
	if editor.Text() != "helloabc" {
		t.Fatal("redo", editor.Text())
	}
}

func TestVimUnicodeAndPastePayloadSurviveUndo(t *testing.T) {
	vim, editor := vimSetup("世界 word")
	vimKeys(vim, editor, "dw")
	if editor.Text() != "word" {
		t.Fatal("word delete", editor.Text())
	}
	vimKeys(vim, editor, "u")
	if editor.Text() != "世界 word" {
		t.Fatal("word delete undo", editor.Text())
	}
	payload := strings.Repeat("long pasted text\n", 1000)
	vim, editor = vimSetup("")
	vimKeys(vim, editor, "i")
	if err := editor.InsertPaste(payload); err != nil {
		t.Fatal(err)
	}
	vimEscape(vim, editor)
	if editor.ExpandedText() != payload {
		t.Fatal("paste expansion")
	}
	vimKeys(vim, editor, "u")
	if editor.Text() != "" {
		t.Fatal("paste undo", len(editor.Text()))
	}
}

func TestVimReplaceCharactersAndPendingCounts(t *testing.T) {
	for _, item := range []struct{ text, command, expected, before string }{
		{"abc", "rX", "Xbc", ""},
		{"abc", "2rX", "XXc", "X"},
		{"abc", "3r世", "世世世", "世世"},
		{"世界!", "lr🙂", "世🙂!", "世"},
		{"abc", "r ", " bc", ""},
		{"abc", "r2", "2bc", ""},
		{"abc", "rr", "rbc", ""},
		{"abc", "r:", ":bc", ""},
	} {
		vim, editor := vimSetup(item.text)
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.expected || editor.BeforeCursor() != item.before || vim.Mode() != VimNormal {
			t.Fatal(item.command, editor.Text(), editor.BeforeCursor(), vim.Mode())
		}
		if _, ok := vim.CommandLine(); ok {
			t.Fatal("replace opened command line", item.command)
		}
		vimKeys(vim, editor, "u")
		if editor.Text() != item.text {
			t.Fatal("replace undo", item.command, editor.Text())
		}
	}
	for _, character := range []rune{'X', 'u', '.'} {
		vim, editor := vimSetup("abc")
		vimKeys(vim, editor, "r"+string(character)+"l.")
		if editor.Text() != string(character)+string(character)+"c" {
			t.Fatal("repeat replace", character, editor.Text())
		}
		vimKeys(vim, editor, "u")
		if editor.Text() != string(character)+"bc" {
			t.Fatal("repeat replace undo", character, editor.Text())
		}
	}
	vim, editor := vimSetup("abcdef")
	vimKeys(vim, editor, "2rXl.")
	if editor.Text() != "XXXXef" {
		t.Fatal("count repeat replace", editor.Text())
	}
	for _, item := range []struct{ text, command string }{
		{"", "rX"},
		{"\nabc", "rX"},
		{"ab\ncd", "3rX"},
		{"abc", "$2rX"},
	} {
		vim, editor := vimSetup(item.text)
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.text {
			t.Fatal("cross-line replace", item.command, editor.Text())
		}
		vimKeys(vim, editor, "0x")
		if vim.Mode() != VimNormal || strings.Contains(editor.Text(), "X") {
			t.Fatal("pending replace count", item.command, editor.Text())
		}
	}
	vim, editor = vimSetup("abc")
	vimKeys(vim, editor, "2r")
	var cancel CancelGuard
	if !vim.KeyWithCancel(NamedKey(KeyEsc, 0), editor, &cancel) {
		t.Fatal("Esc not consumed by replacement")
	}
	if cancel.Press(0, ptrString("turn")) {
		t.Fatal("Esc armed turn cancellation")
	}
	if editor.Text() != "abc" {
		t.Fatal("cancelled replacement edited", editor.Text())
	}
	vimKeys(vim, editor, "x")
	if editor.Text() != "bc" {
		t.Fatal("Esc did not clear replacement count", editor.Text())
	}
	vim, editor = vimSetup("abcd")
	vimKeys(vim, editor, "2r")
	if !vim.Key(NamedKey(KeyEnter, 0), editor) || editor.Text() != "\ncd" || editor.BeforeCursor() != "\n" {
		t.Fatal("replace enter", editor.Text(), editor.BeforeCursor())
	}
	vimKeys(vim, editor, "u2r")
	if !vim.Key(NamedKey(KeyTab, 0), editor) || editor.Text() != "\t\tcd" {
		t.Fatal("replace tab", editor.Text())
	}
	vimKeys(vim, editor, "u")
	if editor.Text() != "abcd" {
		t.Fatal("replace enter undo", editor.Text())
	}
	vim, editor = vimSetup("abc")
	vimKeys(vim, editor, "ir")
	if editor.Text() != "rabc" || vim.Mode() != VimInsert {
		t.Fatal("insert r", editor.Text(), vim.Mode())
	}
}

func TestVimLinesYankPutAndInsertCommands(t *testing.T) {
	vim, editor := vimSetup("one\ntwo\nthree")
	vimKeys(vim, editor, "j")
	if editor.BeforeCursor() != "one\n" {
		t.Fatal("j", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "k")
	if editor.BeforeCursor() != "" {
		t.Fatal("k", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "G")
	if editor.BeforeCursor() != "one\ntwo\n" {
		t.Fatal("G", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "gg")
	if editor.BeforeCursor() != "" {
		t.Fatal("gg", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "yyp")
	if editor.Text() != "one\none\ntwo\nthree" {
		t.Fatal("yyp", editor.Text())
	}
	vimKeys(vim, editor, "ggdd")
	if editor.Text() != "one\ntwo\nthree" {
		t.Fatal("ggdd", editor.Text())
	}
	for _, item := range []struct{ command, expected string }{
		{"i", "Xabc"},
		{"a", "aXbc"},
		{"I", "Xabc"},
		{"A", "abcX"},
		{"o", "abc\nX"},
		{"O", "X\nabc"},
	} {
		vim, editor := vimSetup("abc")
		vimKeys(vim, editor, item.command)
		vimKeys(vim, editor, "X")
		vimEscape(vim, editor)
		if editor.Text() != item.expected {
			t.Fatal(item.command, editor.Text())
		}
	}
	for _, item := range []struct{ command, expected string }{
		{"dj", "three"},
		{"dG", ""},
		{"ccX", "X\ntwo\nthree"},
	} {
		vim, editor := vimSetup("one\ntwo\nthree")
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.expected {
			t.Fatal(item.command, editor.Text())
		}
	}
}

func TestVimInsertAndNormalVerticalArrowsAndHistory(t *testing.T) {
	editor := &Editor{}
	editor.LoadHistory([]string{"first\nentry", "second"})
	for _, character := range "draft\nline" {
		editor.Insert(character)
	}
	editor.BufferStart(false)
	vim := &Vim{}
	vimKeys(vim, editor, "i")
	if vim.Mode() != VimInsert {
		t.Fatal("insert mode")
	}
	if !vimArrow(vim, editor, KeyUp) || editor.Text() != "second" || editor.BeforeCursor() != "second" {
		t.Fatal("history second", editor.Text())
	}
	if !vimArrow(vim, editor, KeyUp) || editor.Text() != "first\nentry" {
		t.Fatal("history first", editor.Text())
	}
	if !vimArrow(vim, editor, KeyDown) || editor.Text() != "second" {
		t.Fatal("history down", editor.Text())
	}
	if !vimArrow(vim, editor, KeyDown) || editor.Text() != "draft\nline" || editor.BeforeCursor() != "draft\nline" {
		t.Fatal("history draft", editor.Text())
	}
	if vim.Mode() != VimInsert {
		t.Fatal("recall left insert mode")
	}

	editor = &Editor{}
	editor.LoadHistory([]string{"older"})
	for _, character := range "abc\ndef\nghi" {
		editor.Insert(character)
	}
	editor.BufferStart(false)
	editor.Right(false)
	editor.Right(false)
	vim = &Vim{}
	vimKeys(vim, editor, "i")
	if !vimArrow(vim, editor, KeyDown) || editor.BeforeCursor() != "abc\nde" {
		t.Fatal("insert down multiline", editor.BeforeCursor())
	}
	if !vimArrow(vim, editor, KeyDown) || editor.BeforeCursor() != "abc\ndef\ngh" || editor.Text() != "abc\ndef\nghi" {
		t.Fatal("insert down last line", editor.BeforeCursor(), editor.Text())
	}
	if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != "abc\nde" {
		t.Fatal("insert up middle", editor.BeforeCursor())
	}
	if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != "ab" || editor.Text() != "abc\ndef\nghi" {
		t.Fatal("insert up first line", editor.BeforeCursor(), editor.Text())
	}
	if !vimArrow(vim, editor, KeyUp) || editor.Text() != "older" {
		t.Fatal("insert up history", editor.Text())
	}

	editor = &Editor{}
	editor.LoadHistory([]string{"older"})
	for _, character := range "ab\ncd" {
		editor.Insert(character)
	}
	editor.BufferStart(false)
	vim = &Vim{}
	vimKeys(vim, editor, "kjj")
	if editor.Text() != "ab\ncd" || vim.Mode() != VimNormal {
		t.Fatal("normal k/j history", editor.Text(), vim.Mode())
	}

	editor = &Editor{}
	editor.LoadHistory([]string{"older"})
	for _, character := range "abc\ndef\nghi" {
		editor.Insert(character)
	}
	editor.BufferStart(false)
	editor.Right(false)
	editor.Right(false)
	vim = &Vim{}
	if vim.Mode() != VimNormal {
		t.Fatal("initial normal")
	}
	for _, want := range []string{"abc\nde", "abc\ndef\ngh"} {
		if !vimArrow(vim, editor, KeyDown) || editor.BeforeCursor() != want {
			t.Fatal("normal down", want, editor.BeforeCursor())
		}
	}
	if editor.Text() != "abc\ndef\nghi" {
		t.Fatal("normal arrows recalled history")
	}
	for _, want := range []string{"abc\nde", "ab"} {
		if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != want {
			t.Fatal("normal up", want, editor.BeforeCursor())
		}
	}
	if editor.Text() != "abc\ndef\nghi" {
		t.Fatal("normal up recalled history")
	}
	if !vimArrow(vim, editor, KeyDown) {
		t.Fatal("first normal down again", editor.BeforeCursor())
	}
	if !vimArrow(vim, editor, KeyDown) || editor.BeforeCursor() != "abc\ndef\ngh" {
		t.Fatal("normal down again", editor.BeforeCursor())
	}
	if editor.Text() != "abc\ndef\nghi" || vim.Mode() != VimNormal {
		t.Fatal("normal vertical final", editor.Text(), vim.Mode())
	}
	editor = &Editor{}
	editor.LoadHistory([]string{"older"})
	for _, character := range "draft" {
		editor.Insert(character)
	}
	vim = &Vim{}
	if !vimArrow(vim, editor, KeyUp) || editor.Text() != "older" || vim.Mode() != VimNormal {
		t.Fatal("normal top history", editor.Text(), vim.Mode())
	}
}

func TestVimTextObjectsWordsQuotesPairsAndOperators(t *testing.T) {
	for _, item := range []struct {
		text         string
		cursor       int
		command, out string
	}{
		{"one two three", 5, "diw", "one  three"},
		{"one two three", 5, "daw", "one three"},
		{"one two", 5, "daw", "one"},
		{"one  two three", 3, "diw", "onetwo three"},
		{"one  two three", 3, "daw", "one three"},
		{"hello.world next", 7, "diw", "hello. next"},
		{"hello.world next", 7, "diW", " next"},
		{"one two three", 1, "d2iw", " three"},
		{"one two three", 1, "2diw", " three"},
		{"héllo 世界 next", 7, "diw", "héllo  next"},
	} {
		vim, editor := vimSetupAt(item.text, item.cursor)
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.out || vim.Mode() != VimNormal || editor.HasSelection() {
			t.Fatal(item.command, item.text, editor.Text(), vim.Mode(), editor.HasSelection())
		}
		vimKeys(vim, editor, "u")
		if editor.Text() != item.text {
			t.Fatal("word object undo", item.command, item.text, editor.Text())
		}
	}
	for _, item := range []struct {
		text         string
		cursor       int
		command, out string
	}{
		{"say \"hello world\" now", 7, "di\"", "say \"\" now"},
		{"say \"hello world\" now", 7, "da\"", "say  now"},
		{"say 'hello' now", 6, "di'", "say '' now"},
		{"say `hello` now", 6, "di`", "say `` now"},
		{"say \"héllo\" now", 0, "di\"", "say \"\" now"},
		{"say \"a\\\"b\" now", 7, "di\"", "say \"\" now"},
		{"'one' 'two'", 8, "di'", "'one' ''"},
	} {
		vim, editor := vimSetupAt(item.text, item.cursor)
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.out {
			t.Fatal(item.command, item.text, editor.Text())
		}
	}
	for _, item := range []struct {
		text         string
		cursor       int
		command, out string
	}{
		{"a (one (two) three) z", 9, "di(", "a (one () three) z"},
		{"a (one (two) three) z", 9, "d2i(", "a () z"},
		{"a (one (two) three) z", 9, "da)", "a (one  three) z"},
		{"(one\ntwo)", 4, "dib", "()"},
		{"[one]", 0, "di]", "[]"},
		{"[one]", 4, "da[", ""},
		{"{one}", 2, "diB", "{}"},
		{"{one}", 2, "da}", ""},
	} {
		vim, editor := vimSetupAt(item.text, item.cursor)
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.out {
			t.Fatal(item.command, item.text, editor.Text())
		}
	}
	vim, editor := vimSetupAt("a [hello] z", 5)
	vimKeys(vim, editor, "va[d")
	if editor.Text() != "a  z" {
		t.Fatal("visual text object", editor.Text())
	}
	vim, editor = vimSetupAt("\"\"", 0)
	vimKeys(vim, editor, "ci\"X")
	vimEscape(vim, editor)
	if editor.Text() != "\"X\"" {
		t.Fatal("change empty quote", editor.Text())
	}
	vim, editor = vimSetupAt("a \"hello\" z", 5)
	vimKeys(vim, editor, "ci\"new")
	vimEscape(vim, editor)
	if editor.Text() != "a \"new\" z" || vim.Mode() != VimNormal {
		t.Fatal("change quote", editor.Text())
	}
	vimKeys(vim, editor, "u")
	if editor.Text() != "a \"hello\" z" {
		t.Fatal("change quote undo", editor.Text())
	}
	for _, item := range []struct{ text, command string }{
		{"plain", "di\""},
		{"(unclosed", "di("},
		{"plain", "di#"},
		{"\"one\ntwo\"", "di\""},
	} {
		vim, editor := vimSetup(item.text)
		vimKeys(vim, editor, item.command)
		if editor.Text() != item.text || vim.Mode() != VimNormal {
			t.Fatal("missing object edited", item.command, editor.Text())
		}
		if _, ok := vim.TakeClipboardYank(); ok {
			t.Fatal("missing object yank", item.command)
		}
		vimKeys(vim, editor, "l")
		if editor.Text() != item.text {
			t.Fatal("missing object pending operator", item.command, editor.Text())
		}
	}
	vim, editor = vimSetup("one two three")
	vimKeys(vim, editor, "2di")
	if !vimEscape(vim, editor) {
		t.Fatal("Esc should clear pending text object")
	}
	vimKeys(vim, editor, "dw")
	if editor.Text() != "two three" {
		t.Fatal("operator after cancelled object", editor.Text())
	}
	vim, editor = vimSetup("one two three")
	vimKeys(vim, editor, "diww.")
	if editor.Text() != "  three" {
		t.Fatal("repeat text object delete", editor.Text())
	}
	vim, editor = vimSetup("key:value")
	vimKeys(vim, editor, "f:")
	if editor.BeforeCursor() != "key" {
		t.Fatal("find colon", editor.BeforeCursor())
	}
	if _, ok := vim.CommandLine(); ok {
		t.Fatal("find colon opened command line")
	}
}

func TestVimVisualYanksAndVerticalWrapping(t *testing.T) {
	vim, editor := vimSetup("héllo 世界\nsecond")
	vimKeys(vim, editor, "vly")
	yank, ok := vim.TakeClipboardYank()
	if !ok || yank != "hé" {
		t.Fatal("visual yank", yank, ok)
	}
	if _, ok := vim.TakeClipboardYank(); ok {
		t.Fatal("yank request repeated")
	}
	vimKeys(vim, editor, "p")
	if editor.Text() != "hhééllo 世界\nsecond" {
		t.Fatal("put after yank", editor.Text())
	}
	vim, editor = vimSetup("one\ntwo")
	vimKeys(vim, editor, "yy")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != "one\n" {
		t.Fatal("line yank", yank, ok)
	}
	vimKeys(vim, editor, "dw")
	if _, ok := vim.TakeClipboardYank(); ok {
		t.Fatal("delete wrote clipboard")
	}

	original := "abc\ndef\nghi"
	vim, editor = vimSetup(original)
	editor.LoadHistory([]string{"older message"})
	vimKeys(vim, editor, "Glv")
	if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != "abc\nd" || vim.Mode() != VimVisual {
		t.Fatal("visual up anchor", editor.BeforeCursor(), vim.Mode())
	}
	if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != "a" {
		t.Fatal("visual up second", editor.BeforeCursor())
	}
	if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != "a" || editor.Text() != original {
		t.Fatal("visual history recall", editor.BeforeCursor(), editor.Text())
	}
	vimKeys(vim, editor, "y")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != "bc\ndef\ngh" {
		t.Fatal("vertical yank", yank, ok)
	}
	vim, editor = vimSetup(original)
	vimKeys(vim, editor, "lv")
	for i := 0; i < 3; i++ {
		if !vimArrow(vim, editor, KeyDown) {
			t.Fatal("visual down unhandled")
		}
	}
	if editor.BeforeCursor() != "abc\ndef\ng" {
		t.Fatal("visual down", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "y")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != "bc\ndef\ngh" {
		t.Fatal("visual down yank", yank, ok)
	}

	original = "ab\n\n世界"
	vim, editor = vimSetup(original)
	vimKeys(vim, editor, "v")
	for i := 0; i < 20; i++ {
		if !vimArrow(vim, editor, KeyRight) {
			t.Fatal("visual right")
		}
	}
	if editor.BeforeCursor() != "ab\n\n世" {
		t.Fatal("visual right clamp", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "y")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != original {
		t.Fatal("horizontal selection", yank, ok)
	}
	vim, editor = vimSetup(original)
	vimKeys(vim, editor, "G$v")
	for i := 0; i < 20; i++ {
		if !vimArrow(vim, editor, KeyLeft) {
			t.Fatal("visual left")
		}
	}
	if editor.BeforeCursor() != "" {
		t.Fatal("visual left clamp", editor.BeforeCursor())
	}
	vimKeys(vim, editor, "y")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != original {
		t.Fatal("reverse selection", yank, ok)
	}

	original = "abcdefghij\nxy\nklmnopqrst"
	vim, editor = vimSetup(original)
	vim.SetComposerWidth(5)
	vimKeys(vim, editor, "lllv")
	for _, want := range []string{
		"abcdefgh",
		"abcdefghij\nxy",
		"abcdefghij\nxy\nklm",
		"abcdefghij\nxy\nklmnopqr",
	} {
		if !vimArrow(vim, editor, KeyDown) || editor.BeforeCursor() != want {
			t.Fatal("wrapped down", want, editor.BeforeCursor())
		}
	}
	for _, want := range []string{"abcdefghij\nxy\nklm", "abcdefghij\nxy", "abcdefgh", "abc"} {
		if !vimArrow(vim, editor, KeyUp) || editor.BeforeCursor() != want {
			t.Fatal("wrapped up", want, editor.BeforeCursor())
		}
	}
	vimKeys(vim, editor, "y")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != "d" || editor.Text() != original {
		t.Fatal("wrapped yank", yank, ok, editor.Text())
	}

	vim, editor = vimSetup("")
	payload := strings.Repeat("Unicode 世界\n", 500)
	if err := editor.InsertPaste(payload); err != nil {
		t.Fatal(err)
	}
	editor.BufferStart(false)
	vimKeys(vim, editor, "v$y")
	if yank, ok = vim.TakeClipboardYank(); !ok || yank != payload {
		t.Fatal("long paste yank", len(yank), ok)
	}
	vim, editor = vimSetup(original)
	vim.SetComposerWidth(24)
	vimKeys(vim, editor, "l")
	vimKeys(vim, editor, "v")
	if !vimArrow(vim, editor, KeyDown) || editor.BeforeCursor() == "" {
		t.Fatal("wrapped unicode?")
	}
}

func TestVimColonAddressesCancelAndHistoryFlags(t *testing.T) {
	text := "first\n世界\nthird\nfourth\nfifth"
	vim, editor := vimSetup(text)
	for _, item := range []struct{ command, before string }{
		{":+3", "first\n世界\nthird\n"},
		{":-1", "first\n世界\n"},
		{":2", "first\n"},
		{":$", "first\n世界\nthird\nfourth\n"},
		{":-99999", ""},
		{":+99999", "first\n世界\nthird\nfourth\n"},
		{":.", "first\n世界\nthird\nfourth\n"},
	} {
		vimKeys(vim, editor, item.command)
		if line, ok := vim.CommandLine(); !ok || line != item.command[1:] {
			t.Fatal("command line", item.command, line, ok)
		}
		if !vim.Key(NamedKey(KeyEnter, 0), editor) {
			t.Fatal("command Enter not consumed", item.command)
		}
		if _, ok := vim.CommandLine(); ok {
			t.Fatal("command line not cleared", item.command)
		}
		if editor.BeforeCursor() != item.before || editor.Text() != text {
			t.Fatal("address target", item.command, editor.BeforeCursor())
		}
	}
	if vim.Key(NamedKey(KeyEnter, 0), editor) {
		t.Fatal("ordinary Enter handled as command")
	}
	vim, editor = vimSetup("one\ntwo")
	for _, command := range []string{":w", ":!echo no", ":0", ":999999999999999999999999999999999", ":"} {
		vimKeys(vim, editor, command)
		if !vim.Key(NamedKey(KeyEnter, 0), editor) {
			t.Fatal("invalid command Enter", command)
		}
		if _, ok := vim.TakeNotice(); !ok {
			t.Fatal("invalid command notice", command)
		}
		if editor.BeforeCursor() != "" || editor.Text() != "one\ntwo" {
			t.Fatal("invalid command edited draft", command, editor.BeforeCursor(), editor.Text())
		}
	}
	var cancel CancelGuard
	vimKeys(vim, editor, ":+1")
	if !vim.KeyWithCancel(NamedKey(KeyEsc, 0), editor, &cancel) {
		t.Fatal("Esc in command line")
	}
	if _, ok := vim.CommandLine(); ok {
		t.Fatal("Esc retained command line")
	}
	if cancel.Press(0, ptrString("turn")) {
		t.Fatal("command Esc armed cancellation")
	}
	if editor.BeforeCursor() != "" {
		t.Fatal("cancelled command moved cursor", editor.BeforeCursor())
	}

	for _, command := range []string{"i", "v", "c", "d"} {
		vim, editor = vimSetup("draft")
		vimKeys(vim, editor, command)
		before := vim.TakeHistoryRecall()
		vimKeys(vim, editor, "/")
		if vim.Mode() == VimInsert {
			if vim.TakeHistoryRecall() {
				t.Fatal("slash insert flagged history", command)
			}
		}
		_ = before
	}
	vim, editor = vimSetup("draft")
	editor.LoadHistory([]string{"older"})
	vimKeys(vim, editor, "i")
	if !vimArrow(vim, editor, KeyUp) || editor.Text() != "older" {
		t.Fatal("history recall setup")
	}
	if !vim.TakeHistoryRecall() {
		t.Fatal("recall flag missing")
	}
	vimKeys(vim, editor, "/")
	if vim.TakeHistoryRecall() {
		t.Fatal("recall flag not cleared")
	}
	vimKeys(vim, editor, "x")
	if vim.TakeHistoryRecall() {
		t.Fatal("second key recall flag")
	}
	// Counts stay bounded at 9999 and respect the edit capacity.
	vim, editor = vimSetup(strings.Repeat("a", 7000))
	vimKeys(vim, editor, "9999x")
	if len(editor.Text()) != max(7000-9999, 0) && len(editor.Text()) != 0 {
		t.Fatal("count bound", len(editor.Text()))
	}
}

func TestVimPasteKeepsTheVisualSelection(t *testing.T) {
	vim, editor := vimSetup("hello")
	vimKeys(vim, editor, "xv;p")
	if selected, ok := editor.SelectedText(); vim.Mode() != VimVisual || !ok || selected != "é" && selected != "e" {
		t.Fatal(vim.Mode(), selected, ok, editor.Text())
	}
}
