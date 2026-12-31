package tui

import (
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/gdamore/tcell/v2"
)

const proxyStatusResult = `"result":{"enabled":true,"host":"127.0.0.1","port":9123,"key_file":"/k/proxy.key","configuration":{"port":9123,"compatibility":"anthropic"},"active_configuration":{"port":9123,"compatibility":"openai","max_body_bytes":1572864}}`

func TestProxyPanelShowsStatusAndPolls(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/api-proxy")
	if command, ok := sender.last().(protocol.APIProxyCommand); !ok || command.Action.Action != "status" {
		t.Fatal(sender.commands)
	}
	a.respond(t, sender, proxyStatusResult)
	screen := a.text()
	for _, want := range []string{"running · http://127.0.0.1:9123", "1.5 MiB", "/v1/chat/completions", "Saved changes apply after"} {
		if !strings.Contains(screen, want) {
			t.Fatal(want, screen)
		}
	}
	a.pollProxy(time.Now())
	if len(sender.commands) != 1 {
		t.Fatal("early poll")
	}
	a.pollProxy(time.Now().Add(time.Minute))
	a.pollProxy(time.Now().Add(time.Hour))
	if len(sender.commands) != 2 {
		t.Fatal(sender.commands)
	}
	a.press(tcell.KeyEsc, 0)
	a.respond(t, sender, proxyStatusResult)
	if a.state.ProxyStatus != nil || a.state.ProxyPolling {
		t.Fatal("poll reply reopened the panel")
	}
}

func TestProxyLogViewListsCalls(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/api-proxy log")
	a.respond(t, sender, `"result":{"view":"logs","enabled":false,"logs":[{"time":3661,"call":"POST /v1/messages","model":"claude","status":500,"duration_ms":12,"error":"upstream failed"}]}`)
	screen := a.text()
	for _, want := range []string{"API proxy logs", "01:01:01", "POST /v1/messages", "500", "upstream failed"} {
		if !strings.Contains(screen, want) {
			t.Fatal(want, screen)
		}
	}
}

func TestProxyRejectsBadArguments(t *testing.T) {
	a, sender := readyApp(t)
	a.enter("/api-proxy restart")
	if len(sender.commands) != 0 || a.editor.Text() != "/api-proxy restart" {
		t.Fatal(sender.commands, a.editor.Text())
	}
}
