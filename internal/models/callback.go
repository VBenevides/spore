package models

// Single-use loopback OAuth callback. Browser success follows durable storage.

import (
	"bytes"
	"context"
	"io"
	"net"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	callbackAddress  = "127.0.0.1:1455"
	maxCallbackBytes = 8192
)

// Callback is one accepted redirect. Reply after the credential is stored.
type Callback struct {
	// Input is the redirect URL.
	Input Secret
	// Err is set when the provider reports a refusal.
	Err  error
	conn net.Conn
}

// Reply tells the browser the result.
func (c Callback) Reply(success bool) {
	if success {
		respondCallback(c.conn, "200 OK", "Signed in to Spore. You can close this tab.")
		return
	}
	respondCallback(c.conn, "400 Bad Request", "Login did not complete. Return to Spore to retry or paste the redirect URL.")
}

// CallbackListener waits for the redirect of one login.
type CallbackListener struct {
	listener net.Listener
	// Callbacks gets at most one value. It closes when the listener ends.
	Callbacks <-chan Callback
	done      sync.WaitGroup
}

// Listen starts the callback listener. A route without a loopback redirect
// returns nil.
func (f *OAuthFlow) Listen() (*CallbackListener, error) {
	if f.kind != Codex {
		return nil, nil
	}
	return f.listenOn(callbackAddress)
}

func (f *OAuthFlow) listenOn(address string) (*CallbackListener, error) {
	listener, err := net.Listen("tcp", address)
	if err != nil {
		return nil, &Error{Kind: IO, Err: err}
	}
	port := listener.Addr().(*net.TCPAddr).Port
	state := f.state.Expose()
	callbacks := make(chan Callback, 1)
	l := &CallbackListener{listener: listener, Callbacks: callbacks}
	deadline := time.Now().Add(10 * time.Minute)
	if err := listener.(*net.TCPListener).SetDeadline(deadline); err != nil {
		cleanup.Close(listener)
		return nil, &Error{Kind: IO, Err: err}
	}
	l.done.Go(func() {
		defer close(callbacks)
		// A slow client holds only one bounded header read at a time.
		for range 128 {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			if ip := conn.RemoteAddr().(*net.TCPAddr).IP; !ip.IsLoopback() {
				cleanup.Close(conn)
				continue
			}
			request, ok := readCallback(conn)
			if !ok {
				respondCallback(conn, "400 Bad Request", "Invalid callback request.")
				continue
			}
			callback, ok := validateCallback(request, state, port)
			if !ok {
				respondCallback(conn, "400 Bad Request", "Invalid callback. Return to Spore.")
				continue
			}
			callback.conn = conn
			callbacks <- callback
			return
		}
	})
	return l, nil
}

// Receive waits for the redirect.
func (l *CallbackListener) Receive(ctx context.Context) (Callback, bool) {
	select {
	case callback, ok := <-l.Callbacks:
		return callback, ok
	case <-ctx.Done():
		return Callback{}, false
	}
}

// Close releases the port.
func (l *CallbackListener) Close() {
	cleanup.Close(l.listener)
	l.done.Wait()
}

func readCallback(conn net.Conn) (string, bool) {
	// An unbounded read could hold the listener.
	if conn.SetReadDeadline(time.Now().Add(2*time.Second)) != nil {
		return "", false
	}
	var data []byte
	chunk := make([]byte, 1024)
	for {
		n, err := conn.Read(chunk)
		if n == 0 && err != nil || len(data)+n > maxCallbackBytes {
			return "", false
		}
		data = append(data, chunk[:n]...)
		if bytes.Contains(data, []byte("\r\n\r\n")) {
			return string(data), true
		}
	}
}

// validateCallback accepts one well-formed GET with the right host, path, and
// state. A repeated header or query key fails.
func validateCallback(request, state string, port int) (Callback, bool) {
	var none Callback
	lines := strings.Split(request, "\r\n")
	first := strings.Fields(lines[0])
	if len(first) != 3 || first[0] != "GET" || len(first[1]) > 4096 || first[2] != "HTTP/1.1" && first[2] != "HTTP/1.0" {
		return none, false
	}
	hosts := []string{}
	for _, line := range lines[1:] {
		if line == "" {
			break
		}
		name, text, ok := strings.Cut(line, ":")
		if !ok {
			return none, false
		}
		if strings.EqualFold(name, "host") {
			hosts = append(hosts, strings.TrimSpace(text))
		}
	}
	suffix := ":" + strconv.Itoa(port)
	if len(hosts) != 1 || !strings.EqualFold(hosts[0], "localhost"+suffix) && hosts[0] != "127.0.0.1"+suffix {
		return none, false
	}
	// Only the relative callback target. A caller cannot choose a host or path.
	target := first[1]
	if !strings.HasPrefix(target, "/auth/callback?") || strings.Contains(target, "#") {
		return none, false
	}
	parsed, err := url.Parse("http://localhost" + suffix + target)
	if err != nil {
		return none, false
	}
	fields, err := url.ParseQuery(parsed.RawQuery)
	if err != nil {
		return none, false
	}
	for _, values := range fields {
		if len(values) > 1 {
			return none, false
		}
	}
	if !fields.Has("state") || fields.Get("state") != state {
		return none, false
	}
	if fields.Has("error") {
		return Callback{Err: ErrCancelled}, true
	}
	if fields.Get("code") == "" {
		return none, false
	}
	return Callback{Input: NewSecret(parsed.String())}, true
}

func respondCallback(conn net.Conn, status, body string) {
	defer cleanup.Close(conn)
	if err := conn.SetWriteDeadline(time.Now().Add(time.Second)); err != nil {
		cleanup.Report(err)
		return
	}
	// The browser can be gone; the login result does not depend on this page.
	_, _ = io.WriteString(conn, "HTTP/1.1 "+status+"\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: "+
		strconv.Itoa(len(body))+"\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; frame-ancestors 'none'\r\n"+
		"X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n"+body)
}
