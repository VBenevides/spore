package tui

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func TestColorModeAndNoColor(t *testing.T) {
	env := ThemeEnv{Term: "xterm-256color"}
	if colorMode(true, ThemeDark, env) != ColorANSI256 {
		t.Fatal("256color")
	}
	if colorMode(true, ThemeDark, ThemeEnv{Term: "xterm", ColorTerm: "truecolor"}) != ColorTrueColor {
		t.Fatal("truecolor")
	}
	if colorMode(true, ThemeDark, ThemeEnv{Term: "screen-direct"}) != ColorTrueColor {
		t.Fatal("direct")
	}
	if colorMode(true, ThemeDark, ThemeEnv{Term: "xterm"}) != ColorANSI16 {
		t.Fatal("ansi16")
	}
	for _, env := range []ThemeEnv{{Term: "xterm", NoColor: true}, {Term: "xterm"}} {
		choice := ThemeDark
		if !env.NoColor {
			choice = ThemeNone
		}
		if colorMode(true, choice, env) != ColorNone {
			t.Fatal("colorless", env, choice)
		}
	}
	if colorMode(false, ThemeDark, ThemeEnv{Term: "xterm"}) != ColorNone {
		t.Fatal("master switch")
	}
	if colorMode(true, ThemeASCII, ThemeEnv{Term: "xterm"}) != ColorNone {
		t.Fatal("ascii")
	}
}

func TestThemeNamesTokensAndSystemLight(t *testing.T) {
	names := []string{"dark", "light", "system", "none", "ascii", "custom"}
	for i, name := range names {
		parsed, ok := ParseTheme(" " + strings.ToUpper(name) + " ")
		if !ok || int(parsed) != i || parsed.String() != name {
			t.Fatal(name, parsed, ok)
		}
	}
	if _, ok := ParseTheme("auto"); !ok {
		t.Fatal("auto alias")
	}
	if _, ok := ParseTheme("other"); ok {
		t.Fatal("unknown theme accepted")
	}
	for _, name := range []string{"gray", "GREY", "surface-raised"} {
		if _, ok := ParseToken(name); !ok {
			t.Fatal(name)
		}
	}
	if _, ok := ParseToken("unknown"); ok {
		t.Fatal("unknown token accepted")
	}
	if !SystemIsLight("light", "0;0", false) || SystemIsLight("dark", "0;15", true) {
		t.Fatal("explicit theme precedence")
	}
	if !SystemIsLight("", "0;7", false) || !SystemIsLight("", "0;9", false) || !SystemIsLight("", "0;15", false) {
		t.Fatal("light backgrounds")
	}
	if SystemIsLight("", "0;8", false) || SystemIsLight("", "bad", false) || SystemIsLight("", "0;16", false) {
		t.Fatal("unknown background must stay dark")
	}
	if !SystemIsLight("", "", true) {
		t.Fatal("SPORE_LIGHT")
	}
}

func TestThemeColorModesAndHelpers(t *testing.T) {
	theme := NewTheme(ColorTrueColor, false)
	if got := theme.Color(TokenEmerald); got != tcell.NewRGBColor(34, 232, 121) {
		t.Fatal(got)
	}
	theme = theme.WithLight(true)
	if got := theme.Color(TokenEmerald); got != tcell.NewRGBColor(6, 128, 73) || got == tcell.ColorReset {
		t.Fatal("light", got)
	}
	theme = NewTheme(ColorANSI256, true)
	if got := theme.Color(TokenBg); got != tcell.PaletteColor(232) {
		t.Fatal("256", got)
	}
	theme = NewTheme(ColorANSI16, false)
	if theme.Color(TokenError) != tcell.ColorRed || theme.Color(TokenBlue) != tcell.ColorNavy {
		t.Fatal("ansi16", theme.Color(TokenError), theme.Color(TokenBlue))
	}
	theme = NewTheme(ColorNone, false)
	if theme.Color(TokenText) != tcell.ColorReset || theme.Marker() != "▸" || theme.Separator() != "─" {
		t.Fatal("none or glyphs")
	}
	ascii := NewTheme(ColorANSI16, true)
	if ascii.Marker() != ">" || ascii.Separator() != "-" {
		t.Fatal("ascii glyphs")
	}
	if ascii.Canvas() == tcell.StyleDefault || ascii.Selection() == tcell.StyleDefault || ascii.Accent() != ascii.Accent().Bold(true) {
		t.Fatal("styles")
	}
}

func TestPaletteOverridesAndCustomFileSafety(t *testing.T) {
	palette := Palette{Light: true}
	if palette.Overrides() != 0 || palette.Color(TokenCyan) != (RGB{0, 112, 140}) {
		t.Fatal("light default")
	}
	palette.Set(TokenCyan, RGB{1, 2, 3})
	if palette.Overrides() != 1 || palette.Color(TokenCyan) != (RGB{1, 2, 3}) {
		t.Fatal("override")
	}
	dir := t.TempDir()
	path := filepath.Join(dir, "theme.json")
	write := func(content string) {
		if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	write(`{"base":"light","tokens":{"cyan":"#010203","gray":"#fff"}}`)
	if _, ok := LoadCustomPalette(path); ok {
		t.Fatal("invalid hex accepted")
	}
	write(`{"base":"light","tokens":{"cyan":"#010203"}}`)
	loaded, ok := LoadCustomPalette(path)
	if !ok || !loaded.Light || loaded.Color(TokenCyan) != (RGB{1, 2, 3}) || loaded.Overrides() != 1 {
		t.Fatal(loaded, ok)
	}
	write(`{"base":"dark","unknown":true,"tokens":{}}`)
	if _, ok := LoadCustomPalette(path); ok {
		t.Fatal("unknown field accepted")
	}
	write(`{"tokens":{"unknown":"#010203"}}`)
	if _, ok := LoadCustomPalette(path); ok {
		t.Fatal("unknown token accepted")
	}
	write(`{"tokens":{"cyan":"#010203"}}`)
	link := filepath.Join(dir, "link.json")
	if err := os.Symlink(path, link); err != nil {
		t.Fatal(err)
	}
	if _, ok := LoadCustomPalette(link); ok {
		t.Fatal("symlink accepted")
	}
	write(`{"tokens":{"cyan":"` + strings.Repeat("#", MaxPaletteBytes) + `"}}`)
	if _, ok := LoadCustomPalette(path); ok {
		t.Fatal("oversized accepted")
	}
}

func TestThemeFromChoiceAndCurrent(t *testing.T) {
	env := ThemeEnv{Term: "dumb"}
	theme := ThemeFromChoice(true, ThemeLight, env)
	if theme.Mode != ColorANSI16 || !theme.ASCII || !theme.Light {
		t.Fatal("choice", theme)
	}
	theme = ThemeFromChoice(true, ThemeDark, ThemeEnv{Term: "xterm", SporeLight: true})
	if !theme.Light {
		t.Fatal("dark light hint")
	}
	theme = ThemeFromChoice(true, ThemeSystem, ThemeEnv{Term: "xterm", ColorFgBg: "0;15"})
	if !theme.Light {
		t.Fatal("system light")
	}
	theme = ThemeFromChoice(false, ThemeDark, ThemeEnv{Term: "xterm", SporeASCII: true})
	if theme.Mode != ColorNone || !theme.ASCII {
		t.Fatal("ascii hint")
	}
	dir := t.TempDir()
	t.Setenv("SPORE_STATE_DIR", dir)
	if err := os.WriteFile(filepath.Join(dir, CustomPaletteFile), []byte(`{"base":"light","tokens":{"pink":"#0a0b0c"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	custom := ThemeFromChoice(true, ThemeCustom, ThemeEnv{Term: "xterm"})
	if !custom.Light || custom.Palette.Color(TokenPink) != (RGB{10, 11, 12}) {
		t.Fatal("custom", custom)
	}
	saved := ThemeLight
	SetActiveTheme(&saved)
	defer SetActiveTheme(nil)
	t.Setenv("SPORE_THEME", "dark")
	if got := CurrentTheme(true); got.Light {
		t.Fatal("environment theme must win over saved theme")
	}
	t.Setenv("SPORE_THEME", "")
	if got := CurrentTheme(true); !got.Light {
		// An empty SPORE_THEME is present but not parseable; saved theme wins.
		t.Fatal("saved theme", got)
	}
}

func TestNearest256AndGeometry(t *testing.T) {
	if nearest256(0, 0, 0) != 16 || nearest256(255, 255, 255) != 231 || nearest256(8, 8, 8) != 232 {
		t.Fatal("nearest256", nearest256(0, 0, 0), nearest256(255, 255, 255), nearest256(8, 8, 8))
	}
	screen := Rect{0, 0, 100, 40}
	if ModalWidthOf(59) != 59 || ModalWidthOf(60) != 48 || ModalWidthOf(100) != 80 {
		t.Fatal("modal width")
	}
	modal := ContentModal(screen, 10)
	if modal.Width != 80 || modal.Height != 12 || modal.X != 10 || modal.Y != 14 {
		t.Fatal(modal)
	}
	short := ContentModal(screen, 1)
	if short.Height != 3 {
		t.Fatal("short modal", short)
	}
	panel := Panel(screen, 2)
	if panel.Height != 24 || panel.Width != 80 {
		t.Fatal("panel floor", panel)
	}
	below := PanelBelow(screen, 20, ModalReservedTop)
	if below.Y != 9 || below.Y+below.Height > 36 {
		t.Fatal("below reservation", below)
	}
	small := Rect{0, 0, 40, 12}
	clamped := PanelBelow(small, 5, ModalReservedTop)
	if clamped.Y != 2 || clamped.Height != 7 {
		t.Fatal("small panel stays centered", clamped)
	}
}
