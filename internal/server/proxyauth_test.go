package server

import (
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestProxyKey(t *testing.T) {
	state := t.TempDir() + "/state"
	key, err := LoadProxyKey(state)
	if err != nil || len(key.value) != 64 || key.String() != "[REDACTED]" {
		t.Fatal(err)
	}
	if again, err := LoadProxyKey(state); err != nil || again != key {
		t.Fatal("the key changed", err)
	}
	path := ProxyKeyPath(state)
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadProxyKey(state); err == nil {
		t.Error("a public key passed")
	}
	testutil.Check(t, os.Remove(path))
	if err := os.Symlink("/dev/null", path); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadProxyKey(state); err == nil {
		t.Error("a link passed")
	}
}

// E4: only a loopback client with the key passes.
func TestProxyAuthorization(t *testing.T) {
	key := ProxyKey{strings.Repeat("a", 64)}
	handler := authorizeProxy(key, http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) { testutil.Write(t, w, "ok") }))
	bearer := "Bearer " + key.value
	for _, c := range []struct {
		remote string
		header http.Header
		want   int
	}{
		{"127.0.0.1:1", http.Header{"Authorization": {bearer}}, 200},
		{"[::1]:1", http.Header{"X-Api-Key": {key.value}}, 200},
		{"127.0.0.1:1", http.Header{"Authorization": {bearer}, "X-Api-Key": {key.value}}, 200},
		{"127.0.0.1:1", http.Header{"Authorization": {"Basic x"}, "X-Api-Key": {key.value}}, 200},
		{"127.0.0.1:1", http.Header{"Authorization": {bearer}, "X-Api-Key": {"other"}}, 401},
		{"127.0.0.1:1", http.Header{"Authorization": {bearer, bearer}}, 401},
		{"127.0.0.1:1", http.Header{}, 401},
		{"127.0.0.1:1", http.Header{"Authorization": {bearer + "a"}}, 401},
		{"127.0.0.1:1", http.Header{"Authorization": {bearer}, "Origin": {""}}, 403},
		{"192.0.2.1:1", http.Header{"Authorization": {bearer}}, 403},
	} {
		request := httptest.NewRequest("GET", "/v1/models", nil)
		request.RemoteAddr, request.Header = c.remote, c.header
		response := httptest.NewRecorder()
		handler.ServeHTTP(response, request)
		if response.Code != c.want || strings.Contains(response.Body.String(), key.value) {
			t.Error(c.remote, c.header, response.Code)
		}
	}
	listener, err := listenProxy(0)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, listener)
	if !listener.Addr().(*net.TCPAddr).IP.IsLoopback() {
		t.Error(listener.Addr())
	}
}
