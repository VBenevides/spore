package tui

import (
	"bytes"
	"path/filepath"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func pixels(key string, area Rect, width, height int, seed byte) NativeImage {
	return NativeImage{Key: key, Area: area, Width: width, Height: height, RGBA: bytes.Repeat([]byte{seed}, width*height*4)}
}

func TestKittyCompatible(t *testing.T) {
	for _, test := range []struct {
		term, program string
		tmux, kitty   bool
		want          bool
	}{
		{"xterm-kitty", "", false, false, true},
		{"xterm-ghostty", "", false, false, true},
		{"xterm-256color", "Ghostty", false, false, true},
		{"tmux-256color", "", true, true, true},
		{"tmux-256color", "ghostty", true, false, false},
		{"screen", "", false, true, false},
		{"dumb", "", false, true, false},
		{"xterm-256color", "", false, false, false},
	} {
		if got := kittyCompatible(test.term, test.program, test.tmux, test.kitty); got != test.want {
			t.Error(test, got)
		}
	}
}

func TestKittyPlacements(t *testing.T) {
	var out bytes.Buffer
	graphics := &kittyGraphics{out: &out}
	image := pixels("a", Rect{2, 3, 4, 2}, 40, 40, 1)
	show := func(images ...NativeImage) string {
		t.Helper()
		out.Reset()
		if err := graphics.show(images); err != nil {
			t.Fatal(err)
		}
		return out.String()
	}
	first := show(image)
	if !strings.Contains(first, "a=t,f=32,s=40,v=40,i=1397817344,q=2,m=1;") || !strings.Contains(first, "\x1b_Gq=2,m=0;") ||
		!strings.Contains(first, "\x1b7\x1b[4;3H\x1b_Ga=p,i=1397817344,p=1,c=4,r=2,C=1,q=2\x1b\\\x1b8") {
		t.Fatalf("%.200q", first)
	}
	if got := show(image, image); got != "" {
		t.Fatalf("rewritten: %q", got)
	}
	image.Area.Y = 5
	if got := show(image); strings.Contains(got, "a=t") || !strings.Contains(got, "a=d,d=i") || !strings.Contains(got, "a=p") {
		t.Fatalf("move: %q", got)
	}
	changed := pixels("a", image.Area, 40, 40, 2)
	if got := show(changed); !strings.Contains(got, "a=d,d=I") || !strings.Contains(got, "a=t") {
		t.Fatal("change kept the old pixels")
	}
	invalid := pixels("b", image.Area, 2, 2, 1)
	invalid.Width = 3
	if got := show(changed, invalid); got != "" {
		t.Fatalf("invalid image: %q", got)
	}
	if got := show(); !strings.Contains(got, "a=d,d=I") || len(graphics.placements) != 0 {
		t.Fatalf("removal: %q", got)
	}
	greeting := pixels(greetingImageKey, image.Area, 4, 4, 1)
	show(greeting)
	if got := show(); !strings.Contains(got, "a=d,d=i") || strings.Contains(got, "d=I") {
		t.Fatalf("greeting hide: %q", got)
	}
	if got := show(greeting); strings.Contains(got, "a=t") || !strings.Contains(got, "a=p") {
		t.Fatalf("greeting return: %q", got)
	}
	out.Reset()
	if graphics.clear() != nil || !strings.Contains(out.String(), "a=d,d=I") || len(graphics.placements) != 0 {
		t.Fatalf("clear: %q", out.String())
	}
	disabled := &kittyGraphics{out: failingWriter{}}
	if disabled.show([]NativeImage{image}) == nil {
		t.Fatal("write failure ignored")
	}
}

type failingWriter struct{}

func (failingWriter) Write([]byte) (int, error) { return 0, errRefused }

func TestKittyTmuxPlaceholders(t *testing.T) {
	a, _ := testApp(t)
	var out bytes.Buffer
	graphics := &kittyGraphics{out: &out, tmux: true, pid: 7}
	if err := graphics.show([]NativeImage{pixels("a", Rect{1, 1, 2, 2}, 2, 2, 1),
		pixels("wide", Rect{0, 0, 97, 1}, 1, 1, 1)}); err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(out.String(), "\x1bPtmux;\x1b\x1b_G") || !strings.Contains(out.String(), "U=1") ||
		len(graphics.placements) != 1 || graphics.placements[0].id>>24 != 0x54 {
		t.Fatalf("%q", out.String())
	}
	graphics.stamp(a.canvas)
	a.canvas.Screen.Show()
	symbol, style, _ := a.canvas.Screen.Get(2, 2)
	want := string([]rune{0x10eeee, diacritics[1], diacritics[1], diacritics[0x54]})
	if foreground, _, _ := style.Decompose(); symbol != want || foreground == tcell.ColorDefault {
		t.Fatalf("%q want %q", symbol, want)
	}
}

func TestNativeFrameImages(t *testing.T) {
	t.Setenv("NO_COLOR", "")
	a, _, workspace, _ := attachApp(t)
	a.canvas.Screen.(tcell.SimulationScreen).SetSize(100, 44)
	var out bytes.Buffer
	a.graphics = &kittyGraphics{out: &out}
	a.state.Images.native = true
	writePixels(t, filepath.Join(workspace, "a.png"), 64, 32)
	a.draw()
	if len(a.state.NativeImages) != 1 || a.state.NativeImages[0].Key != greetingImageKey {
		t.Fatal("no greeting image", a.state.NativeImages)
	}
	a.enter("/attach a.png")
	a.draw()
	a.draw()
	if len(a.state.NativeImages) == 0 || !strings.Contains(out.String(), "a=p") {
		t.Fatal(a.state.NativeImages, a.text())
	}
	a.press(tcell.KeyEnter, tcell.ModNone)
	a.draw()
	keys := map[string]bool{}
	for _, image := range a.state.NativeImages {
		keys[image.Key] = true
	}
	if !keys["a.png:320x160"] {
		t.Fatal(keys, a.text())
	}
	// A panel hides every image.
	out.Reset()
	a.enter("/help")
	a.draw()
	// The greeting scrolled away, so only its hidden pixels remain.
	if !strings.Contains(out.String(), "a=d,d=I") || len(a.graphics.placements) != 1 {
		t.Fatalf("%.200q", out.String())
	}
}
