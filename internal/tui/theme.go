package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync/atomic"

	"github.com/gdamore/tcell/v2"
)

// ColorMode is the terminal color capability selected for a theme.
type ColorMode int

const (
	ColorTrueColor ColorMode = iota
	ColorANSI256
	ColorANSI16
	ColorNone
)

// ThemeName selects a palette. Interface colors remain the master switch.
type ThemeName int

const (
	ThemeDark ThemeName = iota
	ThemeLight
	ThemeSystem
	ThemeNone
	ThemeASCII
	ThemeCustom
)

// ThemeChoice is the historical alias for a theme selection.
type ThemeChoice = ThemeName

var activeThemeSet atomic.Bool
var activeTheme atomic.Uint32

// SetActiveTheme publishes the saved Interface theme for compatibility entry
// points. An explicit SPORE_THEME environment value still wins in Theme.Current.
func SetActiveTheme(theme *ThemeName) {
	if theme == nil {
		activeThemeSet.Store(false)
		return
	}
	activeTheme.Store(uint32(*theme))
	activeThemeSet.Store(true)
}

func storedActiveTheme() *ThemeName {
	if !activeThemeSet.Load() {
		return nil
	}
	theme := ThemeName(activeTheme.Load())
	return &theme
}

func ParseTheme(value string) (ThemeName, bool) {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "dark":
		return ThemeDark, true
	case "light":
		return ThemeLight, true
	case "system", "auto":
		return ThemeSystem, true
	case "none":
		return ThemeNone, true
	case "ascii":
		return ThemeASCII, true
	case "custom":
		return ThemeCustom, true
	}
	return ThemeDark, false
}

func (t ThemeName) String() string {
	switch t {
	case ThemeLight:
		return "light"
	case ThemeSystem:
		return "system"
	case ThemeNone:
		return "none"
	case ThemeASCII:
		return "ascii"
	case ThemeCustom:
		return "custom"
	default:
		return "dark"
	}
}

func (t ThemeName) IsColorless() bool { return t == ThemeNone || t == ThemeASCII }

// Token is one semantic palette entry.
type Token int

const (
	TokenBg Token = iota
	TokenSurface
	TokenSurfaceRaised
	TokenBorder
	TokenDivider
	TokenText
	TokenTextBright
	TokenMuted
	TokenEmerald
	TokenMint
	TokenTeal
	TokenCyan
	TokenSelectedBg
	TokenWarning
	TokenError
	TokenDisabled
	TokenOrange
	TokenBlue
	TokenViolet
	TokenGrey
	TokenPink
	TokenUserBlock
	TokenAssistantBlock
	TokenToolBlock
	TokenSkillBlock
	TokenErrorBlock
	TokenThinkingBlock
	TokenTimerBlock
	tokenCount
)

func ParseToken(value string) (Token, bool) {
	switch strings.ToLower(strings.ReplaceAll(strings.TrimSpace(value), "-", "_")) {
	case "bg":
		return TokenBg, true
	case "surface":
		return TokenSurface, true
	case "surface_raised":
		return TokenSurfaceRaised, true
	case "border":
		return TokenBorder, true
	case "divider":
		return TokenDivider, true
	case "text":
		return TokenText, true
	case "text_bright":
		return TokenTextBright, true
	case "muted":
		return TokenMuted, true
	case "emerald":
		return TokenEmerald, true
	case "mint":
		return TokenMint, true
	case "teal":
		return TokenTeal, true
	case "cyan":
		return TokenCyan, true
	case "selected_bg":
		return TokenSelectedBg, true
	case "warning":
		return TokenWarning, true
	case "error":
		return TokenError, true
	case "disabled":
		return TokenDisabled, true
	case "orange":
		return TokenOrange, true
	case "blue":
		return TokenBlue, true
	case "violet":
		return TokenViolet, true
	case "grey", "gray":
		return TokenGrey, true
	case "pink":
		return TokenPink, true
	case "user_block":
		return TokenUserBlock, true
	case "assistant_block":
		return TokenAssistantBlock, true
	case "tool_block":
		return TokenToolBlock, true
	case "skill_block":
		return TokenSkillBlock, true
	case "error_block":
		return TokenErrorBlock, true
	case "thinking_block":
		return TokenThinkingBlock, true
	case "timer_block":
		return TokenTimerBlock, true
	}
	return TokenBg, false
}

var tokenNames = [...]string{"bg", "surface", "surface_raised", "border", "divider", "text", "text_bright", "muted", "emerald", "mint", "teal", "cyan", "selected_bg", "warning", "error", "disabled", "orange", "blue", "violet", "grey", "pink", "user_block", "assistant_block", "tool_block", "skill_block", "error_block", "thinking_block", "timer_block"}

func (t Token) String() string {
	if t >= 0 && int(t) < len(tokenNames) {
		return tokenNames[t]
	}
	return "bg"
}

type RGB struct{ R, G, B uint8 }

var darkRGB = [...]RGB{{6, 12, 16}, {11, 21, 27}, {17, 32, 39}, {40, 71, 77}, {34, 54, 63}, {220, 233, 232}, {230, 242, 241}, {115, 141, 149}, {34, 232, 121}, {28, 229, 164}, {0, 213, 190}, {39, 213, 238}, {18, 46, 41}, {240, 180, 90}, {239, 124, 121}, {81, 102, 107}, {255, 153, 64}, {86, 156, 214}, {197, 134, 192}, {140, 140, 140}, {255, 79, 163}, {58, 35, 20}, {19, 35, 56}, {8, 25, 20}, {47, 29, 58}, {56, 27, 27}, {36, 36, 36}, {47, 29, 58}}

var lightRGB = [...]RGB{{248, 250, 249}, {255, 255, 255}, {237, 242, 239}, {198, 210, 205}, {222, 230, 226}, {32, 44, 41}, {8, 20, 17}, {92, 108, 103}, {6, 128, 73}, {0, 137, 99}, {0, 128, 120}, {0, 112, 140}, {214, 240, 224}, {162, 104, 0}, {184, 46, 46}, {150, 162, 157}, {190, 90, 0}, {30, 100, 180}, {130, 80, 165}, {100, 100, 100}, {168, 0, 92}, {255, 239, 226}, {228, 240, 255}, {214, 238, 226}, {244, 232, 250}, {255, 232, 232}, {238, 238, 238}, {250, 235, 246}}

func (t Token) darkRGB() RGB {
	if t >= 0 && int(t) < len(darkRGB) {
		return darkRGB[t]
	}
	return darkRGB[0]
}

func (t Token) lightRGB() RGB {
	if t >= 0 && int(t) < len(lightRGB) {
		return lightRGB[t]
	}
	return lightRGB[0]
}

func (t Token) ansiColor() tcell.Color {
	switch t {
	case TokenBg, TokenSurface, TokenSurfaceRaised, TokenSelectedBg:
		return tcell.ColorBlack
	case TokenBorder, TokenDivider, TokenDisabled, TokenGrey:
		return tcell.ColorGray
	case TokenText, TokenMuted:
		return tcell.ColorSilver
	case TokenTextBright:
		return tcell.ColorWhite
	case TokenEmerald, TokenMint:
		return tcell.ColorLime
	case TokenTeal, TokenCyan:
		return tcell.ColorAqua
	case TokenWarning, TokenOrange:
		return tcell.ColorOlive
	case TokenError:
		return tcell.ColorRed
	case TokenBlue:
		return tcell.ColorNavy
	case TokenViolet, TokenPink:
		return tcell.ColorPurple
	}
	return tcell.ColorBlack
}

// Palette holds an optional light base and per-token RGB overrides.
type Palette struct {
	Light     bool
	overrides [tokenCount]*RGB
}

func (p Palette) Color(token Token) RGB {
	if token >= 0 && int(token) < len(p.overrides) && p.overrides[token] != nil {
		return *p.overrides[token]
	}
	if p.Light {
		return token.lightRGB()
	}
	return token.darkRGB()
}

func (p *Palette) Set(token Token, color RGB) {
	if token >= 0 && int(token) < len(p.overrides) {
		value := color
		p.overrides[token] = &value
	}
}

func (p Palette) Overrides() int {
	count := 0
	for _, value := range p.overrides {
		if value != nil {
			count++
		}
	}
	return count
}

const (
	MaxPaletteBytes   = 16 * 1024
	CustomPaletteFile = "theme.json"
)

// CustomPalettePath resolves the palette path with the shared state search.
func CustomPalettePath() string {
	if state := StateSearchFromEnvironment().Resolve(); state != "" {
		return filepath.Join(state, CustomPaletteFile)
	}
	return ""
}

func parseHex(value string) (RGB, bool) {
	value = strings.TrimSpace(value)
	hex := strings.TrimPrefix(value, "#")
	if len(hex) != 6 {
		return RGB{}, false
	}
	var out RGB
	var values [3]uint8
	for i := range 3 {
		var n uint16
		for _, c := range []byte(hex[i*2 : i*2+2]) {
			n <<= 4
			switch {
			case c >= '0' && c <= '9':
				n |= uint16(c - '0')
			case c >= 'a' && c <= 'f':
				n |= uint16(c-'a') + 10
			case c >= 'A' && c <= 'F':
				n |= uint16(c-'A') + 10
			default:
				return RGB{}, false
			}
		}
		values[i] = uint8(n)
	}
	out.R, out.G, out.B = values[0], values[1], values[2]
	return out, true
}

// LoadCustomPalette loads a bounded victim-free palette. Symlinks, unknown
// fields or tokens, invalid hex values and oversized files reject the whole.
func LoadCustomPalette(path string) (Palette, bool) {
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() || info.Size() > MaxPaletteBytes {
		return Palette{}, false
	}
	file, err := os.Open(path)
	if err != nil {
		return Palette{}, false
	}
	defer closeQuietly(file)
	bytesValue, err := io.ReadAll(io.LimitReader(file, MaxPaletteBytes+1))
	if err != nil || len(bytesValue) > MaxPaletteBytes {
		return Palette{}, false
	}
	var root map[string]jsontext.Value
	if json.Unmarshal(bytesValue, &root) != nil || root == nil {
		return Palette{}, false
	}
	for name := range root {
		if name != "base" && name != "tokens" {
			return Palette{}, false
		}
	}
	palette := Palette{}
	if raw, ok := root["base"]; ok {
		var base string
		if raw.Kind() != '"' || json.Unmarshal(raw, &base) != nil {
			return Palette{}, false
		}
		switch base {
		case "dark":
		case "light":
			palette.Light = true
		default:
			return Palette{}, false
		}
	}
	if raw, ok := root["tokens"]; ok {
		var tokens map[string]jsontext.Value
		if raw.Kind() != '{' || json.Unmarshal(raw, &tokens) != nil {
			return Palette{}, false
		}
		names := make([]string, 0, len(tokens))
		for name := range tokens {
			names = append(names, name)
		}
		sort.Strings(names)
		for _, name := range names {
			token, known := ParseToken(name)
			if !known {
				return Palette{}, false
			}
			var value string
			if tokens[name].Kind() != '"' || json.Unmarshal(tokens[name], &value) != nil {
				return Palette{}, false
			}
			color, valid := parseHex(value)
			if !valid {
				return Palette{}, false
			}
			palette.Set(token, color)
		}
	}
	return palette, true
}

// SystemIsLight makes the conservative system-theme decision from hints.
func SystemIsLight(sporeTheme, colorfgbg string, sporeLight bool) bool {
	if theme, ok := ParseTheme(sporeTheme); ok {
		if theme == ThemeLight {
			return true
		}
		if theme == ThemeDark {
			return false
		}
	}
	if sporeLight {
		return true
	}
	parts := strings.Split(colorfgbg, ";")
	background, err := strconv.ParseUint(strings.TrimSpace(parts[len(parts)-1]), 10, 16)
	return err == nil && (background == 7 || background >= 9 && background <= 15)
}

// ThemeEnv makes every environment input explicit for deterministic tests.
type ThemeEnv struct {
	Term       string
	ColorTerm  string
	NoColor    bool
	SporeASCII bool
	SporeLight bool
	ColorFgBg  string
	SporeTheme string
	HasTheme   bool
}

func ThemeEnvFromEnvironment() ThemeEnv {
	value, present := os.LookupEnv("SPORE_THEME")
	noColor, noColorSet := os.LookupEnv("NO_COLOR")
	return ThemeEnv{
		Term:       os.Getenv("TERM"),
		ColorTerm:  os.Getenv("COLORTERM"),
		NoColor:    noColorSet && noColor != "",
		SporeASCII: envExists("SPORE_ASCII"),
		SporeLight: envExists("SPORE_LIGHT"),
		ColorFgBg:  os.Getenv("COLORFGBG"),
		SporeTheme: value,
		HasTheme:   present,
	}
}

func envExists(name string) bool {
	_, ok := os.LookupEnv(name)
	return ok
}

func colorMode(colors bool, choice ThemeName, env ThemeEnv) ColorMode {
	if !colors || choice.IsColorless() || env.NoColor {
		return ColorNone
	}
	if env.ColorTerm == "truecolor" || env.ColorTerm == "24bit" || strings.Contains(env.Term, "direct") {
		return ColorTrueColor
	}
	if strings.Contains(env.Term, "256color") {
		return ColorANSI256
	}
	return ColorANSI16
}

// Theme is a resolved mode, palette and ASCII choice.
type Theme struct {
	Mode    ColorMode
	ASCII   bool
	Light   bool
	Palette Palette
}

func NewTheme(mode ColorMode, ascii bool) Theme {
	return Theme{Mode: mode, ASCII: ascii}
}

func (t Theme) WithLight(light bool) Theme {
	t.Light = light
	t.Palette.Light = light
	return t
}

func (t Theme) WithPalette(palette Palette) Theme {
	t.Light = palette.Light
	t.Palette = palette
	return t
}

// ThemeFromChoice resolves a selected theme with colors as master switch.
func ThemeFromChoice(colors bool, choice ThemeName, env ThemeEnv) Theme {
	mode := colorMode(colors, choice, env)
	ascii := choice == ThemeASCII || env.Term == "dumb" || env.SporeASCII
	palette := Palette{}
	if choice == ThemeCustom {
		if path := CustomPalettePath(); path != "" {
			if custom, ok := LoadCustomPalette(path); ok {
				palette = custom
			}
		}
	}
	var light bool
	switch choice {
	case ThemeLight:
		light = true
	case ThemeDark:
		light = env.SporeLight
	case ThemeSystem:
		light = SystemIsLight(env.SporeTheme, env.ColorFgBg, env.SporeLight)
	case ThemeCustom:
		light = palette.Light
	}
	palette.Light = light
	return Theme{Mode: mode, ASCII: ascii, Light: light, Palette: palette}
}

// CurrentTheme resolves the explicit environment choice, then the saved
// Interface theme, then the historical light hint.
func CurrentTheme(colors bool) Theme {
	env := ThemeEnvFromEnvironment()
	var choice ThemeName
	explicit := false
	if env.HasTheme {
		if parsed, ok := ParseTheme(env.SporeTheme); ok {
			choice, explicit = parsed, true
		}
	}
	if !explicit {
		if saved := storedActiveTheme(); saved != nil {
			choice = *saved
		} else if env.SporeLight {
			choice = ThemeLight
		} else {
			choice = ThemeDark
		}
	}
	return ThemeFromChoice(colors, choice, env)
}

func (t Theme) Color(token Token) tcell.Color {
	c := t.Palette.Color(token)
	switch t.Mode {
	case ColorNone:
		return tcell.ColorReset
	case ColorTrueColor:
		return tcell.NewRGBColor(int32(c.R), int32(c.G), int32(c.B))
	case ColorANSI256:
		return tcell.PaletteColor(int(nearest256(c.R, c.G, c.B)))
	default:
		return token.ansiColor()
	}
}

func (t Theme) Style(token Token) tcell.Style {
	return tcell.StyleDefault.Foreground(t.Color(token))
}

func (t Theme) Canvas() tcell.Style {
	return t.Style(TokenText).Background(t.Color(TokenBg))
}

func (t Theme) Surface() tcell.Style {
	return t.Style(TokenText).Background(t.Color(TokenSurface))
}

func (t Theme) Selected() tcell.Style {
	return t.Style(TokenEmerald).Background(t.Color(TokenSelectedBg)).Bold(true)
}

func (t Theme) Selection() tcell.Style {
	return t.Style(TokenTextBright).Background(t.Color(TokenBlue)).Bold(true)
}

func (t Theme) Title() tcell.Style { return t.Style(TokenTextBright).Bold(true) }

func (t Theme) Badge() tcell.Style {
	return t.Style(TokenMuted).Background(t.Color(TokenSurfaceRaised))
}

func (t Theme) Accent() tcell.Style { return t.Style(TokenEmerald).Bold(true) }

func (t Theme) Marker() string {
	if t.ASCII {
		return ">"
	}
	return "▸"
}

func (t Theme) Separator() string {
	if t.ASCII {
		return "-"
	}
	return "─"
}

// nearest256 returns the closest entry of the color cube and the gray ramp. The
// lower index wins a tie. The channels of the cube are independent, so each one
// is matched alone.
func nearest256(r, g, b uint8) uint8 {
	levels := [6]int32{0, 95, 135, 175, 215, 255}
	channels := [3]int32{int32(r), int32(g), int32(b)}
	cube, distance := 16, int32(0)
	for i, value := range channels {
		best := 0
		for level := 1; level < len(levels); level++ {
			if abs32(value-levels[level]) < abs32(value-levels[best]) {
				best = level
			}
		}
		cube += best * [3]int{36, 6, 1}[i]
		distance += (value - levels[best]) * (value - levels[best])
	}
	for index := 232; index <= 255; index++ {
		gray := int32(8 + 10*(index-232))
		x, y, z := channels[0]-gray, channels[1]-gray, channels[2]-gray
		if next := x*x + y*y + z*z; next < distance {
			cube, distance = index, next
		}
	}
	return uint8(cube)
}

func abs32(value int32) int32 {
	return max(value, -value)
}

const (
	MaxContentWidth  = 65535
	Gutter           = 1
	ModalWidth       = 96
	ModalReservedTop = 9
)

func ContentRect(screen Rect) Rect  { return screen }
func ComposerRect(screen Rect) Rect { return screen }
func ModalWidthOf(screen int) int {
	if screen < 60 {
		return screen
	}
	return max(1, min(screen, screen*80/100))
}

// ContentModal sizes a centered panel from rows, capped at 80% of the screen.
func ContentModal(screen Rect, contentRows int) Rect {
	width := ModalWidthOf(screen.Width)
	maxHeight := max(1, min(max(0, screen.Height), max(0, screen.Height)*80/100))
	rows := contentRows
	if rows < 0 {
		rows = 0
	}
	rows += 2
	height := max(1, min(screen.Height, min(rows, maxHeight)))
	return Rect{
		X:      screen.X + max(0, screen.Width-width)/2,
		Y:      screen.Y + max(0, screen.Height-height)/2,
		Width:  width,
		Height: height,
	}
}

// Panel has the legacy 60% height floor and an 80% cap.
func Panel(screen Rect, rows int) Rect {
	width := ModalWidthOf(screen.Width)
	maxHeight := max(1, min(max(0, screen.Height), max(0, screen.Height)*80/100))
	floor := max(0, screen.Height) * 60 / 100
	height := max(1, min(screen.Height, min(maxHeight, max(floor, rows))))
	return Rect{
		X:      screen.X + max(0, screen.Width-width)/2,
		Y:      screen.Y + max(0, screen.Height-height)/2,
		Width:  width,
		Height: height,
	}
}

func PanelBelow(screen Rect, rows, reservedTop int) Rect {
	return belowPanel(Panel(screen, rows), screen, reservedTop)
}

func ContentModalBelow(screen Rect, rows, reservedTop int) Rect {
	return belowPanel(ContentModal(screen, max(0, rows-2)), screen, reservedTop)
}

func belowPanel(rect, screen Rect, reservedTop int) Rect {
	top := min(screen.Y+max(0, reservedTop), screen.Y+max(0, screen.Height))
	bottom := screen.Y + max(0, screen.Height) - 4
	if rect.Y < top {
		available := max(0, bottom-top)
		if available >= 8 {
			rect.Y = top
			rect.Height = min(rect.Height, available)
		}
	}
	return rect
}
