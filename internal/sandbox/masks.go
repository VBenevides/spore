package sandbox

import (
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"runtime"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

const (
	// MaxScanLimit is the largest number of entries that one scan reads.
	MaxScanLimit       = 1_000_000
	maxDenyMasks       = 256
	scanWorkers        = 8
	dirCacheLimit      = 200_000
	dirCacheMinimumAge = time.Second
)

// scanNames are the file names that a deny rule names at any depth.
type scanNames struct {
	keys     []string
	matchers []func(string) bool
}

func denyNamePatterns(paths policy.DenyPaths) scanNames {
	var names scanNames
	for _, rule := range paths.DenyRead {
		name, ok := strings.CutPrefix(rule, "**/")
		if !ok || strings.Contains(name, "/") {
			continue
		}
		if matcher, err := policy.NameMatcher(name); err == nil {
			names.keys = append(names.keys, name)
			names.matchers = append(names.matchers, matcher)
		}
	}
	return names
}

func (n scanNames) match(name string) bool {
	return slices.ContainsFunc(n.matchers, func(match func(string) bool) bool { return match(name) })
}

type changeStamp struct {
	device, inode     uint64
	modified, changed syscall.Timespec
}

func stampOf(path string) (changeStamp, bool) {
	var stat syscall.Stat_t
	if syscall.Stat(path, &stat) != nil {
		return changeStamp{}, false
	}
	return changeStamp{uint64(stat.Dev), stat.Ino, stat.Mtim, stat.Ctim}, true
}

type dirChild struct {
	name            string
	mask, directory bool
}

type cachedDir struct {
	stamp    changeStamp
	total    int
	children []dirChild
}

type dirKey struct{ root, names string }

var (
	dirCacheMu sync.Mutex
	dirCache   = map[dirKey]cachedDir{}
)

// scanner collects the paths that the sandbox hides.
type scanner struct {
	names        scanNames
	count, limit int
	masks        []deniedMask
	// later is set for a scan before a command. Files can change under it.
	later bool
	// open reports a file that the path rules allow, by its host path.
	open func(string) bool
	mu   sync.Mutex // guards count while directories are read
}

func (s *scanner) add(entries int) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.count += entries
	if s.count > s.limit {
		return denied(fmt.Sprintf("secret-path scan exceeds %d entries; narrow mounted roots or explicitly set --sandbox-scan-limit (maximum %d)", s.limit, MaxScanLimit))
	}
	return nil
}

// read lists one directory. It uses the cache while the directory is equal.
func (s *scanner) read(root string) ([]dirChild, error) {
	key := dirKey{root, strings.Join(s.names.keys, "\x00")}
	before, stamped := stampOf(root)
	if stamped {
		dirCacheMu.Lock()
		cached, found := dirCache[key]
		dirCacheMu.Unlock()
		if found && cached.stamp == before {
			return cached.children, s.add(cached.total)
		}
	}
	directory, err := os.Open(root)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(directory)
	var children []dirChild
	total := 0
	for {
		entries, err := directory.ReadDir(256)
		if len(entries) == 0 {
			if err != nil && err != io.EOF {
				return nil, err
			}
			break
		}
		if err := s.add(len(entries)); err != nil {
			return nil, err
		}
		total += len(entries)
		for _, entry := range entries {
			name := entry.Name()
			text := lossyUTF8([]byte(name))
			switch {
			case protectedName(text) || s.names.match(text):
				children = append(children, dirChild{name, true, entry.IsDir()})
			case entry.IsDir():
				children = append(children, dirChild{name, false, true})
			}
		}
	}
	// A change in the same clock tick keeps the stamp, so a new directory
	// is not cached.
	after, ok := stampOf(root)
	if stamped && ok && before == after && time.Since(time.Unix(after.changed.Unix())) > dirCacheMinimumAge {
		dirCacheMu.Lock()
		if len(dirCache) < dirCacheLimit {
			dirCache[key] = cachedDir{after, total, children}
		}
		dirCacheMu.Unlock()
	}
	return children, nil
}

// scan adds a mask for each secret below root, at its sandbox path. It reads
// directories on several processors and keeps the order of a walk that reads one
// at a time.
func (s *scanner) scan(root, target string) error {
	// The caller is one worker.
	slots := make(chan struct{}, max(min(scanWorkers, runtime.GOMAXPROCS(0))-1, 0))
	masks, err := s.below(root, target, slots)
	if err != nil {
		return err
	}
	s.masks = append(s.masks, masks...)
	return nil
}

// below returns the masks of one directory tree. A subdirectory gets its own
// goroutine while a slot is free.
func (s *scanner) below(root, target string, slots chan struct{}) ([]deniedMask, error) {
	children, err := s.read(root)
	if err != nil {
		return nil, err
	}
	found := make([][]deniedMask, len(children))
	errs := make([]error, len(children))
	var group sync.WaitGroup
	for i, child := range children {
		if child.mask {
			// An exception opens a regular file, not a directory or a link.
			if path := join(root, child.name); !child.directory && s.open != nil && s.open(path) {
				if info, err := os.Lstat(path); err == nil && info.Mode().IsRegular() {
					continue
				}
			}
			found[i] = []deniedMask{{join(target, child.name), child.directory}}
			continue
		}
		walk := func() {
			path := join(target, child.name)
			found[i], errs[i] = s.below(join(root, child.name), path, slots)
			switch {
			case !s.later:
			case errors.Is(errs[i], fs.ErrNotExist) || errors.Is(errs[i], syscall.ENOTDIR):
				errs[i] = nil // it is gone
			case errors.Is(errs[i], fs.ErrPermission):
				// What cannot be listed cannot be checked, so it is hidden.
				found[i], errs[i] = []deniedMask{{path, true}}, nil
			}
		}
		select {
		case slots <- struct{}{}:
			group.Go(func() {
				defer func() { <-slots }()
				walk()
			})
		default:
			walk()
		}
	}
	group.Wait()
	for _, err := range errs {
		if err != nil {
			return nil, err
		}
	}
	return slices.Concat(found...), nil
}

func maskLimitError() error {
	return denied(fmt.Sprintf("deny-path masks exceed %d entries; narrow a deny pattern", maxDenyMasks))
}

// literalBase is the part of a rule before its first pattern character.
func literalBase(rule, home string) string {
	if rest, ok := strings.CutPrefix(rule, "~/"); ok {
		rule = join(home, rest)
	} else if !strings.HasPrefix(rule, "/") {
		return ""
	}
	if cut := strings.IndexAny(rule, "*?[{"); cut >= 0 {
		rule = rule[:cut]
	}
	return strings.TrimRight(rule, "/")
}

func ruleBases(rules []string, home string) []string {
	var bases []string
	for _, rule := range rules {
		base := literalBase(rule, home)
		if base == "" {
			continue
		}
		if _, err := os.Stat(base); err == nil {
			bases = append(bases, base)
		}
	}
	return bases
}

func sandboxTarget(path, root, sandbox string) (string, bool) {
	relative, ok := stripPrefix(path, root)
	if !ok || relative == "" {
		return "", false
	}
	return join(sandbox, relative), true
}

type readOnlyMask struct{ source, target string }

type maskSet struct {
	hidden   []deniedMask
	readOnly []readOnlyMask
}

func (m *maskSet) room() error {
	if len(m.hidden)+len(m.readOnly) >= maxDenyMasks {
		return maskLimitError()
	}
	return nil
}

// apply adds the masks of the path rules for one mounted root.
func (m *maskSet) apply(paths policy.DenyPaths, home, root, sandbox string) error {
	hidden := ruleBases(paths.DenyRead, home)
	for _, path := range ruleBases(paths.DenyWrite, home) {
		if slices.Contains(hidden, path) {
			continue
		}
		source, target := path, ""
		if within(root, path) {
			source, target = root, sandbox
		} else if below, ok := sandboxTarget(path, root, sandbox); ok {
			target = below
		} else {
			continue
		}
		if err := m.room(); err != nil {
			return err
		}
		m.readOnly = append(m.readOnly, readOnlyMask{source, target})
	}
	for _, path := range hidden {
		target, ok := sandboxTarget(path, root, sandbox)
		if !ok {
			continue
		}
		if err := m.room(); err != nil {
			return err
		}
		m.hidden = append(m.hidden, deniedMask{target, isDirectory(path)})
	}
	return nil
}
