package harness

import (
	"compress/gzip"
	"encoding/json/v2"
	"io"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// The fixtures contain output of the Rust baseline pruning implementation.
// Regenerate with .agent-work/todo-solver/oracle-context/fixtures.py.
func TestPruningRustFixtures(t *testing.T) {
	file, err := os.Open("testdata/pruning.json.gz")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	reader, err := gzip.NewReader(file)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, reader)
	var fixtures []struct {
		Policy   PrunePolicy      `json:"policy"`
		Messages []models.Message `json:"messages"`
		Expected struct {
			Messages []models.Message `json:"messages"`
			Saved    int              `json:"saved"`
		} `json:"expected"`
	}
	data, err := io.ReadAll(io.LimitReader(reader, 16<<20))
	if err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(data, &fixtures); err != nil {
		t.Fatal(err)
	}
	if len(fixtures) != 32 {
		t.Fatal("incomplete pruning fixture set")
	}
	for i, fixture := range fixtures {
		saved := PruneShared(fixture.Messages, fixture.Policy)
		if saved != fixture.Expected.Saved || !jsonEqual(mustJSON(fixture.Messages), mustJSON(fixture.Expected.Messages)) {
			t.Errorf("fixture %d differs, saved %d want %d", i, saved, fixture.Expected.Saved)
		}
	}
}
