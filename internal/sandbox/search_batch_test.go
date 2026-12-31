package sandbox

import (
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

// Files of several batches give the matches and counts of a walk in name order.
func TestSearchBatchesKeepWalkOrder(t *testing.T) {
	workspace := t.TempDir()
	type expected struct {
		path   string
		binary int // skipped binary files before this match
		links  int // skipped links before this match
	}
	var want []expected
	binary, links := 0, 0
	for i := range 700 {
		path := filepath.Join(workspace, fmt.Sprintf("d%02d", i/100), fmt.Sprintf("f%03d", i))
		if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			t.Fatal(err)
		}
		var err error
		switch {
		case i%13 == 5:
			err = os.WriteFile(path, []byte("needle\x00"), 0o600)
			binary++
		case i%17 == 3:
			err = os.Symlink("nowhere", path)
			links++
		case i%5 == 0:
			err = os.WriteFile(path, []byte("one\nneedle here\ntwo\n"), 0o600)
			relative, _ := filepath.Rel(workspace, path)
			want = append(want, expected{relative, binary, links})
		case i == 351:
			// A large file is searched alone.
			err = os.WriteFile(path, []byte(strings.Repeat("x\n", searchSharedBytes)), 0o600)
		default:
			err = os.WriteFile(path, []byte("nothing\n"), 0o600)
		}
		if err != nil {
			t.Fatal(err)
		}
	}
	for _, limit := range []int{1, 7, 8, 9, 60, 100, 1000} {
		output, err := runSearch(&Profile{Workspace: workspace},
			Operation{SearchKind: SearchText, Query: "needle", Limit: limit, Path: ".", Context: 1}, stopped(t.Context()))
		if err != nil {
			t.Fatal(err)
		}
		var got searchResults
		if err := json.Unmarshal([]byte(output.Stdout), &got); err != nil {
			t.Fatal(err)
		}
		count := min(limit, len(want))
		var paths, wantPaths []string
		for _, match := range got.Matches {
			paths = append(paths, match.Path)
		}
		for _, match := range want[:count] {
			wantPaths = append(wantPaths, match.path)
		}
		wantBinary, wantLinks := binary, links
		if limit <= len(want) {
			wantBinary, wantLinks = want[count-1].binary, want[count-1].links
		}
		if !reflect.DeepEqual(paths, wantPaths) || got.SkippedBinary != wantBinary || got.SkippedSymlinks != wantLinks ||
			got.SkippedFiles != wantBinary+wantLinks {
			t.Fatalf("limit %d: %d matches, skipped %d %d %d, want %d %d %d", limit, len(paths),
				got.SkippedFiles, got.SkippedBinary, got.SkippedSymlinks, len(wantPaths), wantBinary, wantLinks)
		}
	}
}

// A regex search of many files shares one compiled matcher.
func TestSearchRegexRunsOnManyFiles(t *testing.T) {
	workspace := t.TempDir()
	for i := range 200 {
		write(t, filepath.Join(workspace, fmt.Sprintf("f%03d", i)), strings.Repeat("plain line\n", 50)+fmt.Sprintf("needle-%d\n", i), 0o600)
	}
	output, err := runSearch(&Profile{Workspace: workspace},
		Operation{SearchKind: SearchText, Query: `^needle-\d+$`, Regex: true, Limit: 1000, Path: "."}, stopped(t.Context()))
	if err != nil || strings.Count(output.Stdout, `"line":51`) != 200 {
		t.Fatal(err, strings.Count(output.Stdout, `"line":51`))
	}
}
