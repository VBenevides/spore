package harness

import "testing"

// Rust's URL parser turns these spellings into loopback or private addresses.
func TestMCPResourceURIRefusesOtherAddressSpellings(t *testing.T) {
	for _, uri := range []string{
		"http://127.1/x", "http://0x7f.0.0.1/x", "http://0177.0.0.1/x", "http://10.1./x",
		"http://１２７.０.０.１/x", "http://127。0。0。1/x", "http://ｌｏｃａｌｈｏｓｔ/x", "http:127.1",
		`http://127.0.0.1\@example.com/x`, `http://localhost\x`,
	} {
		if mcpValidateResourceURI(uri) == nil {
			t.Error("accepted", uri)
		}
	}
	for _, uri := range []string{"https://example.com/x", "https://bücher.example/x", "https://8.8.8.8/x"} {
		if err := mcpValidateResourceURI(uri); err != nil {
			t.Error(uri, err)
		}
	}
}
