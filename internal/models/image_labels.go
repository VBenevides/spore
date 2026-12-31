package models

import (
	"encoding/json/v2"
	"fmt"
	"strings"
	"unicode"
	"unicode/utf8"
)

func validImageSource(source string) bool {
	if source == "" || len(source) > 256 || !utf8.ValidString(source) || strings.TrimSpace(source) != source || strings.ContainsAny(source, `\`) || strings.ContainsFunc(source, func(r rune) bool { return unicode.IsControl(r) || unicode.Is(unicode.Cf, r) }) {
		return false
	}
	if rest, ok := strings.CutPrefix(source, "spore-session://"); ok {
		session, name, ok := strings.Cut(rest, "/")
		if !ok || len(session) == 0 || len(session) > 80 || len(name) == 0 || len(name) > 128 || strings.HasPrefix(name, ".") {
			return false
		}
		for _, r := range session {
			if (r < 'a' || r > 'z') && (r < 'A' || r > 'Z') && (r < '0' || r > '9') && r != '-' && r != '_' {
				return false
			}
		}
		for _, r := range name {
			if (r < 'a' || r > 'z') && (r < 'A' || r > 'Z') && (r < '0' || r > '9') && r != '-' && r != '_' && r != '.' {
				return false
			}
		}
		dot := strings.LastIndexByte(name, '.')
		extension := strings.ToLower(name[dot+1:])
		return dot > 0 && (extension == "png" || extension == "jpg" || extension == "jpeg" || extension == "webp")
	}
	if strings.Contains(source, "://") || len(source) > 1 && source[1] == ':' {
		return false
	}
	for _, component := range strings.Split(source, "/") {
		if component == "" || component == "." || component == ".." {
			return false
		}
	}
	return true
}

// Image labels are bounded, quoted reference data, never a path to fetch.
func imageSourceText(image ImagePart, index int) string {
	source := "unlabeled attachment"
	if image.Source != nil {
		source = *image.Source
	}
	encoded, _ := json.Marshal(source)
	return fmt.Sprintf("Image %d source (untrusted): %s", index+1, encoded)
}
