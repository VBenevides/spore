package tui

import (
	"bytes"
	"context"
	"errors"
	"image"
	"image/png"
	"math/rand/v2"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"encoding/json/jsontext"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const pngMagic = "\x89PNG\r\n\x1a\n"

func attachApp(t *testing.T) (*app, *recordingSender, string, string) {
	t.Helper()
	a, sender := readyApp(t)
	workspace, state := t.TempDir(), t.TempDir()
	a.state.Snapshot["workspace"] = jsontext.Value(`"` + workspace + `"`)
	a.state.Snapshot["state_dir"] = jsontext.Value(`"` + state + `"`)
	return a, sender, workspace, state
}

func writeImage(t *testing.T, path, data string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(data), 0o600); err != nil {
		t.Fatal(err)
	}
}

func paste(a *app, text string) {
	a.event(tcell.NewEventPaste(true))
	a.typeText(text)
	a.event(tcell.NewEventPaste(false))
}

func lastPrompt(t *testing.T, sender *recordingSender) protocol.PromptCommand {
	t.Helper()
	prompt, ok := sender.last().(protocol.PromptCommand)
	if !ok {
		t.Fatal(sender.commands)
	}
	return prompt
}

func TestAttachCommandAndPrompt(t *testing.T) {
	a, sender, _, _ := attachApp(t)
	a.enter("/attach a.png")
	if a.editor.Text() != "[Image 1] " || len(a.attachments) != 1 || len(sender.commands) != 0 {
		t.Fatal(a.editor.Text(), a.attachments, sender.commands)
	}
	a.typeText("look")
	a.press(tcell.KeyEnter, tcell.ModNone)
	if got := lastPrompt(t, sender); strings.Join(got.Attachments, ",") != "a.png" || len(a.attachments) != 0 {
		t.Fatal(got, a.attachments)
	}
	// A refused prompt returns its images.
	a.respond(t, sender, `"error":"no"`)
	if a.editor.Text() != "[Image 1] look" || len(a.attachments) != 1 {
		t.Fatal(a.editor.Text(), a.attachments)
	}
	// A deleted marker detaches the image.
	a.press(tcell.KeyHome, tcell.ModNone)
	a.press(tcell.KeyDelete, tcell.ModNone)
	if len(a.attachments) != 0 {
		t.Fatal(a.attachments)
	}
}

func TestAttachLimitsAndClear(t *testing.T) {
	a, _, _, _ := attachApp(t)
	for _, name := range []string{"1", "2", "3", "4", "5", "6", "7", "8"} {
		if err := a.attach(name + ".png"); err != nil {
			t.Fatal(err)
		}
	}
	if err := a.attach("1.png"); err != nil || len(a.attachments) != 8 {
		t.Fatal(err, a.attachments)
	}
	if a.attach("9.png") == nil || a.attach(strings.Repeat("a", 513)) == nil || a.attach("a\nb") == nil {
		t.Fatal("limit accepted")
	}
	if err := a.attach(""); err != nil || len(a.attachments) != 0 {
		t.Fatal(err, a.attachments)
	}
}

func TestPastedImagePaths(t *testing.T) {
	a, _, workspace, state := attachApp(t)
	writeImage(t, filepath.Join(workspace, "in.png"), pngMagic)
	paste(a, "@"+filepath.Join(workspace, "in.png"))
	if strings.Join(a.attachments, ",") != "in.png" || a.editor.Text() != "[Image 1] " {
		t.Fatal(a.attachments, a.editor.Text())
	}
	outside := filepath.Join(t.TempDir(), "out.PNG")
	writeImage(t, outside, pngMagic+"x")
	paste(a, `file://`+outside)
	if len(a.attachments) != 2 || !strings.HasPrefix(a.attachments[1], "spore-session://") {
		t.Fatal(a.attachments, a.state.Notes)
	}
	_, name, _ := strings.Cut(strings.TrimPrefix(a.attachments[1], "spore-session://"), "/")
	saved := filepath.Join(state, "sessions", a.state.Session(), "images", name)
	info, err := os.Stat(saved)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info, err)
	}
	// The same bytes reuse the file and the attachment.
	paste(a, outside)
	if len(a.attachments) != 2 {
		t.Fatal(a.attachments)
	}
	before := a.editor.Text()
	writeImage(t, filepath.Join(workspace, "bad.png"), "text")
	writeImage(t, filepath.Join(workspace, "old.gif"), "GIF89a")
	for _, name := range []string{"bad.png", "old.gif"} {
		paste(a, filepath.Join(workspace, name))
	}
	if a.editor.Text() != before || len(a.attachments) != 2 {
		t.Fatal(a.editor.Text(), a.attachments)
	}
	for _, text := range []string{"missing.png", "notes.txt"} {
		paste(a, text)
		if !strings.HasSuffix(a.editor.Text(), text) {
			t.Fatal("ordinary text was not inserted", a.editor.Text())
		}
	}
}

func TestClipboardPaste(t *testing.T) {
	a, _, workspace, _ := attachApp(t)
	image, text := []byte(pngMagic), []byte("from clipboard\n")
	a.read = func(_ context.Context, _ int, name string, args ...string) ([]byte, error) {
		data := text
		if strings.Contains(strings.Join(args, " "), "image/") || name == "pngpaste" {
			data = image
		}
		if data == nil {
			return nil, errors.New("empty")
		}
		return data, nil
	}
	a.press(tcell.KeyCtrlV, tcell.ModCtrl)
	if len(a.attachments) != 1 || a.editor.Text() != "[Image 1] " {
		t.Fatal(a.attachments, a.editor.Text(), a.state.Notes)
	}
	image = nil
	a.press(tcell.KeyCtrlV, tcell.ModCtrl)
	if a.editor.Text() != "[Image 1] from clipboard" {
		t.Fatal(a.editor.Text())
	}
	// Without a session the image goes below the workspace.
	delete(a.state.Snapshot, "state_dir")
	image = []byte(pngMagic + "y")
	a.press(tcell.KeyCtrlV, tcell.ModCtrl)
	if len(a.attachments) != 2 || !strings.HasPrefix(a.attachments[1], ".spore/attachments/pasted-") {
		t.Fatal(a.attachments, a.state.Notes)
	}
	if _, err := os.Stat(filepath.Join(workspace, a.attachments[1])); err != nil {
		t.Fatal(err)
	}
	image, text = nil, nil
	a.press(tcell.KeyCtrlV, tcell.ModCtrl)
	if !strings.Contains(strings.Join(a.state.Notes, "\n"), "Nothing in the clipboard.") {
		t.Fatal(a.state.Notes)
	}
}

func TestLateClipboardResultIsDropped(t *testing.T) {
	a, _, _, _ := attachApp(t)
	a.posted = make(chan func(), 1)
	a.read = func(context.Context, int, string, ...string) ([]byte, error) { return []byte("late"), nil }
	a.editor.Insert('a')
	if !a.pasteClipboard() {
		t.Fatal("not accepted")
	}
	a.editor.Insert('b')
	(<-a.posted)()
	if a.editor.Text() != "ab" || a.pasting {
		t.Fatal(a.editor.Text())
	}
}

func TestQueuedPromptKeepsImages(t *testing.T) {
	a, sender, _, _ := attachApp(t)
	a.state.Busy, a.queueMode = true, true
	a.enter("/attach a.png")
	a.typeText("next")
	a.press(tcell.KeyEnter, tcell.ModNone)
	if len(a.state.Queued) != 1 || len(a.state.Queued[0].Attachments) != 1 || len(a.attachments) != 0 {
		t.Fatal(a.state.Queued, a.attachments)
	}
	a.press(tcell.KeyUp, tcell.ModAlt)
	if a.editor.Text() != "[Image 1] next" || len(a.attachments) != 1 || len(sender.commands) != 0 {
		t.Fatal(a.editor.Text(), a.attachments, sender.commands)
	}
}

func TestPrepareImage(t *testing.T) {
	for _, test := range [][5]int{{4200, 3000, 2048, 2048, 1462}, {1200, 4097, 2048, 599, 2048}, {4200, 4200, 2048, 2048, 2048}} {
		if w, h := scaledDimensions(test[0], test[1], test[2]); w != test[3] || h != test[4] {
			t.Fatal(test, w, h)
		}
	}
	noise := image.NewRGBA(image.Rect(0, 0, 2400, 1200))
	random := rand.NewChaCha8([32]byte{})
	_, _ = random.Read(noise.Pix)
	var large bytes.Buffer
	if err := png.Encode(&large, noise); err != nil || large.Len() <= maxImageBytes {
		t.Fatal(err, large.Len())
	}
	data, extension, err := prepareImage(large.Bytes(), "png")
	if err != nil || len(data) > maxImageBytes || imageExtension(data) != extension {
		t.Fatal(err, len(data), extension)
	}
	if _, _, err := prepareImage(append([]byte(pngMagic), make([]byte, maxImageBytes)...), "png"); err == nil {
		t.Fatal("broken image accepted")
	}
}
