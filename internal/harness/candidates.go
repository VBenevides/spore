package harness

import (
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"
	"unicode/utf8"
)

const sessionScanLimit = 10_000

// SessionCandidate is one discoverable journal.
type SessionCandidate struct {
	ID       string
	Path     string
	Modified time.Time
}

func validCandidateID(id string) bool {
	if id == "" || len(id) > 80 || !utf8.ValidString(id) {
		return false
	}
	for i := 0; i < len(id); i++ {
		b := id[i]
		if !isASCIIAlnum(b) && b != '-' && b != '_' {
			return false
		}
	}
	return true
}

func allSessionCandidates(stateDir string) []SessionCandidate {
	var candidates []SessionCandidate
	seen := map[string]bool{}
	for _, directory := range SessionDirectories(stateDir) {
		entries, err := os.ReadDir(directory)
		if err != nil {
			continue
		}
		for index, entry := range entries {
			if index >= sessionScanLimit {
				break
			}
			if !entry.Type().IsRegular() {
				continue
			}
			path := filepath.Join(directory, entry.Name())
			if filepath.Ext(path) != ".jsonl" {
				continue
			}
			id := strings.TrimSuffix(entry.Name(), ".jsonl")
			if !validCandidateID(id) {
				continue
			}
			if seen[id] {
				continue
			}
			info, err := entry.Info()
			if err != nil || !info.Mode().IsRegular() {
				continue
			}
			seen[id] = true
			modified := info.ModTime()
			if modified.Before(time.Unix(0, 0)) {
				modified = time.Unix(0, 0)
			}
			candidates = append(candidates, SessionCandidate{ID: id, Path: path, Modified: modified})
		}
	}
	sort.SliceStable(candidates, func(i, j int) bool {
		if !candidates[i].Modified.Equal(candidates[j].Modified) {
			return candidates[i].Modified.After(candidates[j].Modified)
		}
		return candidates[i].ID > candidates[j].ID
	})
	return candidates
}

func sessionCandidates(stateDir string) []SessionCandidate {
	var out []SessionCandidate
	for _, candidate := range allSessionCandidates(stateDir) {
		if !trashContains(stateDir, candidate.ID) {
			out = append(out, candidate)
		}
	}
	return out
}
