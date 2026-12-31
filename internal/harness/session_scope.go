// Per-session sandbox backend stored beside the session journal.
package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io/fs"
	"os"
	"path/filepath"

	"github.com/VBenevides/spore/internal/cleanup"
)

// Backends are the backend names that configuration accepts.
var Backends = []string{"none", "bubblewrap", "docker", "podman"}

const scopeFile = "scope.json"

// Scope is the stored override for one session. Empty Backend uses the
// configured backend.
type Scope struct {
	Backend string
}

// ParseBackend accepts a known backend name.
func ParseBackend(value string) (string, bool) {
	for _, name := range Backends {
		if name == value {
			return name, true
		}
	}
	return "", false
}

func scopeDir(stateDir, session string) (string, bool) {
	if session == "" {
		return "", false
	}
	for _, c := range []byte(session) {
		if !isASCIIAlnum(c) && c != '-' && c != '_' {
			return "", false
		}
	}
	return filepath.Join(SessionsDir(stateDir), session), true
}

// ScopePath returns the stored override path when the identity is valid.
func ScopePath(stateDir, session string) (string, bool) {
	dir, ok := scopeDir(stateDir, session)
	if !ok {
		return "", false
	}
	return filepath.Join(dir, scopeFile), true
}

// ReadScope reads an override. Absent, unreadable or invalid files give the
// zero Scope.
func ReadScope(stateDir, session string) Scope {
	path, ok := ScopePath(stateDir, session)
	if !ok {
		return Scope{}
	}
	data, err := os.ReadFile(path)
	if err != nil {
		return Scope{}
	}
	var saved struct {
		Backend *string `json:"backend"`
	}
	if json.Unmarshal(data, &saved) != nil || saved.Backend == nil {
		return Scope{}
	}
	if backend, ok := ParseBackend(*saved.Backend); ok {
		return Scope{Backend: backend}
	}
	return Scope{}
}

// SessionBackend is the effective stored backend, when one exists.
func SessionBackend(stateDir, session string) string { return ReadScope(stateDir, session).Backend }

// WriteScope stores an override. An empty backend removes the file.
func WriteScope(stateDir, session, backend string) error {
	path, ok := ScopePath(stateDir, session)
	if !ok {
		return errors.New("session identity is not a valid directory name")
	}
	if backend == "" {
		err := os.Remove(path)
		if errors.Is(err, fs.ErrNotExist) {
			return nil
		}
		return err
	}
	dir := filepath.Dir(path)
	if err := EnsurePrivateDir(dir); err != nil {
		return err
	}
	type savedScope struct {
		Backend string `json:"backend"`
	}
	bytes, err := json.Marshal(savedScope{backend}, json.Deterministic(true))
	if err != nil {
		return err
	}
	bytes = prettyScope(bytes)
	temporary, err := os.CreateTemp(dir, ".tmp*")
	if err != nil {
		return err
	}
	name := temporary.Name()
	discard := func() {
		cleanup.Close(temporary)
		cleanup.Remove(name)
	}
	if err := temporary.Chmod(0o600); err != nil {
		discard()
		return err
	}
	if _, err := temporary.Write(bytes); err != nil {
		discard()
		return err
	}
	if err := temporary.Sync(); err != nil {
		discard()
		return err
	}
	if err := temporary.Close(); err != nil {
		cleanup.Remove(name)
		return err
	}
	if err := os.Rename(name, path); err != nil {
		cleanup.Remove(name)
		return err
	}
	directory, err := os.Open(dir)
	if err != nil {
		return err
	}
	err = directory.Sync()
	cleanup.Close(directory)
	return err
}

func prettyScope(compact []byte) []byte {
	// The struct has one string member; this is its serde_json pretty form.
	o, ok := parseObject(compact)
	if !ok {
		return compact
	}
	value, ok := objectString(o, "backend")
	if !ok {
		return compact
	}
	quoted, _ := jsontext.AppendQuote(nil, value)
	return []byte("{\n  \"backend\": " + string(quoted) + "\n}")
}
