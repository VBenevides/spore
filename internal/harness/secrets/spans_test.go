package secrets

import (
	"encoding/json/jsontext"
	"math/rand/v2"
	"slices"
	"strings"
	"testing"
)

// naiveFind is find without the first-byte filters.
func naiveFind(set []string, text string) []span {
	longest := func(at string) int {
		n := 0
		for _, pattern := range set {
			if len(pattern) > n && strings.HasPrefix(at, pattern) {
				n = len(pattern)
			}
		}
		return n
	}
	var spans []span
	for i := 0; i < len(text); {
		n := longest(text[i:])
		if n == 0 {
			i++
			continue
		}
		end := i + n
		for j := i + 1; j < end; j++ {
			end = max(end, j+longest(text[j:]))
		}
		spans = append(spans, span{i, end})
		i = end
	}
	return spans
}

// The shortcuts must find exactly what a plain search of each text form finds.
func TestSpansMatchAPlainSearch(t *testing.T) {
	random := rand.New(rand.NewPCG(1, 2))
	pieces := []string{"a", "b", "hunter2", "c2VjcmV0", "c2Vj", "cmV0", "\n", "\r", `\n`, `\r`, `\`, "%", "%41", "%4", "%zz", "%C3%a9", " ", "secret", "é"}
	for round := range 3000 {
		values := map[string]bool{"hunter2hunter2": true, "secret": true}
		if round%2 == 0 {
			values["a"], values["b c"] = true, true
		}
		snapshot, err := compile(values)
		if err != nil {
			t.Fatal(err)
		}
		var builder strings.Builder
		for range random.IntN(40) {
			builder.WriteString(pieces[random.IntN(len(pieces))])
		}
		text := builder.String()
		all, encoded := snapshot.matchers.all.sorted, snapshot.matchers.base64.sorted
		want := naiveFind(all, text)
		for _, form := range []struct {
			set []string
			d   decoder
		}{{all, percentDecoded}, {encoded, unwrapped}} {
			decoded, source := decode(text, form.d)
			if decoded == text {
				continue
			}
			for _, found := range naiveFind(form.set, decoded) {
				want = append(want, span{source[found.start].start, source[found.end-1].end})
			}
		}
		got := snapshot.spans(text)
		order := func(a, b span) int { return (a.start-b.start)*1_000_000 + a.end - b.end }
		slices.SortFunc(got, order)
		slices.SortFunc(want, order)
		if !slices.Equal(slices.Compact(got), slices.Compact(want)) {
			t.Fatalf("%q: got %v want %v", text, got, want)
		}
		if decoded, _ := decode(text, percentDecoded); percentText(text) != decoded {
			t.Fatalf("%q: percent %q want %q", text, percentText(text), decoded)
		}
		if text != "" {
			if decoded, _ := decode(text, unwrapped); joined(text) != decoded {
				t.Fatalf("%q: joined %q want %q", text, joined(text), decoded)
			}
		}
	}
}

func TestRememberedTextFollowsTheValues(t *testing.T) {
	text := strings.Repeat("plain output\n", 40) + "later-value-123"
	value := jsontext.Value(`{"command":"` + strings.Repeat("x", 300) + ` later-value-123"}`)
	before, err := compile(map[string]bool{"first-value-123": true})
	if err != nil {
		t.Fatal(err)
	}
	for range 2 {
		if before.Redact(text) != text || before.holdsSecret(value) {
			t.Fatal("text without a secret changed")
		}
	}
	after, err := compile(map[string]bool{"first-value-123": true, "later-value-123": true})
	if err != nil {
		t.Fatal(err)
	}
	if got := after.Redact(text); strings.Contains(got, "later-value-123") {
		t.Fatal("a new secret stayed visible")
	}
	if !after.holdsSecret(value) {
		t.Fatal("a new secret in JSON was missed")
	}
}

func BenchmarkRedactHistory(b *testing.B) {
	snapshot, err := compile(map[string]bool{"sk-bench-0123456789abcdef": true})
	if err != nil {
		b.Fatal(err)
	}
	text := strings.Repeat("export const value = compute(state, 1); // session line\n", 2500)
	b.SetBytes(int64(len(text)))
	b.Run("first", func(b *testing.B) {
		b.ReportAllocs()
		for b.Loop() {
			snapshot.spans(text)
		}
	})
	b.Run("again", func(b *testing.B) {
		b.ReportAllocs()
		for b.Loop() {
			snapshot.Redact(text)
		}
	})
}
