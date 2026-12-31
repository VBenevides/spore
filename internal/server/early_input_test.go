package server

import (
	"bufio"
	"io"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
)

// E4: input that waits before the server serves is not lost.
func TestInputBeforeServeIsKept(t *testing.T) {
	root := t.TempDir()
	config := harness.DefaultConfig()
	config.Workspace = root
	config.StateDir = filepath.Join(root, "state")
	config.Backend = "none"
	app, err := harness.OpenApplication(config, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	input := `{"jsonrpc":"2.0","id":"1","method":"initialize","params":{"version":1}}` + "\n" +
		`{"jsonrpc":"2.0","id":"2","method":"state"}` + "\n" +
		`{"jsonrpc":"2.0","id":"3","method":"shutdown"}` + "\n"
	read, write := io.Pipe()
	done := make(chan error, 1)
	go func() {
		err := NewServer(app).Serve(t.Context(), strings.NewReader(input), write)
		_ = write.Close()
		done <- err
	}()
	answered := map[string]bool{}
	lines := bufio.NewScanner(read)
	lines.Buffer(nil, 4<<20)
	for lines.Scan() {
		for _, id := range []string{"1", "2", "3"} {
			if strings.HasPrefix(lines.Text(), `{"id":"`+id+`"`) {
				answered[id] = true
			}
		}
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
	if len(answered) != 3 {
		t.Fatal(answered)
	}
}
