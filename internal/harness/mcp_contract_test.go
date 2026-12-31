package harness

import (
	"bufio"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestMcpHTTPEndpointNeedsExactTrust(t *testing.T) {
	root := t.TempDir()
	text := []byte(`{"mcp_http":{"demo":{"url":"https://example.com/mcp"},"bad":{"url":"https://127.0.0.1/mcp"}}}`)
	path := filepath.Join(root, "http.json")
	must(t, os.WriteFile(path, text, 0o600))
	canonical, err := filepath.EvalSymlinks(root)
	must(t, err)
	approval := approvalFor(canonical, "http.json", text)
	approvals := []trust.Approval{approval}
	got, err := mcpHTTPEndpoint(root, "http.json", approvals, "demo")
	if err != nil || got.url.String() != "https://example.com/mcp" || got.configurationSHA256 != approval.SHA256 {
		t.Fatal(got, err)
	}
	if _, err := mcpHTTPEndpoint(root, "http.json", approvals, "bad"); err == nil {
		t.Error("a private endpoint passed")
	}
	if _, err := mcpHTTPEndpoint(root, "http.json", nil, "demo"); err == nil {
		t.Error("an unapproved file passed")
	}
	must(t, os.WriteFile(path, []byte("{}"), 0o600))
	if _, err := mcpHTTPEndpoint(root, "http.json", approvals, "demo"); err == nil {
		t.Error("a changed file passed")
	}
}

// closingMCPServer closes each connection after two replies.
func closingMCPServer(t *testing.T, announce bool) (*url.URL, func() (int, []string)) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	must(t, err)
	t.Cleanup(func() { testutil.Close(t, listener) })
	var mu sync.Mutex
	opened, seen := 0, []string{}
	serve := func(connection net.Conn) {
		defer testutil.Close(t, connection)
		reader := bufio.NewReader(connection)
		for served := 1; served <= 2; served++ {
			request, err := http.ReadRequest(reader)
			if err != nil {
				return
			}
			data, _ := io.ReadAll(request.Body)
			var message struct {
				Method string `json:"method"`
			}
			_ = json.Unmarshal(data, &message)
			mu.Lock()
			seen = append(seen, request.Method+" "+message.Method)
			mu.Unlock()
			status, body := "200 OK", ""
			switch message.Method {
			case "initialize":
				body = `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"` + mcpProtocolVersion + `","capabilities":{"tools":{}}}}`
			case "notifications/initialized":
				status = "202 Accepted"
			case "tools/list":
				body = `{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"lookup","inputSchema":{"type":"object"}}]}}`
			case "tools/call":
				body = `{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"done"}]}}`
			default:
				status = "204 No Content"
			}
			header := ""
			if served == 2 && announce {
				header = "Connection: close\r\n"
			}
			if _, err := fmt.Fprintf(connection, "HTTP/1.1 %s\r\nContent-Type: application/json\r\nContent-Length: %d\r\nMcp-Session-Id: fixture-session\r\n%s\r\n%s",
				status, len(body), header, body); err != nil {
				return
			}
		}
	}
	go func() {
		for {
			connection, err := listener.Accept()
			if err != nil {
				return
			}
			mu.Lock()
			opened++
			mu.Unlock()
			go serve(connection)
		}
	}()
	target, err := url.Parse("http://" + listener.Addr().String() + "/mcp")
	must(t, err)
	return target, func() (int, []string) {
		mu.Lock()
		defer mu.Unlock()
		return opened, seen
	}
}

func TestMcpHTTPReplacesAClosedConnection(t *testing.T) {
	for _, announce := range []bool{true, false} {
		target, state := closingMCPServer(t, announce)
		for round := range 200 {
			result, err := mcpHTTPQuery(context.Background(), target, mcpHTTPLoopback, mcpHTTPRequest{
				action: "call", tool: strPtr("lookup"), arguments: jsontext.Value("{}"),
				expectedSchema: jsontext.Value(`{"name":"lookup","inputSchema":{"type":"object"}}`),
			})
			if err != nil || !strings.Contains(string(result), "done") {
				t.Fatal(announce, round, string(result), err)
			}
			if opened, seen := state(); opened != 3*(round+1) || len(seen) != 5*(round+1) {
				t.Fatal(announce, round, opened, seen)
			}
		}
	}
}
