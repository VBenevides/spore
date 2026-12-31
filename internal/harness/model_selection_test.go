package harness

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestModelSelectionAndUserCatalog(t *testing.T) {
	for _, kind := range []models.Kind{models.OpenAI, models.Anthropic, models.OpenCode, models.OpenCodeGo} {
		t.Setenv(kind.APIKeyVariable(), "")
		testutil.Check(t, os.Unsetenv(kind.APIKeyVariable()))
	}
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace = root
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "none"
	app, err := OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, app)

	if err := app.SelectModel("codex", "gpt-6.1-sol"); err != nil {
		t.Fatal(err)
	}
	if got := app.CurrentModelID(); got != "gpt-6.1-sol" {
		t.Fatalf("current model %q", got)
	}
	effort := "low"
	if err := app.SetThinking(&effort); err != nil {
		t.Fatal(err)
	}
	bad := "banana"
	if app.SetThinking(&bad) == nil {
		t.Fatal("accepted an unknown thinking level")
	}
	// The journal restores the pinned route and level.
	restored, err := sessionConfig(&config, app.session.Records())
	if err != nil {
		t.Fatal(err)
	}
	if restored.PinnedModel == nil || restored.ModelID() != "gpt-6.1-sol" ||
		restored.ReasoningEffort == nil || string(mustJSON(restored.ReasoningEffort)) != `"low"` {
		t.Fatalf("restored %v %v", restored.PinnedModel, restored.ReasoningEffort)
	}

	for _, invalid := range []string{"", "two words", "line\n"} {
		if app.AddModel("codex", invalid) == nil {
			t.Fatalf("added %q", invalid)
		}
	}
	for range 2 { // a repeated add is a no-op
		if err := app.AddModel("codex", "my-model"); err != nil {
			t.Fatal(err)
		}
	}
	path := filepath.Join(root, ".spore", "models.json")
	data, err := os.ReadFile(path)
	if err != nil || string(data) != `{"models":[{"model":"my-model","provider":"codex"}],"version":1}` {
		t.Fatalf("catalog %s %v", data, err)
	}
	live := app.Config()
	rows, err := ListModelRows(&live, app.CurrentModelID())
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for _, row := range rows {
		found = found || row["id"] == "my-model" && row["catalog"] == true
	}
	if !found || rows[0]["current"] != true {
		t.Fatalf("rows: found=%v first=%v", found, rows[0])
	}
	if err := app.RemoveModel("codex", "my-model"); err != nil {
		t.Fatal(err)
	}
	if app.RemoveModel("codex", "my-model") == nil {
		t.Fatal("removed an absent model")
	}

	// A catalog that others can read is refused, not repaired.
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if app.AddModel("codex", "other") == nil {
		t.Fatal("used a shared catalog")
	}
	if _, err := ListModelRows(&live, "gpt-6.1-sol"); err == nil {
		t.Fatal("listed a shared catalog")
	}
}
