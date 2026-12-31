package secrets

import (
	"context"
	"crypto/rand"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"weak"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/sandbox"
)

// Filter holds the known values of one workspace. Values seen before stay
// hidden after a file changes or goes away.
type Filter struct {
	workspace, excluded string
	// roots are the other folders that the tools can read.
	roots []string

	mu      sync.Mutex // Guards known, origins, snapshot, and warning.
	known   map[string]bool
	origins map[string]origin
	log     *redactionLog
	// extraValues and extraBytes count the known values without a sensitive
	// name. limited is set when one was left out.
	extraValues, extraBytes int
	limited                 bool
	snapshot                Snapshot
	warning                 string

	// requests counts refreshes. A walk serves each request made before it
	// starts.
	requests atomic.Uint64
	walk     sync.Mutex
	served   uint64
	failure  error
	files    map[string]seenFile
	// walks and reads are counts for tests.
	walks, reads int
}

type seenFile struct {
	stamp stamp
	read  time.Time
}

var (
	sharedMu sync.Mutex
	shared   = map[[3]string]weak.Pointer[Filter]{}
)

// NewFilter returns the filter of one workspace and the other folders that the
// tools can read. All users of the same folders in this process share it.
func NewFilter(workspace, excluded string, roots ...string) *Filter {
	if resolved, err := filepath.EvalSymlinks(excluded); err == nil {
		excluded = resolved
	}
	sharedMu.Lock()
	defer sharedMu.Unlock()
	maps.DeleteFunc(shared, func(_ [3]string, f weak.Pointer[Filter]) bool { return f.Value() == nil })
	key := [3]string{workspace, excluded, strings.Join(roots, "\x00")}
	if f := shared[key].Value(); f != nil {
		return f
	}
	f := &Filter{workspace: workspace, excluded: excluded, roots: slices.Clone(roots), log: &redactionLog{}}
	shared[key] = weak.Make(f)
	return f
}

// Cached returns the last snapshot.
func (f *Filter) Cached() Snapshot {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.snapshot
}

// Refresh reads the environment and the secret files again.
func (f *Filter) Refresh() (Snapshot, error) {
	request := f.requests.Add(1)
	f.walk.Lock()
	defer f.walk.Unlock()
	// A walk that started before this request can miss a new secret.
	if f.served < request {
		f.served = f.requests.Load()
		f.failure = f.scan()
	}
	if f.failure != nil {
		return Snapshot{}, f.failure
	}
	return f.Cached(), nil
}

func (f *Filter) scan() error {
	defer sandbox.ScanTimer()()
	f.walks++
	values := map[string]bool{}
	for _, entry := range os.Environ() {
		if name, value, _ := strings.Cut(entry, "="); SensitiveName(name) {
			if err := addNamed(values, name, value); err != nil {
				return err
			}
		}
	}
	sources := make(map[string]source, len(values))
	for value := range values {
		sources[value] = sourceEnvironment
	}
	s := scan{collector: collector{values: values, sources: sources}, excluded: f.excluded, known: f.files, seen: map[string]seenFile{}}
	scanned := s.folders(f.workspace, f.roots)
	f.reads += s.reads
	// Values collected before a failure are still hidden.
	f.mu.Lock()
	defer f.mu.Unlock()
	known := maps.Clone(f.known)
	if known == nil {
		known = map[string]bool{}
	}
	maps.Copy(known, values)
	count, size, limited := f.extraValues, f.extraBytes, f.limited || s.limited
	for _, value := range slices.Sorted(maps.Keys(s.other)) {
		if known[value] {
			continue
		}
		if count >= maxExtraValues || size+len(value) > maxExtraBytes {
			limited = true
			continue
		}
		known[value] = true
		count, size = count+1, size+len(value)
	}
	if len(known)-count > maxValues {
		return errRefused
	}
	if len(known) != len(f.known) {
		origins := maps.Clone(f.origins)
		if origins == nil {
			origins = map[string]origin{}
		}
		for value := range known {
			if _, exists := origins[value]; !exists {
				origins[value] = origin{id: rand.Text(), source: s.sources[value], bytes: len(value)}
			}
		}
		snapshot, err := compileWithDiagnostics(known, origins, f.log)
		if err != nil {
			return err
		}
		f.known, f.origins, f.snapshot = known, origins, snapshot
		f.extraValues, f.extraBytes = count, size
	}
	f.limited = limited
	f.files = s.seen
	if scanned == nil && limited {
		return refusedAt(f.workspace, "too many values in secret files")
	}
	return scanned
}

// Refreshed does not stop a session when a scan fails. It keeps the known
// values and warns once for each new error.
func (f *Filter) Refreshed() Snapshot {
	snapshot, err := f.Refresh()
	warning := ""
	if err != nil {
		warning = err.Error()
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if warning != f.warning {
		if warning != "" {
			fmt.Fprintf(os.Stderr, "Warning: %s. Only known secret values are masked.\n", warning)
		}
		f.warning = warning
	}
	if err != nil {
		return f.snapshot
	}
	return snapshot
}

type redacting struct {
	models.Provider
	filter *Filter
}

// Wrap returns a provider that removes secrets from every request.
func Wrap(inner models.Provider, filter *Filter) models.Provider { return redacting{inner, filter} }

func (r redacting) WithoutReasoning() models.Provider {
	if inner := r.Provider.WithoutReasoning(); inner != nil {
		return Wrap(inner, r.filter)
	}
	return nil
}

func (r redacting) Stream(ctx context.Context, request models.Request, events chan<- models.Event) (models.Reply, error) {
	redacted, err := r.filter.Refreshed().Request(request)
	if err != nil {
		return models.Reply{}, &models.Error{Kind: models.Invalid, Message: errRefused.Error()}
	}
	return r.Provider.Stream(ctx, redacted, events)
}
