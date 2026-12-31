package sandbox

import (
	"context"
	"os"
	"strings"
	"testing"
)

func TestBrowserSessionRunsInsideBubblewrap(t *testing.T) {
	workspace, profile := fixture(t)
	write(t, workspace+"/adapter.sh", "#!/bin/sh\nn=0\nwhile read -r line; do n=$((n+1)); echo \"{\\\"ok\\\":true,\\\"count\\\":$n,\\\"cwd\\\":\\\"$PWD\\\"}\"; done\n", 0o755)
	environment, err := NewBubblewrapBackend(os.Args[0]).Create(context.Background(), profile)
	if err != nil {
		t.Skip("bubblewrap is unavailable: " + err.Error())
	}
	t.Cleanup(func() {
		if err := environment.Shutdown(); err != nil {
			t.Error(err)
		}
	})
	session, err := environment.(AdapterHost).BrowserSession(Operation{Program: "/workspace/adapter.sh"})
	if err != nil {
		t.Fatal(err)
	}
	defer session.Shutdown()
	for _, want := range []string{`"count":1`, `"count":2`} {
		value, err := session.Exchange(context.Background(), []byte(`{"command":"read"}`), 5000)
		if err != nil || !strings.Contains(string(value), want) || !strings.Contains(string(value), `"cwd":"/workspace"`) {
			t.Fatal(string(value), err)
		}
	}
	session.Shutdown()
	if session.Running() {
		t.Fatal("the adapter still runs after shutdown")
	}
}
