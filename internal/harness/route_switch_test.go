package harness

import (
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestQuotaEndingSwitchesRoute(t *testing.T) {
	t.Setenv(models.OpenAI.APIKeyVariable(), "sk-test-route")
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(root, "state"), "none"
	kind, model := models.OpenAI, "gpt-5.1"
	config.Provider, config.Model = &kind, &model
	config.DefaultModels = &DefaultModels{
		Primary:   &DefaultModel{Provider: kind, Model: model},
		Secondary: &DefaultModel{Provider: kind, Model: "gpt-5.1-mini"},
	}
	app, err := OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, app)
	quota := &models.Error{Kind: models.Quota}
	if got := app.quotaEnding(quota); !strings.Contains(got, "Switched to openai/gpt-5.1-mini") {
		t.Fatal(got)
	}
	if got := app.quotaEnding(quota); !strings.HasSuffix(got, "No other listed model has quota.") {
		t.Fatal(got)
	}
	// The primary has credentials, so the next turn returns to it.
	if got := app.PrepareRoute(); len(got) != 1 || !strings.Contains(got[0], "switched from secondary to primary") {
		t.Fatal(got)
	}
	if err := app.SelectModel(string(kind), model); err != nil {
		t.Fatal(err)
	}
	if got := app.quotaEnding(quota); !strings.Contains(got, "remains pinned") {
		t.Fatal(got)
	}
}
