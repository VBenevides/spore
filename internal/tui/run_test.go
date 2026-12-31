package tui

import (
	"bytes"
	"context"
	"io"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestClientHelpVersionAndInteractiveGate(t *testing.T) {
	for _, flag := range []string{"--version", "-V", "--help", "-h"} {
		var out bytes.Buffer
		e := RunClient(context.Background(), []string{flag}, "/missing/spore", true, strings.NewReader(""), &out, io.Discard)
		if e != nil {
			t.Fatal(e)
		}
		if flag == "--version" || flag == "-V" {
			if out.String() != "spore "+protocol.SporeVersion+"\n" {
				t.Fatal(out.String())
			}
		} else {
			for _, text := range []string{"--plain", "--ssh", "--remote-server", "READ-ONLY", "~/.spore/settings.json", "sandboxed Go harness"} {
				if !strings.Contains(out.String(), text) {
					t.Fatal("help missing", text)
				}
			}
		}
	}
	if e := RunClient(context.Background(), nil, "/missing/spore", true, strings.NewReader(""), io.Discard, io.Discard); e == nil || !strings.Contains(e.Error(), "/missing/spore-server") {
		t.Fatal(e)
	}
	layout, e := os.ReadFile("../../docs/state-layout.txt")
	if e != nil {
		t.Fatal(e)
	}
	if !strings.Contains(HelpText, string(layout)) {
		t.Fatal("help state layout differs")
	}
	version, e := os.ReadFile("../../VERSION")
	if e != nil || strings.TrimSpace(string(version)) != protocol.SporeVersion {
		t.Fatal("product version differs from VERSION", e)
	}
}
