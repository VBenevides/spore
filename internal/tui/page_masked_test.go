package tui

import (
	"encoding/json/jsontext"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness/secrets"
)

func TestMaskedPageStillDecodes(t *testing.T) {
	t.Setenv("PROBE_TOKEN", "qzx")
	snapshot, err := secrets.NewFilter(t.TempDir(), t.TempDir()).Refresh()
	if err != nil {
		t.Fatal(err)
	}
	full := strings.Repeat("qzx ", 6000)
	raw, err := snapshot.Display(jsontext.Value(`{"index":0,"offset":0,"text":"` + full + `","blocks":[{"kind":"tool","text":"` + full + `"}]}`))
	if err != nil {
		t.Fatal(err)
	}
	page, err := DecodePageChunk(raw)
	if err != nil || len(page.Text) <= len(full) || strings.Contains(page.Text, "qzx") {
		t.Fatal(len(page.Text), err)
	}
}
