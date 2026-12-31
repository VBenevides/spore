package tui

import (
	"math"
	"sync"

	"github.com/gdamore/tcell/v2"
	"github.com/lucasb-eyer/go-colorful"
)

// A terminal with a palette shows the nearest entry to an RGB color. tcell
// converts the whole palette again for each new color, which delays the first
// frame of a logo or a picture. These tables convert the palette once. The
// match is the same as tcell.FindColor.

type labColor struct{ l, a, b float64 }

func toLab(color tcell.Color) labColor {
	red, green, blue := color.RGB()
	l, a, b := colorful.Color{
		R: float64(red) / 255.0,
		G: float64(green) / 255.0,
		B: float64(blue) / 255.0,
	}.Lab()
	return labColor{l, a, b}
}

var paletteLab = sync.OnceValue(func() *[256]labColor {
	var palette [256]labColor
	for index := range palette {
		palette[index] = toLab(tcell.PaletteColor(index))
	}
	return &palette
})

type paletteKey struct {
	color tcell.Color
	size  int
}

// paletteMatches holds one entry for each color that was drawn, as tcell does.
var paletteMatches sync.Map

func nearestPaletteColor(color tcell.Color, size int) tcell.Color {
	key := paletteKey{color, size}
	if match, ok := paletteMatches.Load(key); ok {
		return match.(tcell.Color)
	}
	wanted := toLab(color)
	best, distance := 0, math.Inf(1)
	for index, entry := range paletteLab()[:size] {
		l, a, b := wanted.l-entry.l, wanted.a-entry.a, wanted.b-entry.b
		if next := math.Sqrt(l*l + a*a + b*b); next < distance {
			best, distance = index, next
		}
	}
	match := tcell.PaletteColor(best)
	paletteMatches.Store(key, match)
	return match
}

// fit replaces RGB colors when the terminal cannot show them.
func (c Canvas) fit(style tcell.Style) tcell.Style {
	foreground, background, _ := style.Decompose()
	if !foreground.IsRGB() && !background.IsRGB() {
		return style
	}
	// A true color terminal shows the color. A terminal without colors
	// reports zero.
	size := c.Screen.Colors()
	if size <= 0 || size > 256 {
		return style
	}
	if foreground.IsRGB() {
		style = style.Foreground(nearestPaletteColor(foreground, size))
	}
	if background.IsRGB() {
		style = style.Background(nearestPaletteColor(background, size))
	}
	return style
}
