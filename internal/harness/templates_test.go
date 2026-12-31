package harness

import (
	"crypto/sha256"
	"fmt"
	"testing"
)

// Each embedded template must retain the captured reference bytes.
func TestTemplatesMatchReference(t *testing.T) {
	for name, fixture := range map[string]struct{ text, sha256 string }{
		"request-feature.md": {requestFeatureTemplate, "03fdce74dcbeb3ed7a920979cafaf3a781293655f8a72d6a406f1f33a752946e"},
		"request-bugfix.md":  {requestBugfixTemplate, "445b04e108d6db41802bf53958a6cfee8affafa236b5e79278d04e5d4d6b7d26"},
	} {
		if got := fmt.Sprintf("%x", sha256.Sum256([]byte(fixture.text))); got != fixture.sha256 {
			t.Errorf("%s: got %s, want %s", name, got, fixture.sha256)
		}
	}
}
