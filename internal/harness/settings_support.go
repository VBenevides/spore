package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

func skillInventory(config *Config) ([]SkillSummary, error) {
	return NewResources(*config).SkillInventory()
}

func skillPreference(config *Config, name string) SkillPreference {
	return NewResources(*config).SkillPreference(name)
}

func shippedModuleNames() []string { return []string{} }

// goalTemplateCount counts built-in and readable custom goal templates.
func goalTemplateCount(stateDir string) int {
	count := 7
	path := filepath.Join(stateDir, "goal_templates.json")
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
	if err != nil {
		return count
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 || info.Size() > 262_144 {
		return count
	}
	data, err := io.ReadAll(io.LimitReader(file, 262_145))
	if err != nil || len(data) > 262_144 {
		return count
	}
	var templates []jsontext.Value
	if json.Unmarshal(data, &templates) != nil {
		return count
	}
	return count + len(templates)
}

// ExtensionInstalled reports whether a trusted extension executable exists.
func ExtensionInstalled(name, workspace string) bool {
	if name == browserExtensionName {
		return browserInstalled(workspace) != ""
	}
	return extensionLocate(name, workspace) != ""
}

func extensionKnown(name string) bool {
	return name == "typst" || name == "ouro" || name == browserExtensionName
}

func extensionExecutable(path, workspace string) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return false
	}
	canonicalWorkspace, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		return false
	}
	if resolved == canonicalWorkspace || strings.HasPrefix(resolved, strings.TrimRight(canonicalWorkspace, "/")+"/") {
		return false
	}
	info, err := os.Stat(resolved)
	if err != nil || !info.Mode().IsRegular() {
		return false
	}
	mode := info.Mode().Perm()
	return mode&0o111 != 0 && mode&0o022 == 0
}

func extensionInstallationDir() (string, error) {
	home := os.Getenv("HOME")
	if !filepath.IsAbs(home) {
		return "", errors.New("absolute HOME required")
	}
	resolved, err := filepath.EvalSymlinks(home)
	if err != nil {
		return "", err
	}
	for _, path := range []string{filepath.Join(resolved, ".local"), filepath.Join(resolved, ".local", "bin")} {
		meta, err := os.Lstat(path)
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			return "", err
		}
		if meta.Mode()&os.ModeSymlink != 0 || !meta.IsDir() {
			return "", errors.New("extension directory must be a real directory")
		}
		if meta.Mode().Perm()&0o022 != 0 {
			return "", errors.New("extension directory is writable by other users")
		}
	}
	return filepath.Join(resolved, ".local", "bin"), nil
}

func extensionLocate(name, workspace string) string {
	// The browser extension is a directory, never a program on PATH.
	if !extensionKnown(name) || name == browserExtensionName {
		return ""
	}
	if name == "ouro" {
		if path := os.Getenv("OURO_BIN"); path != "" && extensionExecutable(path, workspace) {
			return path
		}
	}
	if dir, err := extensionInstallationDir(); err == nil {
		path := filepath.Join(dir, name)
		if extensionExecutable(path, workspace) {
			return path
		}
	}
	for _, directory := range filepath.SplitList(os.Getenv("PATH")) {
		if !filepath.IsAbs(directory) {
			continue
		}
		path := filepath.Join(directory, name)
		if extensionExecutable(path, workspace) {
			return path
		}
	}
	return ""
}

func compatibleEndpoint(config *Config, kind models.Kind) *string {
	if _, ok := kind.Endpoint(); !ok {
		return nil
	}
	if url := config.EndpointFor(kind); url != nil {
		return url
	}
	saved, err := LoadConfig(ConfigPath(config.StateDir))
	if err != nil {
		return nil
	}
	return saved.EndpointFor(kind)
}

func compatibleEndpoints(config *Config) []struct {
	Kind models.Kind
	URL  string
} {
	var saved *Config
	if value, err := LoadConfig(ConfigPath(config.StateDir)); err == nil {
		saved = &value
	}
	names := map[string]bool{}
	for name := range config.Endpoints {
		names[name] = true
	}
	if saved != nil {
		for name := range saved.Endpoints {
			names[name] = true
		}
	}
	var kinds []models.Kind
	for _, kind := range []*models.Kind{config.Provider, func() *models.Kind {
		if saved == nil {
			return nil
		}
		return saved.Provider
	}()} {
		if kind != nil {
			if _, ok := kind.Endpoint(); ok {
				kinds = append(kinds, *kind)
			}
		}
	}
	for name := range names {
		if protocol.ValidEndpointName(name) {
			kinds = append(kinds, models.Kind(protocol.EndpointPrefix+name))
		}
	}
	var found []struct {
		Kind models.Kind
		URL  string
	}
	for _, kind := range kinds {
		if slices.ContainsFunc(found, func(item struct {
			Kind models.Kind
			URL  string
		}) bool {
			return item.Kind == kind
		}) {
			continue
		}
		if url := compatibleEndpoint(config, kind); url != nil {
			found = append(found, struct {
				Kind models.Kind
				URL  string
			}{kind, *url})
		}
	}
	slices.SortFunc(found, func(a, b struct {
		Kind models.Kind
		URL  string
	}) int {
		return strings.Compare(string(a.Kind), string(b.Kind))
	})
	return found
}
