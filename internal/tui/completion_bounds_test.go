package tui

import (
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func writeFiles(t *testing.T, root string, names ...string) {
	t.Helper()
	for _, name := range names {
		path := filepath.Join(root, name)
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, []byte("x"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
}

func TestCompletionTabLeavesASeparator(t *testing.T) {
	skills := completionSkillsSample()
	var inputs []string
	for _, spec := range CommandsIn(CommandContextChat) {
		for _, prefix := range []string{"/", "//", "hello //"} {
			inputs = append(inputs, prefix+strings.TrimPrefix(spec.Name, "/"))
		}
	}
	for _, skill := range skills {
		inputs = append(inputs, "/skill:"+skill.Name, "hello /skill:"+skill.Name)
	}
	for _, input := range inputs {
		completion, editor := completionOpenedWith(input, skills)
		if !completion.HandleKey(NamedKey(KeyTab, 0), editor) || editor.Text() != input+" " || editor.BeforeCursor() != editor.Text() {
			t.Fatal(input, editor.Text())
		}
	}
}

func TestCompletionSnapshotSkillRows(t *testing.T) {
	state := &ClientState{Skills: []SkillSpec{{Name: "bug-analysis", Description: "Triage", ModelInvocable: true}, {Name: "manual-only", Description: "Run by hand"}}}
	completion := &Completion{}
	completion.RefreshForState(completionEditor("hello /"), true, state)
	if completion.Trigger != TriggerSkill || !slices.Equal(completionLabels(completion), []string{"skill:bug-analysis", "skill:manual-only"}) {
		t.Fatal(completion.Trigger, completionLabels(completion))
	}
	state.Skills = nil
	for text, open := range map[string]bool{"/": true, "hello /": false} {
		completion := &Completion{}
		completion.RefreshForState(completionEditor(text), true, state)
		if completion.IsOpen() != open || slices.ContainsFunc(completion.Matches, func(item CompletionItem) bool { return item.IsSkill }) {
			t.Fatal(text, completion.IsOpen(), completionLabels(completion))
		}
	}
}

// A directory over the entry cap shows a partial list until a refresh.
func TestCompletionScanCaps(t *testing.T) {
	root := t.TempDir()
	for index := range 4098 {
		writeFiles(t, root, fmt.Sprintf("file-%05d.txt", index))
	}
	for _, text := range []string{"@file", "@" + root + "/file"} {
		editor := completionEditor(text)
		completion := &Completion{}
		completion.RefreshWithWorkspace(editor, true, nil, &root)
		if len(completion.Matches) != 256 || !completion.IsPartial() {
			t.Fatal(text, len(completion.Matches), completion.IsPartial())
		}
		rows := strings.Join(completionRenderRow(t, completion, 70, 10), "\n")
		if !strings.Contains(rows, "partial list") || !strings.Contains(rows, "Ctrl+R refresh") {
			t.Fatal(rows)
		}
	}
}

func TestCompletionAbsoluteRestrictions(t *testing.T) {
	root, outside := t.TempDir(), t.TempDir()
	writeFiles(t, outside, "secret.txt")
	writeFiles(t, root, "control\aname")
	for target, link := range map[string]string{outside: "link", filepath.Join(outside, "secret.txt"): "file-link"} {
		if err := os.Symlink(target, filepath.Join(root, link)); err != nil {
			t.Fatal(err)
		}
	}
	for _, text := range []string{"@" + root + "/", "@" + root + "/link/"} {
		completion, _ := completionOpenedHome(text, &root, nil)
		if len(completion.Matches) != 0 {
			t.Fatal(text, completionLabels(completion))
		}
	}
	for _, text := range []string{"@/../", "@//etc/", "@/" + strings.Repeat("x", 4097), "@/bad\a", "@../"} {
		completion, _ := completionOpenedHome(text, &root, nil)
		if completion.IsOpen() {
			t.Fatal("opened", text[:min(len(text), 20)])
		}
	}
}

// An empty, missing, or unreadable directory never keeps earlier matches.
func TestCompletionNeverReusesAnotherDirectory(t *testing.T) {
	root := t.TempDir()
	writeFiles(t, root, "visible.txt", "unreadable/hidden.txt")
	if err := os.Mkdir(filepath.Join(root, "empty"), 0o700); err != nil {
		t.Fatal(err)
	}
	unreadable := filepath.Join(root, "unreadable")
	if err := os.Chmod(unreadable, 0); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chmod(unreadable, 0o700) })
	completion := &Completion{}
	for _, directory := range []string{"empty", "missing", "unreadable"} {
		if directory == "unreadable" && os.Geteuid() == 0 {
			continue
		}
		completion.Refresh(completionEditor("@"+root+"/"), true, nil)
		if len(completion.Matches) == 0 {
			t.Fatal("no root matches")
		}
		completion.Refresh(completionEditor("@"+root+"/"+directory+"/"), true, nil)
		if len(completion.Matches) != 0 || !completion.IsOpen() {
			t.Fatal(directory, completionLabels(completion))
		}
	}
}

// A typed or pasted text mention stays literal, and file text is not sent.
func TestPastedTextMentionStaysLiteral(t *testing.T) {
	a, sender, workspace, _ := attachApp(t)
	writeFiles(t, workspace, "note.txt")
	text := "inspect @" + filepath.Join(workspace, "note.txt")
	paste(a, text)
	a.press(tcell.KeyEnter, 0)
	prompt := lastPrompt(t, sender)
	if prompt.Text != text || len(prompt.Attachments) != 0 {
		t.Fatal(prompt, a.editor.Text())
	}
}

func TestPastedImageLimits(t *testing.T) {
	a, _, workspace, _ := attachApp(t)
	for index := range 9 {
		path := filepath.Join(workspace, fmt.Sprintf("image-%d.png", index))
		writeImage(t, path, pngMagic+fmt.Sprint(index))
		paste(a, path)
	}
	if len(a.attachments) != 8 {
		t.Fatal("count limit", a.attachments)
	}
	a, _, workspace, _ = attachApp(t)
	big := filepath.Join(workspace, "big.png")
	writeImage(t, big, pngMagic)
	if err := os.Truncate(big, 8<<20+1); err != nil {
		t.Fatal(err)
	}
	paste(a, big)
	if len(a.attachments) != 0 {
		t.Fatal("size limit", a.attachments)
	}
}
