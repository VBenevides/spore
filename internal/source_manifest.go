// Package internal identifies the Go sources that define model-facing behavior.
package internal

import (
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"strings"
	"sync"
)

// Schema identifies an intentionally different hash domain from the Rust build.
const Schema = "spore-go-host-source-v1"

// Sources are compiled in from an explicit production-only list. Installed
// binaries never inspect a source checkout. Tests detect a stale input list.
//
//go:generate go run ./cmd/source-manifest

var digest = sync.OnceValue(computeSourceDigest)

func computeSourceDigest() string {
	hash := sha256.New()
	hash.Write([]byte(Schema + "\x00"))
	buffer := make([]byte, 32*1024)
	for _, path := range Paths() {
		file, err := sources.Open(path)
		if err != nil {
			panic(err)
		}
		info, err := file.Stat()
		if err != nil {
			panic(errors.Join(err, file.Close()))
		}
		// Keep the existing path and content length framing byte for byte.
		var size [8]byte
		binary.BigEndian.PutUint64(size[:], uint64(len(path)))
		hash.Write(size[:])
		hash.Write([]byte(path))
		binary.BigEndian.PutUint64(size[:], uint64(info.Size()))
		hash.Write(size[:])
		_, copyErr := io.CopyBuffer(hash, file, buffer)
		closeErr := file.Close()
		if copyErr != nil {
			panic(copyErr)
		}
		if closeErr != nil {
			panic(closeErr)
		}
	}
	return hex.EncodeToString(hash.Sum(nil))
}

// Paths returns the lexically ordered build-time source inputs.
func Paths() []string {
	paths := []string{}
	err := fs.WalkDir(sources, ".", func(path string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !entry.IsDir() && !strings.HasSuffix(path, "_test.go") {
			paths = append(paths, path)
		}
		return nil
	})
	if err != nil {
		panic(err)
	}
	return paths
}

// SHA256 returns the framed source digest of this Go build.
func SHA256() string { return digest() }
