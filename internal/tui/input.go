package tui

// KeyCode mirrors terminal key names without binding the UI model to a
// specific terminal library. The event loop maps its library keys into these
// values before calling pure interaction code.
type KeyCode uint8

const (
	KeyNone KeyCode = iota
	KeyChar
	KeyBackspace
	KeyBackTab
	KeyDelete
	KeyDown
	KeyEnd
	KeyEnter
	KeyEsc
	KeyHome
	KeyLeft
	KeyPageDown
	KeyPageUp
	KeyRight
	KeyTab
	KeyUp
)

type KeyModifier uint8

const (
	KeyModShift KeyModifier = 1 << iota
	KeyModCtrl
	KeyModAlt
	KeyModMeta
	KeyModSuper
	KeyModHyper
)

type KeyKind uint8

const (
	KeyPress KeyKind = iota
	KeyRepeat
	KeyRelease
)

// Key is one normalized keyboard event. Rune is used only with KeyChar.
type Key struct {
	Code  KeyCode
	Rune  rune
	Mods  KeyModifier
	Kind  KeyKind
	Shift bool
}

func CharKey(r rune, mods KeyModifier) Key {
	key := Key{Code: KeyChar, Rune: r, Mods: mods}
	if r >= 'A' && r <= 'Z' {
		key.Shift = true
	}
	return key
}

func NamedKey(code KeyCode, mods KeyModifier) Key {
	return Key{Code: code, Mods: mods}
}

func (k Key) Ctrl() bool { return k.Mods&KeyModCtrl != 0 }
func (k Key) Alt() bool  { return k.Mods&KeyModAlt != 0 }
func (k Key) IsChar(r rune) bool {
	return k.Code == KeyChar && k.Rune == r
}

// MouseKind mirrors pointer event categories.
type MouseKind uint8

const (
	MouseDown MouseKind = iota
	MouseDrag
	MouseMoved
	MouseUp
	MouseScrollUp
	MouseScrollDown
)

type MouseButton uint8

const (
	MouseNone MouseButton = iota
	MouseLeft
)

type Mouse struct {
	Kind   MouseKind
	Button MouseButton
	Column int
	Row    int
	Mods   KeyModifier
}
