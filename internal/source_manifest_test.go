package internal

import (
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"slices"
	"strings"
	"sync"
	"testing"
)

func TestSourceManifestGeneratedListIsCurrent(t *testing.T) {
	if output, err := exec.Command("go", "run", "./cmd/source-manifest", "-check").CombinedOutput(); err != nil {
		t.Fatalf("source input check failed: %v: %s", err, output)
	}
}

func TestSourceManifestEmbedsNoTestFiles(t *testing.T) {
	if err := fs.WalkDir(sources, ".", func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !entry.IsDir() && strings.HasSuffix(path, "_test.go") {
			t.Errorf("embedded test source: %s", path)
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}

func TestSourceManifestConcurrentDigest(t *testing.T) {
	var workers sync.WaitGroup
	values := make(chan string, 16)
	for range 16 {
		workers.Go(func() { values <- SHA256() })
	}
	workers.Wait()
	close(values)
	first := ""
	for value := range values {
		if first == "" {
			first = value
		}
		if value != first || len(value) != 64 {
			t.Fatal("inconsistent source identity", value)
		}
	}
}

func BenchmarkSourceDigestStreaming(b *testing.B) {
	b.ReportAllocs()
	for b.Loop() {
		if len(computeSourceDigest()) != 64 {
			b.Fatal("invalid digest")
		}
	}
}

func BenchmarkSourceDigestReadFileBaseline(b *testing.B) {
	b.ReportAllocs()
	for b.Loop() {
		hash := sha256.New()
		hash.Write([]byte(Schema + "\x00"))
		for _, path := range Paths() {
			data, err := sources.ReadFile(path)
			if err != nil {
				b.Fatal(err)
			}
			for _, part := range [][]byte{[]byte(path), data} {
				var size [8]byte
				binary.BigEndian.PutUint64(size[:], uint64(len(part)))
				hash.Write(size[:])
				hash.Write(part)
			}
		}
		if fmt.Sprintf("%x", hash.Sum(nil)) != SHA256() {
			b.Fatal("identity changed")
		}
	}
}

func TestSourceManifestMatchesBuildInputs(t *testing.T) {
	paths := Paths()
	if !slices.IsSorted(paths) || len(paths) < 20 {
		t.Fatal("incomplete source manifest")
	}
	for _, required := range []string{"source_manifest.go", "agent/engine.go", "agent/pi.go", "agent/data/pi_contract.json", "harness/context.go", "harness/context_prune.go", "harness/prompt.go", "harness/native.go", "tools/native.go", "models/http.go"} {
		if !slices.Contains(paths, required) {
			t.Errorf("missing source %s", required)
		}
	}
	hash := sha256.New()
	hash.Write([]byte(Schema + "\x00"))
	for _, path := range paths {
		if strings.HasSuffix(path, "_test.go") {
			t.Fatal("test affects product identity")
		}
		live, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		for _, part := range [][]byte{[]byte(path), live} {
			var size [8]byte
			binary.BigEndian.PutUint64(size[:], uint64(len(part)))
			hash.Write(size[:])
			hash.Write(part)
		}
	}
	if want := fmt.Sprintf("%x", hash.Sum(nil)); SHA256() != want {
		t.Fatalf("identity mismatch: got %s want %s", SHA256(), want)
	}
	original := SHA256()
	paths[0] = "modified"
	if SHA256() != original || Paths()[0] == "modified" {
		t.Fatal("caller changed identity")
	}
}
