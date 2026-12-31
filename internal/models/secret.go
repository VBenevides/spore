package models

import (
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
)

// Secret holds a credential. It prints as [REDACTED].
type Secret struct{ value string }

// NewSecret wraps a credential.
func NewSecret(value string) Secret { return Secret{value} }

// Expose returns the credential.
func (s Secret) Expose() string { return s.value }

// Credential identities are compared only inside this process. A private key
// prevents an exposed cache identity from becoming an offline guessing oracle.
var credentialIdentityKey = []byte(rand.Text())

// Digest is a process-local identity for compare-and-set refresh writes.
// It is not a password verifier or a persistent credential identifier.
func (s Secret) Digest() string {
	digest := hmac.New(sha256.New, credentialIdentityKey)
	// hash.Hash.Write is specified never to return an error.
	_, _ = digest.Write([]byte(s.value))
	return hex.EncodeToString(digest.Sum(nil))
}

// String implements fmt.Stringer.
func (s Secret) String() string { return "[REDACTED]" }

// GoString implements fmt.GoStringer.
func (s Secret) GoString() string { return "[REDACTED]" }

// MarshalText writes the credential for the store.
func (s Secret) MarshalText() ([]byte, error) { return []byte(s.value), nil }

// UnmarshalText reads a stored credential.
func (s *Secret) UnmarshalText(text []byte) error { s.value = string(text); return nil }
