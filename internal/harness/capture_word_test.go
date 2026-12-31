package harness

import (
	"strings"
	"testing"
)

func TestMentionsCapture(t *testing.T) {
	for _, text := range []string{
		"", "p", "ca", "captur", "capture", "CAPTURE", "Capture Expired", "xxpxxcaPture", "apcapture",
		"the private raw capture is unavailable", "recapture", "c apture", "cap\nture",
		strings.Repeat("p", 100) + "capture", strings.Repeat("P", 100),
	} {
		want := strings.Contains(strings.ToLower(text), "capture")
		if got := mentionsCapture(text); got != want {
			t.Error(text, got)
		}
	}
}
