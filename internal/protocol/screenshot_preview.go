package protocol

import (
	"strings"

	"encoding/json/jsontext"
)

// ScreenshotPreview returns the session image that a screenshot answer names,
// for its tool card. The host sets this member; a page cannot.
func ScreenshotPreview(name, output string) []string {
	if name != "browser_use" && name != "computer_use" {
		return nil
	}
	label := strOr(field(jsontext.Value(output), "preview"), "")
	if !strings.HasPrefix(label, "spore-session://") {
		return nil
	}
	return []string{label}
}
