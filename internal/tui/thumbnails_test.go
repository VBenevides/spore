package tui

import (
	"image"
	"image/color"
	"image/png"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
	"github.com/gdamore/tcell/v2"
)

// writePixels stores an image with a red top half and a blue bottom half.
func writePixels(t *testing.T, path string, width, height int) {
	t.Helper()
	picture := image.NewNRGBA(image.Rect(0, 0, width, height))
	for y := range height {
		for x := range width {
			fill := color.NRGBA{255, 0, 0, 255}
			if y >= height/2 {
				fill = color.NRGBA{0, 0, 255, 255}
			}
			picture.SetNRGBA(x, y, fill)
		}
	}
	file, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	if err := png.Encode(file, picture); err != nil {
		t.Fatal(err)
	}
}

func TestThumbnailRows(t *testing.T) {
	workspace := t.TempDir()
	writePixels(t, filepath.Join(workspace, "a.png"), 40, 20)
	writeImage(t, filepath.Join(workspace, "bad.png"), pngMagic)
	writePixels(t, filepath.Join(workspace, "tall.png"), 2, 400)
	var jobs []func() func()
	store := &imageStore{later: func(work func() func()) { jobs = append(jobs, work) }}
	place := imagePlace{workspace: workspace}
	lines := store.thumbnail(place, "a.png", 8, 10, tcell.NewRGBColor(0, 0, 0))
	if len(lines.lines) != 2 || ViewLineWidth(lines.lines[0]) != 8 || lines.lines[0][0].Text == "▀" {
		t.Fatal("pending box", lines)
	}
	store.thumbnail(place, "a.png", 8, 10, tcell.NewRGBColor(0, 0, 0))
	if len(jobs) != 1 {
		t.Fatal("decode queued again", len(jobs))
	}
	jobs[0]()()
	lines = store.thumbnail(place, "a.png", 8, 10, tcell.NewRGBColor(0, 0, 0))
	top, _, _ := lines.lines[0][0].Style.Decompose()
	_, bottom, _ := lines.lines[1][0].Style.Decompose()
	red, _, _ := top.RGB()
	_, _, blue := bottom.RGB()
	if lines.lines[0][0].Text != "▀" || red < 200 || blue < 200 || store.generation != 1 {
		t.Fatal(lines, red, blue, store.generation)
	}
	for _, label := range []string{"missing.png", "bad.png", "tall.png", "/etc/a.png", "../a.png", "a\x1b.png",
		"spore-session://s1/a.png", ""} {
		if got := store.thumbnail(place, label, 8, 10, tcell.ColorBlack); got != nil {
			t.Fatal(label, got)
		}
	}
}

func TestSessionImageLabels(t *testing.T) {
	place := imagePlace{session: "/state/sessions/s1/images"}
	for label, want := range map[string]string{
		"spore-session://s1/a.png":   "/state/sessions/s1/images/a.png",
		"spore-session://s2/a.png":   "",
		"spore-session://s1/.a.png":  "",
		"spore-session://s1/../a":    "",
		"spore-session://s1/d/a.png": "",
	} {
		if got, _ := resolveImage(place, label); got != want {
			t.Error(label, got)
		}
	}
}

func TestAttachmentPreviewAndTranscript(t *testing.T) {
	t.Setenv("NO_COLOR", "")
	testutil.Check(t, os.Unsetenv("NO_COLOR"))
	a, sender, workspace, _ := attachApp(t)
	// The greeting art has no run of this length.
	row := strings.Repeat("▀", 40)
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(80, 44)
	writePixels(t, filepath.Join(workspace, "a.png"), 64, 32)
	a.enter("/attach a.png")
	a.draw()
	if !strings.Contains(a.text(), row) || !strings.Contains(a.text(), "[Image 1] a.png · 1 pending") {
		t.Fatal(a.text())
	}
	a.press(tcell.KeyEnter, tcell.ModNone)
	lastPrompt(t, sender)
	a.draw()
	if !strings.Contains(a.text(), row) || strings.Contains(a.text(), "1 pending") {
		t.Fatal(a.text())
	}
	// Without color there is only the caption.
	t.Setenv("NO_COLOR", "1")
	a.draw()
	if strings.Contains(a.text(), row) || !strings.Contains(a.text(), "[Image 1] a.png") {
		t.Fatal(a.text())
	}
}
