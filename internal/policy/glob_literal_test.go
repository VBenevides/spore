package policy

import (
	"math/rand/v2"
	"strings"
	"testing"
)

// The literal test must reject only text that the regexp rejects.
func TestGlobLiteralsKeepEveryMatch(t *testing.T) {
	patternParts := []string{"a", "b", "/", ".", "é", "*", "**", "?", "[ab]", "[!a]", "{a,b}", "{,}", "{a/,}",
		`\*`, `\`, "[", "]", "{", "}", ",", "**/", "/**", "~"}
	textParts := []string{"a", "b", "/", ".", "é", "\xc3", "\xa9", "*", "[", "]", "{", "}", ",", "~", "\n", "x"}
	random := rand.New(rand.NewPCG(3, 4))
	join := func(parts []string) string {
		var out strings.Builder
		for range random.IntN(7) {
			out.WriteString(parts[random.IntN(len(parts))])
		}
		return out.String()
	}
	matched := 0
	for range 40_000 {
		pattern := join(patternParts)
		compiled, err := buildGlob(pattern, random.IntN(2) == 0, random.IntN(2) == 0)
		if err != nil {
			continue
		}
		plain := &glob{re: compiled.re}
		for range 20 {
			text := join(textParts)
			// A text made from the pattern matches far more often.
			if random.IntN(2) == 0 {
				text = strings.NewReplacer("**", "a/b", "*", "b", "?", "a", "[ab]", "b", "{a,b}", "a", `\`, "").Replace(pattern)
			}
			want := plain.match(text)
			if want {
				matched++
			}
			if got := compiled.match(text); got != want {
				t.Fatalf("pattern %q text %q: %v, want %v (%+v)", pattern, text, got, want, compiled)
			}
		}
	}
	if matched < 1000 {
		t.Fatal("too few matches to compare", matched)
	}
}
