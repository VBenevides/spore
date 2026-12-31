package sandbox

import (
	"strconv"
	"strings"
)

func quote(text string) string { return strconv.Quote(text) }

// components splits a path as Rust does: empty and "." parts do not count.
func components(path string) []string {
	parts := strings.Split(path, "/")
	out := parts[:0]
	for _, part := range parts {
		if part != "" && part != "." {
			out = append(out, part)
		}
	}
	return out
}

// stripPrefix returns the part of path below root. It compares whole names and
// keeps "..".
func stripPrefix(path, root string) (string, bool) {
	if strings.HasPrefix(path, "/") != strings.HasPrefix(root, "/") {
		return "", false
	}
	full, base := components(path), components(root)
	if len(base) > len(full) {
		return "", false
	}
	for i, part := range base {
		if full[i] != part {
			return "", false
		}
	}
	return strings.Join(full[len(base):], "/"), true
}

func within(path, root string) bool {
	_, ok := stripPrefix(path, root)
	return ok
}

// join appends a relative path. It does not resolve "..".
func join(base, relative string) string {
	switch {
	case relative == "":
		return base
	case strings.HasPrefix(relative, "/"):
		return relative
	}
	return strings.TrimSuffix(base, "/") + "/" + relative
}
