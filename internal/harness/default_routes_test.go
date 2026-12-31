package harness

import (
	"os"
	"path/filepath"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func oauthAccount(t *testing.T, state, pool, id string) models.Account {
	t.Helper()
	account, err := CredentialStore(state).AddAccount(pool, models.Credential{OAuth: &models.OAuthCredential{
		Access: models.NewSecret("fixture-" + id), Refresh: models.NewSecret("refresh-" + id),
		ExpiresAt: models.Now() + 3600, AccountID: &id}}, &id)
	if err != nil {
		t.Fatal(err)
	}
	return account
}

func routesConfig(t *testing.T) Config {
	t.Helper()
	root := t.TempDir()
	config := DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = root, filepath.Join(root, "state"), "none"
	high, max := models.EffortHigh, models.EffortMax
	config.DefaultModels = &DefaultModels{
		Primary:    &DefaultModel{Provider: models.Codex, Model: "gpt-6.1-sol", Thinking: &high},
		Secondary:  &DefaultModel{Provider: models.Claude, Model: "claude-opus-4-6", Thinking: &max},
		Tertiary:   &DefaultModel{Provider: models.OpenCodeGo, Model: "go-model"},
		Quaternary: &DefaultModel{Provider: models.OpenCode, Model: "zen-model"},
	}
	if err := os.MkdirAll(config.StateDir, 0o700); err != nil {
		t.Fatal(err)
	}
	return config
}

func openRoute(t *testing.T, config Config, provider models.Kind, model, role string) *Application {
	t.Helper()
	app, err := OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if app.config.Provider == nil || *app.config.Provider != provider || app.config.ModelID() != model || app.routeRole() != role {
		t.Fatal("route", app.config.Provider, app.config.ModelID(), app.routeRole(), "want", role)
	}
	return app
}

func TestStartupExhaustsAccountsBeforeTheNextRoute(t *testing.T) {
	config := routesConfig(t)
	store := CredentialStore(config.StateDir)
	first := oauthAccount(t, config.StateDir, "codex", "first")
	second := oauthAccount(t, config.StateDir, "codex", "second")
	oauthAccount(t, config.StateDir, "claude", "claude")
	for _, pool := range []string{"opencode-go", "opencode"} {
		if _, err := store.AddAccount(pool, models.NewAPIKey("fixture"), nil); err != nil {
			t.Fatal(err)
		}
	}
	block := func(pool, id string) {
		if err := store.SetHealth(pool, id, models.QuotaHealth("test quota", models.Now(), nil)); err != nil {
			t.Fatal(err)
		}
	}
	block("codex", first.ID)
	for _, route := range []struct {
		role, model string
		provider    models.Kind
	}{
		{"primary", "gpt-6.1-sol", models.Codex}, {"secondary", "claude-opus-4-6", models.Claude},
		{"tertiary", "go-model", models.OpenCodeGo}, {"quaternary", "zen-model", models.OpenCode},
	} {
		app := openRoute(t, config, route.provider, route.model, route.role)
		snapshot, err := store.Snapshot()
		if err != nil {
			t.Fatal(err)
		}
		if active, ok := snapshot.Active("codex", models.Now()); route.role == "primary" && (!ok || active.ID != second.ID) {
			t.Fatal("kept the exhausted account")
		}
		testutil.Close(t, app)
		pool := route.provider.CredentialID()
		for _, account := range snapshot.Accounts(pool) {
			block(pool, account.ID)
		}
	}
	// A cooldown that ends makes the primary the first choice again.
	if err := store.SetHealth("codex", first.ID, models.OKHealth(models.Now())); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, openRoute(t, config, models.Codex, "gpt-6.1-sol", "primary"))
}

func TestStartupSkipsAWindowThatResetsLater(t *testing.T) {
	config := routesConfig(t)
	store := CredentialStore(config.StateDir)
	codex := oauthAccount(t, config.StateDir, "codex", "codex")
	oauthAccount(t, config.StateDir, "claude", "claude")
	// The short cooldown ended, but the reported window resets in an hour.
	zero := uint8(0)
	health := models.QuotaHealth("quota exhausted", models.Now()-1, &zero)
	health.CooldownUntil, health.ResetAt = models.Now()-1, models.Now()+3600
	if err := store.SetHealth("codex", codex.ID, health); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, openRoute(t, config, models.Claude, "claude-opus-4-6", "secondary"))
	health.ResetAt = models.Now() - 1
	if err := store.SetHealth("codex", codex.ID, health); err != nil {
		t.Fatal(err)
	}
	testutil.Close(t, openRoute(t, config, models.Codex, "gpt-6.1-sol", "primary"))
}

func TestANewSessionDropsAnotherProvidersEndpoint(t *testing.T) {
	config := routesConfig(t)
	kind, model, endpoint := models.Compatible, "local-model", "http://127.0.0.1:8081"
	config.Provider, config.Model, config.Endpoint = &kind, &model, &endpoint
	oauthAccount(t, config.StateDir, "codex", "codex")
	app := openRoute(t, config, models.Codex, "gpt-6.1-sol", "primary")
	defer testutil.Close(t, app)
	first := app.SessionID()
	for _, target := range []*string{nil, &first} {
		if err := app.SwitchSession(target); err != nil {
			t.Fatal(err)
		}
		if *app.config.Provider != models.Codex || app.config.Endpoint != nil {
			t.Fatal(*app.config.Provider, app.config.Endpoint)
		}
	}
}
