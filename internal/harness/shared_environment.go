// Explicitly agent-visible environment values. This is data, not a shell script.
package harness

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	maxSharedEnvironmentBytes = 320 * 1024
	sharedEnvironmentTemplate = "# Values in this file are visible to agents and their commands.\n# Use KEY=value. Restart Spore after changes. No shell expansion occurs.\n# SONAR_TOKEN=replace-with-your-token\n"
)

// LoadSharedEnvironment reads state/environment.env, creating a private
// template when the file is absent.
func LoadSharedEnvironment(stateDir string) (map[string]string, error) {
	path := filepath.Join(stateDir, "environment.env")
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err == nil {
		_, writeErr := file.WriteString(sharedEnvironmentTemplate)
		closeErr := file.Close()
		if writeErr != nil {
			return nil, writeErr
		}
		if closeErr != nil {
			return nil, closeErr
		}
	} else if !errors.Is(err, os.ErrExist) {
		return nil, err
	}
	info, err := os.Lstat(path)
	if err != nil {
		return nil, err
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
		return nil, errors.New("environment.env must be a regular file, not a symlink")
	}
	reader, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer cleanup.Close(reader)
	data, err := io.ReadAll(io.LimitReader(reader, maxSharedEnvironmentBytes+1))
	if err != nil {
		return nil, err
	}
	if len(data) > maxSharedEnvironmentBytes {
		return nil, errors.New("environment.env exceeds 320 KiB")
	}
	if !utf8.Valid(data) {
		return nil, errors.New("environment.env is not UTF-8")
	}
	return parseSharedEnvironment(string(data))
}

func parseSharedEnvironment(text string) (map[string]string, error) {
	result := map[string]string{}
	lines := strings.Split(text, "\n")
	if len(lines) > 0 && lines[len(lines)-1] == "" {
		lines = lines[:len(lines)-1]
	}
	for index, raw := range lines {
		line := strings.TrimSpace(raw)
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		invalid := func() error {
			return &invalidEntryError{line: index + 1}
		}
		key, value, found := strings.Cut(line, "=")
		if !found {
			return nil, invalid()
		}
		key, value = strings.TrimSpace(key), strings.TrimSpace(value)
		if strings.HasPrefix(value, "'") || strings.HasPrefix(value, "\"") {
			quote := value[:1]
			if !strings.HasPrefix(value, quote) || !strings.HasSuffix(value, quote) || len(value) < 2 {
				return nil, invalid()
			}
			value = value[1 : len(value)-1]
		}
		if _, exists := result[key]; exists {
			return nil, invalid()
		}
		result[key] = value
		if sandbox.ValidateSharedEnvironment(result) != nil {
			return nil, invalid()
		}
	}
	return result, nil
}

type invalidEntryError struct{ line int }

func (e *invalidEntryError) Error() string {
	return "invalid environment.env entry at line " + strconv.Itoa(e.line)
}
