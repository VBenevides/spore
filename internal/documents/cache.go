package documents

// Extracted text is kept, so a later page does not parse again. The directory
// is private to the host, and an entry is trusted as an earlier extraction.

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"slices"
	"time"
)

const (
	maxCacheBytes = 32 << 20
	maxEntryBytes = 8 << 20
)

// cacheKey holds the source hash and the extension, which selects a warning.
func cacheKey(data []byte, path string) string {
	return fmt.Sprintf("go-%x-%x", sha256.Sum256(data), sha256.Sum256([]byte(extension(path))))
}

func load(path string) *extraction {
	file, err := os.Open(path)
	if err != nil {
		return nil
	}
	data, err := io.ReadAll(io.LimitReader(file, maxEntryBytes+1))
	closeErr := file.Close()
	var entry extraction
	if err != nil || closeErr != nil || json.Unmarshal(data, &entry) != nil {
		return nil
	}
	// A hit makes the entry the newest one for eviction.
	now := time.Now()
	_ = os.Chtimes(path, now, now)
	return &entry
}

func store(directory, key string, entry *extraction, limit int64) (err error) {
	data, err := json.Marshal(entry, json.Deterministic(true))
	if err != nil {
		return err
	}
	if int64(len(data)) > min(maxEntryBytes, limit) {
		return fmt.Errorf("cache entry exceeds %d bytes", min(maxEntryBytes, limit))
	}
	temporary, err := os.CreateTemp(directory, ".tmp-")
	if err != nil {
		return err
	}
	defer func() {
		if removeErr := os.Remove(temporary.Name()); removeErr != nil && !errors.Is(removeErr, os.ErrNotExist) {
			err = errors.Join(err, removeErr)
		}
	}()
	_, err = temporary.Write(data)
	if closeErr := temporary.Close(); err != nil || closeErr != nil {
		return errors.Join(err, closeErr)
	}
	if err := os.Rename(temporary.Name(), filepath.Join(directory, key)); err != nil {
		return err
	}
	evict(directory, key, limit)
	return nil
}

// evict removes the least recently used entries until the directory fits.
func evict(directory, keep string, limit int64) {
	entries, err := os.ReadDir(directory)
	if err != nil {
		return
	}
	var total int64
	var older []os.FileInfo
	for _, entry := range entries {
		info, err := entry.Info()
		if err != nil {
			continue
		}
		total += info.Size()
		if entry.Name() != keep {
			older = append(older, info)
		}
	}
	slices.SortFunc(older, func(a, b os.FileInfo) int {
		return cmp.Or(a.ModTime().Compare(b.ModTime()), cmp.Compare(a.Name(), b.Name()))
	})
	for _, info := range older {
		if total <= limit {
			break
		}
		if os.Remove(filepath.Join(directory, info.Name())) == nil {
			total -= info.Size()
		}
	}
}

// RunCached is Run with the extraction stored in directory. A cache failure
// gives a normal extraction.
func RunCached(ctx context.Context, command Command, request Request, directory string) (Output, error) {
	return runCached(ctx, command, request, directory, maxCacheBytes)
}

func runCached(ctx context.Context, command Command, request Request, directory string, limit int64) (Output, error) {
	if err := CheckInputSize(int64(len(request.Data))); err != nil {
		return Output{}, err
	}
	if ctx.Err() != nil {
		return Output{}, ErrCancelled
	}
	key := cacheKey(request.Data, request.Path)
	if hit := load(filepath.Join(directory, key)); hit != nil {
		return render(hit.Format, request.Data, &hit.Lines, request.Offset, request.Limit)
	}
	output, entry, err := run(ctx, command, request, WorkerSeconds*time.Second, true)
	if err == nil && entry != nil {
		if err := store(directory, key, entry, limit); err != nil {
			// Cache writes are optional; keep the successful extraction.
			return output, nil
		}
	}
	return output, err
}
