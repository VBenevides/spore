package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestAttachmentLoadingMatchesRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	config := promptFixture(t)
	png := []byte("\x89PNG\r\n\x1a\nfixture")
	for _, name := range []string{"image.png", ".env.private.png"} {
		if err := os.WriteFile(filepath.Join(config.Workspace, name), png, 0600); err != nil {
			t.Fatal(err)
		}
	}
	images := filepath.Join(config.SessionsDir(), "s", "images")
	if err := os.MkdirAll(images, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(images, "a.png"), png, 0600); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{"image.png", ".env.private.png", "missing.png", "../image.png", " image.png", SessionImagePrefix + "s/a.png", SessionImagePrefix + "other/a.png"} {
		var expected map[string]jsontext.Value
		if err := json.Unmarshal(oracle.exchange(t, map[string]any{"op": "attachment", "config": config, "session": "s", "path": path}), &expected); err != nil {
			t.Fatal(err)
		}
		got, err := LoadAttachment(&config, "s", path)
		rustFailure := string(expected["error"]) != "null"
		if (err != nil) != rustFailure {
			t.Fatalf("%q: Go error %v Rust %s", path, err, expected["error"])
		}
		if err == nil && !jsonEqual(mustJSON(got), expected["part"]) {
			t.Fatalf("%q part differs", path)
		}
	}
}

func TestAttachmentCleanupMatchesRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	for _, budget := range []bool{false, true} {
		t.Run(map[bool]string{false: "expiry", true: "budget"}[budget], func(t *testing.T) {
			roots := []string{filepath.Join(t.TempDir(), "sessions"), filepath.Join(t.TempDir(), "sessions")}
			now := time.Now()
			names := []string{"a.png", "b.png", "c.png", "d.png"}
			for _, root := range roots {
				dir := filepath.Join(root, "s", "images")
				if err := os.MkdirAll(dir, 0700); err != nil {
					t.Fatal(err)
				}
				for index, name := range names {
					file, err := os.Create(filepath.Join(dir, name))
					if err != nil {
						t.Fatal(err)
					}
					size := int64(8)
					if budget {
						size = 80 << 20
					}
					if err := file.Truncate(size); err != nil {
						t.Fatal(err)
					}
					testutil.Close(t, file)
					age := time.Duration(index+1) * time.Hour
					if !budget && index == 0 {
						age = 4 * 24 * time.Hour
					}
					stamp := now.Add(-age)
					if err := os.Chtimes(filepath.Join(dir, name), stamp, stamp); err != nil {
						t.Fatal(err)
					}
				}
				if err := os.Symlink(filepath.Join(dir, "a.png"), filepath.Join(dir, "linked.png")); err != nil {
					t.Fatal(err)
				}
				if err := os.WriteFile(filepath.Join(dir, "not-an-image.txt"), nil, 0600); err != nil {
					t.Fatal(err)
				}
			}
			remaining := func(root string) []string {
				files := []string{}
				err := filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
					if err != nil {
						return err
					}
					if !entry.IsDir() {
						relative, _ := filepath.Rel(root, path)
						files = append(files, relative)
					}
					return nil
				})
				if err != nil {
					t.Fatal(err)
				}
				slices.Sort(files)
				return files
			}
			for iteration := 0; iteration < 3; iteration++ {
				var expected int
				if err := json.Unmarshal(oracle.exchange(t, map[string]any{"op": "cleanup", "sessions": roots[0]}), &expected); err != nil {
					t.Fatal(err)
				}
				removed := PruneSessionImages(roots[1])
				if removed != expected || !reflect.DeepEqual(remaining(roots[0]), remaining(roots[1])) {
					t.Fatalf("iteration %d cleanup differs: Go %d Rust %d", iteration, removed, expected)
				}
				if iteration == 0 {
					// The inventory cache must notice a file change without a directory change.
					for _, root := range roots {
						path := filepath.Join(root, "s", "images", "b.png")
						old := now.Add(-4 * 24 * time.Hour)
						if err := os.Chtimes(path, old, old); err != nil {
							t.Fatal(err)
						}
					}
				}
			}
		})
	}
}
