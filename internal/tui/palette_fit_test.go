package tui

import (
	"testing"

	"github.com/gdamore/tcell/v2"
)

// The colors on screen must not change, so each match equals the tcell match.
func TestPaletteFitMatchesTcell(t *testing.T) {
	for _, size := range []int{8, 16, 256} {
		palette := make([]tcell.Color, size)
		for index := range palette {
			palette[index] = tcell.PaletteColor(index)
		}
		for red := int32(0); red < 256; red += 37 {
			for green := int32(0); green < 256; green += 41 {
				for blue := int32(0); blue < 256; blue += 43 {
					color := tcell.NewRGBColor(red, green, blue)
					if got, want := nearestPaletteColor(color, size), tcell.FindColor(color, palette); got != want {
						t.Fatalf("size %d color %06x: got %v want %v", size, color.Hex(), got, want)
					}
				}
			}
		}
	}
}

type colorScreen struct {
	tcell.Screen
	colors int
}

func (s colorScreen) Colors() int { return s.colors }

func TestCanvasFitsColorsToTheTerminal(t *testing.T) {
	rgb := tcell.StyleDefault.Foreground(tcell.NewRGBColor(16, 185, 129)).
		Background(tcell.NewRGBColor(12, 14, 18)).Bold(true)
	for _, test := range []struct {
		colors int
		fitted bool
	}{{256, true}, {1 << 24, false}, {0, false}} {
		simulation := tcell.NewSimulationScreen("UTF-8")
		if err := simulation.Init(); err != nil {
			t.Fatal(err)
		}
		canvas := Canvas{colorScreen{simulation, test.colors}}
		canvas.Line(Rect{0, 0, 4, 1}, "a", rgb)
		canvas.drawPatched(1, 0, 3, PlainViewLine("b", rgb))
		for x := range 2 {
			_, style, _ := simulation.Get(x, 0)
			foreground, background, attributes := style.Decompose()
			if foreground.IsRGB() == test.fitted || background.IsRGB() == test.fitted || attributes&tcell.AttrBold == 0 {
				t.Errorf("colors %d cell %d: foreground %v background %v attributes %v",
					test.colors, x, foreground, background, attributes)
			}
		}
		simulation.Fini()
	}
}
