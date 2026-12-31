package harness

import (
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestComparisonServicePersistsAcrossRequestsAndStops(t *testing.T) {
	jobs, _, _ := shellJobs(t)
	// The managed service sends its bound port to this local readiness listener.
	// No readiness polling or shell background process is needed.
	ready, err := net.ListenTCP("tcp", &net.TCPAddr{IP: net.ParseIP("127.0.0.1")})
	must(t, err)
	defer testutil.Close(t, ready)
	must(t, ready.SetDeadline(time.Now().Add(10*time.Second)))
	callback := ready.Addr().(*net.TCPAddr).Port
	command := fmt.Sprintf(`python3 -u -c 'import http.server,socket
class Handler(http.server.BaseHTTPRequestHandler):
 def do_GET(self):
  self.send_response(200); self.end_headers(); self.wfile.write(b"fixture-ready")
 def log_message(self,*args): pass
server=http.server.HTTPServer(("127.0.0.1",0),Handler)
ready=socket.create_connection(("127.0.0.1",%d)); ready.sendall(str(server.server_port).encode()); ready.close()
server.serve_forever()'`, callback)
	_, err = jobs.StartService("session", "fixture", command)
	must(t, err)
	connection, err := ready.Accept()
	must(t, err)
	must(t, connection.SetDeadline(time.Now().Add(5*time.Second)))
	port, err := io.ReadAll(io.LimitReader(connection, 16))
	must(t, err)
	must(t, connection.Close())
	client := &http.Client{Timeout: 2 * time.Second}
	address := "127.0.0.1:" + string(port)
	for range 2 {
		response, err := client.Get("http://" + address + "/")
		must(t, err)
		body, err := io.ReadAll(response.Body)
		must(t, err)
		must(t, response.Body.Close())
		if string(body) != "fixture-ready" {
			t.Fatal("service lost reachability")
		}
	}
	must(t, jobs.Shutdown())
	connection, err = net.DialTimeout("tcp", address, time.Second)
	if err == nil {
		testutil.Close(t, connection)
		t.Fatal("managed service survived shutdown")
	}
}

func TestComparisonServiceStartupFailureIsExplicit(t *testing.T) {
	jobs, _, _ := shellJobs(t)
	_, err := jobs.StartService("session", "failure", "exec spore-fixture-missing-service-executable")
	must(t, err)
	result, err := jobs.Wait(t.Context(), "session", "failure", 10000)
	must(t, err)
	if result.Status != protocol.JobFailed {
		t.Fatal("startup failure looked successful", result)
	}
	output, err := jobs.Output("session", "failure")
	must(t, err)
	if output.Output == nil || output.Output.ExitCode == 0 || !strings.Contains(output.Output.Stderr, "not found") {
		t.Fatal("startup failure lost its diagnostic", output)
	}
}
