package harness

import (
	"context"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func catalogBody(id, name string) string {
	return `[{"type":"chat","id":"` + id + `","provider":"openai","name":"` + name +
		`","api":"openai-responses","contextWindow":100000,"maxTokens":4000}]`
}

var openAISource = []models.CatalogSource{{ID: "openai", Routes: []models.Kind{models.OpenAI}}}

func TestModelCatalogRefreshKeepsAndUpdates(t *testing.T) {
	state := t.TempDir()
	// Runtime additions are process-wide, so each run needs new identities.
	run := strconv.FormatInt(time.Now().UnixNano(), 10)
	first, second := "catalog-a-"+run, "catalog-b-"+run
	body, etag, status := catalogBody(first, "First"), `"one"`, 200
	var requests []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "" {
			t.Error("catalog request carried a credential")
		}
		requests = append(requests, r.Header.Get("If-None-Match"))
		w.Header().Set("ETag", etag)
		w.WriteHeader(status)
		if status == 200 {
			testutil.Write(t, w, body)
		}
	}))
	defer server.Close()
	refresh := func(force bool) CatalogOutcome {
		return RefreshModelCatalog(context.Background(), state, server.URL, openAISource, force)
	}
	if got := refresh(false); got.Checked != 1 || got.Added != 1 || len(got.Failed) != 0 {
		t.Fatalf("first refresh: %+v", got)
	}
	if got := refresh(false); got.Checked != 0 || len(requests) != 1 {
		t.Fatalf("fresh source was asked: %+v", got)
	}
	status = 304
	if got := refresh(true); got.Checked != 1 || len(got.Failed) != 0 || requests[1] != `"one"` {
		t.Fatalf("conditional refresh: %+v %q", got, requests)
	}
	body, etag, status = catalogBody(second, "Second"), `"two"`, 200
	refresh(true)
	body = catalogBody(second, "Renamed")
	refresh(true)
	stored := loadCatalogStore(state).Sources["openai"]
	if len(stored.Models) != 2 || stored.Models[0].ID != first || stored.Models[1].Name != "Renamed" || *stored.ETag != `"two"` {
		t.Fatalf("merge lost data: %+v", stored)
	}
	status = 500
	got := refresh(true)
	if len(got.Failed) != 1 || !strings.HasPrefix(got.Failed[0], "openai: ") || !strings.Contains(got.Failed[0], "HTTP 500") || strings.Contains(got.Failed[0], server.URL) {
		t.Fatalf("failure: %+v", got)
	}
	if len(loadCatalogStore(state).Sources["openai"].Models) != 2 {
		t.Fatal("failure damaged the store")
	}
	info, err := os.Stat(filepath.Join(state, ModelCatalogFile))
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal("store is not private", err)
	}
}

func TestModelCatalogRejectsDamagedStores(t *testing.T) {
	state := t.TempDir()
	path := filepath.Join(state, ModelCatalogFile)
	for _, data := range []string{
		"", "[]", `{}`, `{"version":2,"sources":{}}`, `{"version":1,"extra":1}`,
		`{"version":1,"sources":{"openai":{}}}`,
		`{"version":1,"sources":{"openai":{"checked_at":1,"url":"x"}}}`,
		strings.Repeat(" ", modelCatalogMaxBytes) + `{"version":1}`,
	} {
		testutil.Check(t, os.WriteFile(path, []byte(data), 0o600))
		if store := loadCatalogStore(state); len(store.Sources) != 0 || store.Version != 1 {
			t.Fatal("damaged store accepted")
		}
	}
	testutil.Check(t, os.Remove(path))
	if err := syscall.Mkfifo(path, 0o600); err != nil {
		t.Fatal(err)
	}
	if len(loadCatalogStore(state).Sources) != 0 {
		t.Fatal("FIFO accepted")
	}
}

func TestModelCatalogCapKeepsEarlierList(t *testing.T) {
	stored := storedCatalog{Models: []models.CatalogModel{{Provider: models.OpenAI, ID: "kept"}}}
	incoming := []models.CatalogModel{{Provider: models.OpenAI, ID: "new"}}
	if mergeCatalog(&stored, incoming, models.MaxExtraModels-1) || len(stored.Models) != 1 {
		t.Fatal("cap not enforced")
	}
}

func TestModelCatalogStartSkipsDisabledHosts(t *testing.T) {
	state := t.TempDir()
	script := "script"
	t.Setenv(ModelCatalogRefreshVariable, "")
	t.Setenv("OPENAI_API_KEY", "test-only")
	for _, config := range []*Config{{StateDir: state, Script: &script}, {StateDir: state, ReadOnlyHost: true}} {
		if StartModelCatalogRefresh(context.Background(), config) {
			t.Fatal("disabled host started a refresh")
		}
	}
	t.Setenv(ModelCatalogRefreshVariable, " OFF ")
	if StartModelCatalogRefresh(context.Background(), &Config{StateDir: state}) {
		t.Fatal("opt-out ignored")
	}
}
