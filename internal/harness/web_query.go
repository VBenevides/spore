package harness

import (
	"strings"
	"unicode"
)

// directWebQuery distinguishes a complete page URL from search terms before
// any transport runs. URL failures must never fall back to term search.
func directWebQuery(input string) (bool, error) {
	text := strings.TrimSpace(input)
	if text == "" || strings.ContainsFunc(input, unicode.IsControl) {
		return false, questionDenied("invalid web query")
	}
	lower := strings.ToLower(text)
	urlInput := strings.Contains(text, "://")
	for _, prefix := range []string{"https:", "http:", "file:", "ftp:", "data:", "javascript:", "mailto:"} {
		urlInput = urlInput || strings.HasPrefix(lower, prefix)
	}
	if !urlInput {
		if len(input) > 512 {
			return false, questionDenied("search terms exceed the 512-byte limit")
		}
		return false, nil
	}
	if strings.ContainsFunc(text, unicode.IsSpace) {
		return false, questionDenied("provide one complete HTTPS URL without search terms or instructions")
	}
	if _, err := admitURL(input); err != nil {
		return false, err
	}
	return true, nil
}
