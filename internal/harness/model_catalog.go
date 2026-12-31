// Stored additions to the bundled model catalog. The bundle stays the reviewed
// source of truth. The store holds no credential, and a refresh never removes a
// model, so a pinned session keeps its limits after a provider retires it.
package harness

import (
	"context"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

// Model catalog store limits and controls.
const (
	ModelCatalogFile            = "model-catalog.json"
	ModelCatalogVersion         = 1
	ModelCatalogRefreshInterval = 4 * 60 * 60 // seconds
	ModelCatalogURLVariable     = "SPORE_MODEL_CATALOG_URL"
	ModelCatalogRefreshVariable = "SPORE_MODEL_CATALOG_REFRESH"
	modelCatalogMaxBytes        = 2 << 20
	modelCatalogDeadline        = 60 * time.Second
)

type catalogStore struct {
	protocol.Closed
	Version uint32                   `json:"version"`
	Sources map[string]storedCatalog `json:"sources" wire:"default"`
}

type storedCatalog struct {
	protocol.Closed
	// CheckedAt is the last successful check, including an unchanged answer.
	CheckedAt uint64  `json:"checked_at"`
	ETag      *string `json:"etag,omitzero"`
	// Models are the entries that the bundle lacked. The list only grows.
	Models []models.CatalogModel `json:"models" wire:"default"`
}

// CatalogOutcome summarizes one refresh.
type CatalogOutcome struct {
	Checked int      `json:"checked"`
	Added   int      `json:"added"`
	Failed  []string `json:"failed"`
}

func emptyCatalogStore() catalogStore {
	return catalogStore{Version: ModelCatalogVersion, Sources: map[string]storedCatalog{}}
}

// A missing, oversized, corrupt or unknown-version file is an empty store.
func loadCatalogStore(stateDir string) catalogStore {
	// Nonblocking, so a FIFO at this path cannot stall startup.
	file, err := os.OpenFile(filepath.Join(stateDir, ModelCatalogFile), os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		return emptyCatalogStore()
	}
	defer cleanup.Close(file)
	if info, err := file.Stat(); err != nil || !info.Mode().IsRegular() {
		return emptyCatalogStore()
	}
	data, err := io.ReadAll(io.LimitReader(file, modelCatalogMaxBytes+1))
	if err != nil || len(data) > modelCatalogMaxBytes {
		return emptyCatalogStore()
	}
	var store catalogStore
	if protocol.Decode(data, &store) != nil || store.Version != ModelCatalogVersion {
		return emptyCatalogStore()
	}
	if store.Sources == nil {
		store.Sources = map[string]storedCatalog{}
	}
	return store
}

func saveCatalogStore(stateDir string, store *catalogStore) error {
	data, err := protocol.Encode(store)
	if err != nil {
		return err
	}
	temporary, err := os.CreateTemp(stateDir, ".model-catalog-*")
	if err != nil {
		return err
	}
	defer cleanup.Remove(temporary.Name())
	defer cleanup.Close(temporary)
	if _, err := temporary.Write(data); err != nil {
		return err
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	if err := temporary.Close(); err != nil {
		return err
	}
	return os.Rename(temporary.Name(), filepath.Join(stateDir, ModelCatalogFile))
}

// ApplyModelCatalog adds the stored models to this process. It does no network
// I/O, and a known model is skipped.
func ApplyModelCatalog(stateDir string) int {
	store := loadCatalogStore(stateDir)
	var additions []models.CatalogModel
	for _, id := range slices.Sorted(maps.Keys(store.Sources)) {
		additions = append(additions, store.Sources[id].Models...)
	}
	return models.ExtendCatalog(additions)
}

// The bundle wins, a stored model takes newer data, and a dropped model stays.
// The result is false when the cap would be exceeded.
func mergeCatalog(stored *storedCatalog, fetched []models.CatalogModel, others int) bool {
	bundled := func(m models.CatalogModel) bool { return models.IsBundledModel(m.Provider, m.ID) }
	// A newer bundle can include a model that an older run stored.
	merged := slices.DeleteFunc(slices.Clone(stored.Models), bundled)
	for _, model := range fetched {
		if bundled(model) {
			continue
		}
		index := slices.IndexFunc(merged, func(m models.CatalogModel) bool {
			return m.Provider == model.Provider && m.ID == model.ID
		})
		if index >= 0 {
			merged[index] = model
		} else {
			merged = append(merged, model)
		}
	}
	if len(merged)+others > models.MaxExtraModels {
		return false
	}
	stored.Models = merged
	return true
}

// RefreshModelCatalog asks each public catalog for new models. A source checked
// within the refresh interval is skipped unless force is set. One failed source
// never blocks the others or damages stored data.
func RefreshModelCatalog(ctx context.Context, stateDir, base string, sources []models.CatalogSource, force bool) CatalogOutcome {
	outcome := CatalogOutcome{Failed: []string{}}
	for _, source := range sources {
		at := models.Now()
		stored, present := loadCatalogStore(stateDir).Sources[source.ID]
		if !force && present && (at < stored.CheckedAt || at-stored.CheckedAt < ModelCatalogRefreshInterval) {
			continue
		}
		outcome.Checked++
		etag := ""
		if stored.ETag != nil {
			etag = *stored.ETag
		}
		fetched, err := models.FetchCatalog(ctx, base, source, etag)
		if reason := recordCatalog(stateDir, source.ID, stored, fetched, err, at); reason != "" {
			outcome.Failed = append(outcome.Failed, source.ID+": "+reason)
		}
		if ctx.Err() != nil {
			break
		}
	}
	outcome.Added = ApplyModelCatalog(stateDir)
	return outcome
}

// recordCatalog returns the failure, or nothing.
func recordCatalog(stateDir, id string, stored storedCatalog, fetched models.CatalogFetch, failure error, at uint64) string {
	if failure != nil {
		return failure.Error()
	}
	if !fetched.NotModified {
		others := 0
		for other, entry := range loadCatalogStore(stateDir).Sources {
			if other != id {
				others += len(entry.Models)
			}
		}
		if !mergeCatalog(&stored, fetched.Models, others) {
			return "stored list would exceed its limit"
		}
		stored.ETag = nil
		if fetched.ETag != "" {
			stored.ETag = &fetched.ETag
		}
	}
	stored.CheckedAt = at
	// Read again just before the write so another process's sources survive.
	current := loadCatalogStore(stateDir)
	current.Sources[id] = stored
	if saveCatalogStore(stateDir, &current) != nil {
		return "store could not be written"
	}
	return ""
}

// ModelCatalogBaseURL is the catalog URL, which the environment can replace.
func ModelCatalogBaseURL() string {
	if value := strings.TrimSpace(os.Getenv(ModelCatalogURLVariable)); value != "" {
		return value
	}
	return models.CatalogBaseURL
}

func catalogRefreshEnabled(value string) bool {
	return !slices.ContainsFunc([]string{"0", "off", "false", "no"}, func(off string) bool {
		return strings.EqualFold(strings.TrimSpace(value), off)
	})
}

// Sources whose routes have a stored account or an environment key. A route the
// user never set up costs no request.
func configuredCatalogSources(stateDir string) []models.CatalogSource {
	snapshot, err := CredentialStore(stateDir).Snapshot()
	ready := func(kind models.Kind) bool {
		name := kind.APIKeyVariable()
		return name != "" && strings.TrimSpace(os.Getenv(name)) != "" ||
			err == nil && len(snapshot.Accounts(kind.CredentialID())) > 0
	}
	var sources []models.CatalogSource
	for _, source := range models.CatalogSources {
		if slices.ContainsFunc(source.Routes, ready) {
			sources = append(sources, source)
		}
	}
	return sources
}

var catalogRefreshStarted atomic.Bool

// StartModelCatalogRefresh starts one background refresh for this process and
// returns at once. It does nothing for an offline fixture, a read-only host, an
// opt-out, or no configured route. The context stops the refresh.
func StartModelCatalogRefresh(ctx context.Context, config *Config) bool {
	if config.Script != nil || config.ReadOnlyHostFlag() || !catalogRefreshEnabled(os.Getenv(ModelCatalogRefreshVariable)) {
		return false
	}
	sources := configuredCatalogSources(config.StateDir)
	if len(sources) == 0 || catalogRefreshStarted.Swap(true) {
		return false
	}
	stateDir := config.StateDir
	go func() {
		ctx, cancel := context.WithTimeout(ctx, modelCatalogDeadline)
		defer cancel()
		RefreshModelCatalog(ctx, stateDir, ModelCatalogBaseURL(), sources, false)
	}()
	return true
}
