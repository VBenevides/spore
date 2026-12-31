package models

import (
	"crypto/sha256"
	"encoding/hex"
	"testing"
)

func TestCredentialIdentityIsStableAndKeyed(t *testing.T) {
	for _, value := range []string{"", "test-token"} {
		first, second := NewSecret(value).Digest(), NewSecret(value).Digest()
		plain := sha256.Sum256([]byte(value))
		if len(first) != 64 || first != second || first == hex.EncodeToString(plain[:]) {
			t.Error("credential identity is not stable and keyed")
		}
		if first == NewSecret(value+"-different").Digest() {
			t.Error("different credentials shared an identity")
		}
	}
}
