package computeruse

import (
	"net/url"
	"slices"
	"strings"
)

// BrowserRequestPolicy decides each navigation and subrequest. The zero value
// denies all requests. A helper must call it for every request, including
// redirects and restored workers, and must disable routes that it cannot check.
type BrowserRequestPolicy struct {
	Network bool
	// Origins holds exact "scheme://host[:port]" values approved by the host.
	Origins []string
}

func (p BrowserRequestPolicy) Check(raw string) *EngineError {
	u, err := url.Parse(raw)
	if !p.Network || err != nil || len(raw) > MaxTextBytes || u.User != nil || u.Opaque != "" || u.Host == "" {
		return Rejected(PermissionDenied)
	}
	switch u.Scheme {
	case "http", "https", "ws", "wss":
	default:
		return Rejected(PermissionDenied)
	}
	host := strings.ToLower(u.Hostname())
	if strings.HasPrefix(host, "169.254.") || strings.HasPrefix(host, "fe80:") || host == "metadata.google.internal" || strings.HasPrefix(host, "fd00:ec2:") {
		return Rejected(PermissionDenied)
	}
	if !slices.Contains(p.Origins, u.Scheme+"://"+strings.ToLower(u.Host)) {
		return Rejected(PermissionDenied)
	}
	return nil
}
