package policy

import (
	"os"
	"path/filepath"
	"strings"
	"unicode"
	"unicode/utf8"
)

// The guard must treat path text as Rust std::path does. path/filepath
// cleans ".." textually, which is wrong when a component is a symlink.

// components splits a path as Rust Path::components does on Unix.
func components(path string) []string {
	var out []string
	if strings.HasPrefix(path, "/") {
		out = append(out, "/")
	}
	for i, part := range strings.Split(path, "/") {
		if part == "" || (part == "." && (i != 0 || len(out) != 0)) {
			continue
		}
		out = append(out, part)
	}
	return out
}

func fromComponents(parts []string) string {
	if len(parts) > 0 && parts[0] == "/" {
		return "/" + strings.Join(parts[1:], "/")
	}
	return strings.Join(parts, "/")
}

// hasPathPrefix compares whole components.
func hasPathPrefix(path, prefix string) bool {
	whole, base := components(path), components(prefix)
	if len(base) > len(whole) {
		return false
	}
	for i := range base {
		if whole[i] != base[i] {
			return false
		}
	}
	return true
}

func stripPathPrefix(path, prefix string) (string, bool) {
	if !hasPathPrefix(path, prefix) {
		return "", false
	}
	return fromComponents(components(path)[len(components(prefix)):]), true
}

// pathSuffixes returns each shorter tail of a path, shortest first.
func pathSuffixes(path string) []string {
	parts := components(path)
	lowest := 0
	if len(parts) > 0 && parts[0] == "/" {
		lowest = 1
	}
	var out []string
	for i := len(parts) - 1; i >= lowest; i-- {
		out = append(out, strings.Join(parts[i:], "/"))
	}
	return out
}

// joinPath appends without cleaning.
func joinPath(base, path string) string {
	switch {
	case strings.HasPrefix(path, "/") || base == "":
		return path
	case strings.HasSuffix(base, "/"):
		return base + path
	default:
		return base + "/" + path
	}
}

func parentPath(path string) (string, bool) {
	parts := components(path)
	if len(parts) == 0 || (len(parts) == 1 && parts[0] == "/") {
		return "", false
	}
	return fromComponents(parts[:len(parts)-1]), true
}

func fileName(path string) (string, bool) {
	parts := components(path)
	if len(parts) == 0 {
		return "", false
	}
	switch last := parts[len(parts)-1]; last {
	case "/", ".", "..":
		return "", false
	default:
		return last, true
	}
}

func lexicalNormalize(path string) string {
	var out []string
	for _, part := range components(path) {
		switch part {
		case ".":
		case "..":
			switch {
			case len(out) == 0:
				out = append(out, "..")
			case out[len(out)-1] != "/":
				out = out[:len(out)-1]
			default:
				// Rust PathBuf::pop fails at the root, so ".." is pushed.
				out = append(out, "..")
			}
		default:
			out = append(out, part)
		}
	}
	return fromComponents(out)
}

func canonicalize(path string) (string, error) {
	if path == "" {
		return "", os.ErrNotExist
	}
	if !strings.HasPrefix(path, "/") {
		cwd, err := os.Getwd()
		if err != nil {
			return "", err
		}
		path = joinPath(cwd, path)
	}
	return filepath.EvalSymlinks(path)
}

func pathExists(path string) bool {
	_, err := os.Stat(path)
	return err == nil
}

// canonicalizeBest resolves the longest part of a path that exists. The second
// result is true when something is there but does not resolve.
func canonicalizeBest(path string) (string, bool) {
	if resolved, err := canonicalize(path); err == nil {
		return resolved, false
	}
	_, err := os.Lstat(path)
	brokenLink := err == nil
	ancestor := path
	var suffix []string
	for !pathExists(ancestor) {
		name, ok := fileName(ancestor)
		if !ok {
			break
		}
		suffix = append(suffix, name)
		parent, ok := parentPath(ancestor)
		if !ok {
			break
		}
		ancestor = parent
	}
	base, err := canonicalize(ancestor)
	if err != nil {
		base = lexicalNormalize(ancestor)
	}
	for i := len(suffix) - 1; i >= 0; i-- {
		base = joinPath(base, suffix[i])
	}
	return lexicalNormalize(base), brokenLink
}

func absolutePath(path string) string {
	if strings.HasPrefix(path, "/") {
		return path
	}
	cwd, err := os.Getwd()
	if err != nil {
		return path
	}
	return joinPath(cwd, path)
}

// lossy makes a path safe to match and to show.
func lossy(text string) string {
	if utf8.ValidString(text) {
		return text
	}
	return string([]rune(text))
}

// quoteRust formats text as Rust {:?} does, so reasons read the same.
func quoteRust(text string) string {
	var out strings.Builder
	out.WriteByte('"')
	for _, r := range text {
		switch r {
		case '\n':
			out.WriteString(`\n`)
		case '\r':
			out.WriteString(`\r`)
		case '\t':
			out.WriteString(`\t`)
		case 0:
			out.WriteString(`\0`)
		case '\\', '"':
			out.WriteByte('\\')
			out.WriteRune(r)
		default:
			if unicode.IsPrint(r) {
				out.WriteRune(r)
			} else {
				out.WriteString(`\u{` + hexRune(r) + `}`)
			}
		}
	}
	out.WriteByte('"')
	return out.String()
}

func hexRune(r rune) string {
	const digits = "0123456789abcdef"
	out := []byte{digits[r&15]}
	for r >>= 4; r > 0; r >>= 4 {
		out = append([]byte{digits[r&15]}, out...)
	}
	return string(out)
}

// isAlphanumeric follows Rust char::is_alphanumeric.
func isAlphanumeric(r rune) bool {
	return unicode.IsLetter(r) || unicode.IsNumber(r) || unicode.Is(unicode.Other_Alphabetic, r)
}

// HasPathPrefix reports that path is prefix or is below it, by components.
func HasPathPrefix(path, prefix string) bool { return hasPathPrefix(path, prefix) }
