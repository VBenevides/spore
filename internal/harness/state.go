// Default state location and non-destructive legacy fallback.
package harness

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"

	"github.com/VBenevides/spore/internal/models"
)

// State directory constants.
const (
	DefaultDirectory      = ".spore"
	EnvironmentOverride   = "SPORE_STATE_DIR"
	SessionsDirectory     = "sessions"
	ShellDirectory        = "shell"
	AgentDirectory        = "agent"
	SkillsDirectory       = "skills"
	AuthDirectory         = "auth"
	AuthFile              = "auth.json"
	RequestsDirectory     = "requests"
	ConfigFile            = "config.yml"
	stateErrorNotDir      = "state path is not a directory"
	stateErrorPermissions = "existing state directory must be owner-only; permissions were not changed"
)

// StateSearch are the inputs for state directory resolution.
type StateSearch struct {
	Home        string
	Explicit    string
	XDGDataHome string
	HasHome     bool
	HasExplicit bool
	HasXDG      bool
}

func nonemptyEnv(name string) (string, bool) {
	value, ok := os.LookupEnv(name)
	return value, ok && value != ""
}

// StateSearchFromEnvironment reads the resolution inputs.
func StateSearchFromEnvironment() StateSearch {
	home, hasHome := nonemptyEnv("HOME")
	explicit, hasExplicit := nonemptyEnv(EnvironmentOverride)
	xdg, hasXDG := nonemptyEnv("XDG_DATA_HOME")
	return StateSearch{Home: home, Explicit: explicit, XDGDataHome: xdg, HasHome: hasHome, HasExplicit: hasExplicit, HasXDG: hasXDG}
}

func pathExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

// Resolve uses an explicit override, then an existing ~/.spore, existing
// legacy directories, then the new ~/.spore default. It creates nothing.
func (s StateSearch) Resolve() string {
	if s.HasExplicit {
		return s.Explicit
	}
	preferred := filepath.Join(s.Home, DefaultDirectory)
	if s.HasHome && pathExists(preferred) {
		return preferred
	}
	for _, legacy := range s.legacyDirectories() {
		if pathExists(legacy) {
			return legacy
		}
	}
	if s.HasHome {
		return preferred
	}
	return DefaultDirectory
}

func (s StateSearch) legacyDirectories() []string {
	var directories []string
	if s.HasXDG {
		directories = append(directories, filepath.Join(s.XDGDataHome, "spore"))
	}
	if s.HasHome {
		fallback := filepath.Join(s.Home, ".local", "share", "spore")
		found := false
		for _, directory := range directories {
			if directory == fallback {
				found = true
				break
			}
		}
		if !found {
			directories = append(directories, fallback)
		}
	}
	return directories
}

// DefaultDir is the resolved state directory.
func DefaultDir() string { return StateSearchFromEnvironment().Resolve() }

// SessionsDir is the canonical journal directory.
func SessionsDir(stateDir string) string { return filepath.Join(stateDir, SessionsDirectory) }

// ShellDir is the default shell home for the none backend.
func ShellDir(stateDir string) string { return filepath.Join(stateDir, ShellDirectory) }

// ConfigPath is the configuration file path.
func ConfigPath(stateDir string) string { return filepath.Join(stateDir, ConfigFile) }

// AuthDir is the account store directory.
func AuthDir(stateDir string) string { return filepath.Join(stateDir, AuthDirectory) }

// RequestsDir holds generated request documents.
func RequestsDir(stateDir string) string { return filepath.Join(stateDir, RequestsDirectory) }

// AuthPath is the canonical account store file.
func AuthPath(stateDir string) string { return filepath.Join(AuthDir(stateDir), AuthFile) }

// CredentialStore uses the canonical path and the legacy root file as fallback.
func CredentialStore(stateDir string) models.CredentialStore {
	return models.CredentialStore{Path: AuthPath(stateDir), Legacy: filepath.Join(stateDir, AuthFile)}
}

// SessionDirectories lists journal directories, canonical first.
func SessionDirectories(stateDir string) [2]string {
	return [2]string{SessionsDir(stateDir), stateDir}
}

// SessionPath resolves one journal identity, preferring the canonical file and
// falling back to a legacy journal at the state root. A missing identity
// returns the canonical path.
func SessionPath(stateDir, session string) string {
	canonical := filepath.Join(SessionsDir(stateDir), session+".jsonl")
	if info, err := os.Stat(canonical); err == nil && info.Mode().IsRegular() {
		return canonical
	}
	legacy := filepath.Join(stateDir, session+".jsonl")
	if info, err := os.Stat(legacy); err == nil && info.Mode().IsRegular() {
		return legacy
	}
	return canonical
}

// EnsureLayout creates the persistent state layout and checks existing modes.
func EnsureLayout(stateDir string) error {
	if err := EnsurePrivateDir(stateDir); err != nil {
		return err
	}
	for _, name := range []string{SessionsDirectory, AgentDirectory, SkillsDirectory, AuthDirectory, RequestsDirectory} {
		if err := EnsurePrivateDir(filepath.Join(stateDir, name)); err != nil {
			return err
		}
	}
	return nil
}

// EnsurePrivateDir creates an owner-only directory or validates an existing one.
func EnsurePrivateDir(path string) error {
	if !pathExists(path) {
		if err := os.MkdirAll(path, 0o700); err != nil {
			return err
		}
	}
	info, err := os.Stat(path)
	if err != nil {
		return err
	}
	if !info.IsDir() {
		return errors.New(stateErrorNotDir)
	}
	if info.Mode().Perm()&0o077 != 0 {
		return errors.New(stateErrorPermissions)
	}
	return nil
}

// IsNotExist reports a missing path error.
func IsNotExist(err error) bool { return errors.Is(err, fs.ErrNotExist) }
