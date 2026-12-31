package harness

import (
	"os"
	"testing"
)

func TestSecretFilterCoversEveryReadableFolder(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	config := DefaultConfig()
	config.StateDir, config.Workspace = t.TempDir(), t.TempDir()
	reference, writable := t.TempDir(), t.TempDir()
	config.ReadOnlyRoots, config.WritableRoots = []string{reference}, []string{writable}
	for path, text := range map[string]string{
		config.Workspace + "/.env": "NAME=workspace-value\n",
		reference + "/.env":        "NAME=reference-value\n",
		writable + "/.env":         "NAME=writable-value\n",
		home + "/.netrc":           "password home-password\n",
	} {
		if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	snapshot, err := secretFilter(&config).Refresh()
	if err != nil {
		t.Fatal(err)
	}
	for _, value := range []string{"workspace-value", "reference-value", "writable-value", "home-password"} {
		if snapshot.Redact(value) == value {
			t.Error("visible:", value)
		}
	}
}
