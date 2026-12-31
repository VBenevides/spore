package server

// Authentication of the local model proxy. It has no agent or tool interface.

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"io"
	"io/fs"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"

	"github.com/VBenevides/spore/internal/cleanup"
)

// ProxyKey is separate from provider credentials.
type ProxyKey struct{ value string }

// String hides the key.
func (ProxyKey) String() string { return "[REDACTED]" }

// ProxyKeyPath is the key file of a state directory.
func ProxyKeyPath(state string) string { return filepath.Join(state, "auth", "api-proxy.key") }

// LoadProxyKey reads the key and creates it on the first use.
func LoadProxyKey(state string) (ProxyKey, error) {
	var none ProxyKey
	path := ProxyKeyPath(state)
	directory := filepath.Dir(path)
	if err := os.MkdirAll(directory, 0o700); err != nil {
		return none, err
	}
	// Public permissions are refused. They are not changed silently.
	info, err := os.Stat(directory)
	if err != nil {
		return none, err
	}
	if info.Mode().Perm()&0o077 != 0 {
		return none, errors.New("existing state directory must be owner-only; permissions were not changed")
	}
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, 0o600)
	switch {
	case err == nil:
		var random [32]byte
		rand.Read(random[:])
		_, err = file.WriteString(hex.EncodeToString(random[:]))
		err = errors.Join(err, file.Sync(), file.Close())
		if err != nil {
			return none, err
		}
	case !errors.Is(err, fs.ErrExist):
		return none, err
	}
	file, err = os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return none, err
	}
	defer cleanup.Close(file)
	if info, err = file.Stat(); err != nil {
		return none, err
	}
	if !info.Mode().IsRegular() {
		return none, errors.New("proxy key must be a regular private file")
	}
	if info.Mode().Perm()&0o077 != 0 {
		return none, errors.New("proxy key must be owner-only")
	}
	data, err := io.ReadAll(io.LimitReader(file, 65))
	if err != nil {
		return none, err
	}
	if _, err := hex.DecodeString(string(data)); err != nil || len(data) != 64 {
		return none, errors.New("invalid proxy key file")
	}
	return ProxyKey{string(data)}, nil
}

func (k ProxyKey) matches(candidate string) bool {
	return k.value != "" && subtle.ConstantTimeCompare([]byte(candidate), []byte(k.value)) == 1
}

// credential accepts a bearer token or an x-api-key value. A request with both
// must send the same value, and a repeated header fails.
func credential(header http.Header) (string, bool) {
	bearer, keys := header.Values("Authorization"), header.Values("X-Api-Key")
	if len(bearer) > 1 || len(keys) > 1 {
		return "", false
	}
	if len(bearer) == 1 {
		// Another scheme is ignored.
		if token, ok := strings.CutPrefix(bearer[0], "Bearer "); ok {
			return token, len(keys) == 0 || keys[0] == token
		}
	}
	if len(keys) == 1 {
		return keys[0], true
	}
	return "", false
}

// authorizeProxy lets only a loopback client with the key reach next. Browser
// requests fail before the key check.
func authorizeProxy(key ProxyKey, next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		host, _, err := net.SplitHostPort(r.RemoteAddr)
		ip := net.ParseIP(host)
		_, origin := r.Header["Origin"]
		_, site := r.Header["Sec-Fetch-Site"]
		candidate, ok := credential(r.Header)
		switch {
		case err != nil || ip == nil || !ip.IsLoopback():
			proxyError(w, http.StatusForbidden, "Only local requests are allowed")
		case origin || site:
			proxyError(w, http.StatusForbidden, "Browser requests are not allowed")
		case !ok || !key.matches(candidate):
			proxyError(w, http.StatusUnauthorized, "A proxy API key is required")
		default:
			next.ServeHTTP(w, r)
		}
	})
}

// proxyError writes a fixed message. The message needs no JSON escape.
func proxyError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	// The client can be gone; the status is already sent.
	_, _ = io.WriteString(w, `{"error":{"message":`+strconv.Quote(message)+`,"type":"api_error"},"type":"error"}`)
}

// listenProxy binds the loopback interface only.
func listenProxy(port uint16) (net.Listener, error) {
	return net.Listen("tcp4", "127.0.0.1:"+strconv.Itoa(int(port)))
}
