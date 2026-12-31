package server

import (
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
)

// maintenanceWriter fails after a controlled number of complete writes.
type maintenanceWriter struct{ remaining int }

func (w *maintenanceWriter) Write(data []byte) (int, error) {
	if w.remaining == 0 {
		return 0, io.ErrClosedPipe
	}
	w.remaining--
	return len(data), nil
}

func maintenanceConfig(t *testing.T) harness.Config {
	t.Helper()
	config := harness.DefaultConfig()
	config.Workspace, config.StateDir = t.TempDir(), filepath.Join(t.TempDir(), "state")
	return config
}

func TestMaintenanceKeyReportsWriterFailure(t *testing.T) {
	for _, allowed := range []int{0, 1} {
		t.Run(string(rune('0'+allowed)), func(t *testing.T) {
			config := maintenanceConfig(t)
			input := strings.NewReader("fixture-api-key\n")
			before := input.Len()
			handled, err := RunMaintenance(context.Background(), &config,
				MaintenanceOptions{Positionals: []string{"key", "openai"}}, input, io.Discard, &maintenanceWriter{remaining: allowed})
			if !handled || !errors.Is(err, io.ErrClosedPipe) {
				t.Fatal("writer failure was hidden", handled, err)
			}
			snapshot, err := harness.CredentialStore(config.StateDir).Snapshot()
			if err != nil {
				t.Fatal(err)
			}
			if got := len(snapshot.Infos(models.OpenAI.CredentialID())); got != allowed {
				t.Fatal("credential save boundary changed", got, allowed)
			}
			if allowed == 0 && input.Len() != before {
				t.Fatal("input was consumed after its prompt failed")
			}
		})
	}
}

func TestMaintenanceAccountWritesReportFailure(t *testing.T) {
	for _, action := range []string{"select", "remove", "logout"} {
		t.Run(action, func(t *testing.T) {
			config := maintenanceConfig(t)
			if err := harness.EnsureLayout(config.StateDir); err != nil {
				t.Fatal(err)
			}
			store := harness.CredentialStore(config.StateDir)
			provider := models.OpenAI.CredentialID()
			account, err := store.UpsertAccount(provider, models.NewAPIKey("fixture-api-key"))
			if err != nil {
				t.Fatal(err)
			}
			options := MaintenanceOptions{Positionals: []string{"accounts", "openai"}}
			switch action {
			case "select":
				options.Select = &account.ID
			case "remove":
				options.Remove = &account.ID
			case "logout":
				options.Positionals[0] = "logout"
			}
			_, err = RunMaintenance(context.Background(), &config, options, strings.NewReader(""), &maintenanceWriter{}, &maintenanceWriter{})
			if !errors.Is(err, io.ErrClosedPipe) {
				t.Fatal("account confirmation failure was hidden", err)
			}
			snapshot, err := store.Snapshot()
			if err != nil {
				t.Fatal(err)
			}
			if action == "select" {
				if snapshot.SelectedID(provider) != account.ID {
					t.Fatal("writer failure rolled back selection")
				}
			} else if len(snapshot.Infos(provider)) != 0 {
				t.Fatal("writer failure undid credential deletion")
			}
		})
	}
}

func TestMaintenancePromptWritesReportFailure(t *testing.T) {
	for _, action := range []string{"set", "reset-present", "reset-absent"} {
		t.Run(action, func(t *testing.T) {
			config := maintenanceConfig(t)
			if err := config.PrepareState(); err != nil {
				t.Fatal(err)
			}
			options := MaintenanceOptions{Positionals: []string{"prompt", "reset"}}
			switch action {
			case "set":
				file := filepath.Join(t.TempDir(), "prompt.md")
				if err := os.WriteFile(file, []byte("fixture customization"), 0o600); err != nil {
					t.Fatal(err)
				}
				options.Positionals = []string{"prompt", "set", file}
			case "reset-present":
				if err := harness.SetCustomization(&config, "fixture customization"); err != nil {
					t.Fatal(err)
				}
			}
			_, err := RunMaintenance(context.Background(), &config, options, strings.NewReader(""), &maintenanceWriter{}, io.Discard)
			if !errors.Is(err, io.ErrClosedPipe) {
				t.Fatal("prompt confirmation failure was hidden", err)
			}
			data, err := os.ReadFile(harness.CustomizationPath(&config))
			if action == "set" {
				if err != nil || !strings.Contains(string(data), "fixture customization") {
					t.Fatal("writer failure lost the saved customization", err)
				}
			} else if !errors.Is(err, os.ErrNotExist) {
				t.Fatal("writer failure undid customization removal", err)
			}
		})
	}
}
