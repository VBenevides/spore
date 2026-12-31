//go:build unix

package tui

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/gdamore/tcell/v2"
)

func TestKeyTrace(t *testing.T) {
	root := t.TempDir()
	path := filepath.Join(root, "keys.log")
	t.Setenv("SPORE_KEY_TRACE", path)
	a, _ := testApp(t)
	a.press(tcell.KeyEnd, tcell.ModNone)
	a.event(tcell.NewEventKey(tcell.KeyRune, 'x', tcell.ModNone))
	data, err := os.ReadFile(path)
	if err != nil || !strings.Contains(string(data), "x") {
		t.Fatal(string(data), err)
	}
	if info, _ := os.Stat(path); info.Mode().Perm() != 0o600 {
		t.Fatal(info.Mode())
	}
	open := filepath.Join(root, "open")
	link := filepath.Join(root, "link")
	if os.WriteFile(open, nil, 0o644) != nil || os.Chmod(open, 0o644) != nil || os.Symlink(path, link) != nil {
		t.Fatal("setup")
	}
	for _, unsafe := range []string{open, link} {
		if traceKeyTo(unsafe, CharKey('y', 0)) == nil {
			t.Error("accepted", unsafe)
		}
	}
	if os.Truncate(path, keyTraceBytes) != nil || traceKeyTo(path, CharKey('y', 0)) == nil {
		t.Fatal("size limit ignored")
	}
}
