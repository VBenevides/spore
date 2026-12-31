package tui

import (
	"path/filepath"
	"strings"
)

// markdownImage recognizes an image on its own line. Inline code, prose, and
// incomplete streaming destinations stay ordinary Markdown text.
func markdownImage(line string) (string, bool) {
	after, ok := strings.CutPrefix(strings.TrimSpace(line), "![")
	if !ok {
		return "", false
	}
	end, length, ok := linkBounds(after)
	if !ok || end+2+length+1 != len(after) {
		return "", false
	}
	return strings.Trim(strings.TrimSpace(after[end+2:end+2+length]), "<>"), true
}

// markdownImageLabel keeps previews inside the workspace or current session.
// Absolute workspace paths become relative labels. URLs are never fetched.
func markdownImageLabel(place imagePlace, target string) (string, bool) {
	label := target
	if filepath.IsAbs(label) {
		if place.workspace == "" {
			return "", false
		}
		var err error
		label, err = filepath.Rel(place.workspace, label)
		if err != nil {
			return "", false
		}
	} else if hasURIScheme(label) && !strings.HasPrefix(label, sessionImageLabel) {
		return "", false
	}
	file, ok := resolveImage(place, label)
	if !ok {
		return "", false
	}
	root := place.workspace
	if strings.HasPrefix(label, sessionImageLabel) {
		root = place.session
	}
	root, err := filepath.EvalSymlinks(root)
	if err != nil {
		return "", false
	}
	canonical, err := filepath.EvalSymlinks(file)
	if err != nil {
		return "", false
	}
	relative, err := filepath.Rel(root, canonical)
	if err != nil || !filepath.IsLocal(relative) || relative == "." {
		return "", false
	}
	return label, true
}
