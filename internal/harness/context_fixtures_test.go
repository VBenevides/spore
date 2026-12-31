package harness

import (
	"compress/gzip"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestRegularCompactionRustFixtures(t *testing.T) {
	file, err := os.Open("testdata/compaction.json.gz")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	reader, err := gzip.NewReader(file)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reader)
	data, err := io.ReadAll(io.LimitReader(reader, 32<<20))
	if err != nil {
		t.Fatal(err)
	}
	var fixtures []struct {
		Input struct {
			Request       models.Request `json:"request"`
			Steps         []models.Step  `json:"steps"`
			Keep          int            `json:"keep"`
			After         int            `json:"after"`
			SummaryTokens int            `json:"summary_tokens"`
			Manual        bool           `json:"manual"`
			Recover       bool           `json:"recover"`
			Full          bool           `json:"full"`
			Cancelled     bool           `json:"cancelled"`
			Carried       *string        `json:"carried"`
		} `json:"input"`
		Expected jsontext.Value `json:"expected"`
	}
	if err := json.Unmarshal(data, &fixtures); err != nil {
		t.Fatal(err)
	}
	if len(fixtures) != 32 {
		t.Fatal("incomplete compaction fixtures")
	}
	for index, fixture := range fixtures {
		input := fixture.Input
		provider := models.NewScripted(input.Steps)
		manager := NewContextManager(provider).WithCompactKeepRecentTokens(input.Keep).WithCompactAfterTokens(input.After).WithCompactSummaryTokens(input.SummaryTokens)
		if input.Manual {
			manager.CompactNext()
		}
		if input.Full {
			manager.UseFullContextOnce()
		}
		if input.Carried != nil {
			manager.SetCarriedSummary(*input.Carried)
		}
		original := string(mustJSON(input.Request))
		ctx, cancel := context.WithCancel(context.Background())
		if input.Cancelled {
			cancel()
		}
		var result *models.Request
		var usage []models.Usage
		var err error
		if input.Recover {
			result, usage, err = manager.Recover(ctx, input.Request, nil, nil)
		} else {
			var prepared models.Request
			prepared, usage, err = manager.Prepare(ctx, input.Request, nil, nil)
			if err == nil {
				result = &prepared
			}
		}
		cancel()
		var failure any
		if err != nil {
			failure = err.Error()
		}
		got := mustJSON(map[string]any{"request": result, "error": failure, "usage": usage, "requests": provider.Requests(), "carried": manager.CarriedSummary()})
		if !jsonEqual(got, fixture.Expected) {
			t.Errorf("Rust compaction fixture %d differs", index)
		}
		if string(mustJSON(input.Request)) != original {
			t.Errorf("fixture %d mutated source history", index)
		}
	}
}
