package tui

import (
	"math/rand/v2"
	"strings"
	"testing"

	"github.com/rivo/uniseg"
)

func TestGraphemeReaderMatchesUniseg(t *testing.T) {
	parts := []string{"a", "b", " ", "1", "~", "\t", "\r", "\n", "\x00", "\x7f", "é", "\u0301", "界", "ｱ",
		"👩", "\u200d", "💻", "\U0001F1E7", "\U0001F1F7", "\ufe0f", "#", "\u20e3", "\u0600", "क", "\u094d", "ष",
		"ㄱ", "ᅡ", "가", "\U0001F3FD", "\xff", "─"}
	random := rand.New(rand.NewPCG(1, 2))
	for range 20_000 {
		var text strings.Builder
		for range random.IntN(12) {
			text.WriteString(parts[random.IntN(len(parts))])
		}
		got, want := newGraphemes(text.String()), uniseg.NewGraphemes(text.String())
		for want.Next() {
			if !got.Next() || got.Str() != want.Str() || got.Width() != want.Width() {
				t.Fatalf("%q: %q %d, want %q %d", text.String(), got.Str(), got.Width(), want.Str(), want.Width())
			}
		}
		if got.Next() {
			t.Fatalf("%q: extra %q", text.String(), got.Str())
		}
	}
}
