// Ignore files, with the rules of the Rust ignore crate for a walk that reads
// no file above its root and no user configuration.

package sandbox

import (
	"io"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/policy"
)

type ignoreRule struct {
	match             func(string) bool
	negated, onlyDirs bool
}

// ignoreFile holds the rules of one file. A path is relative to directory.
type ignoreFile struct {
	directory string
	rules     []ignoreRule
}

// check gives the answer of the last rule that matches.
func (f *ignoreFile) check(path string, isDir bool) (ignored, found bool) {
	if len(f.rules) == 0 {
		return false, false
	}
	relative := strings.TrimPrefix(strings.TrimPrefix(path, f.directory), "/")
	for i := len(f.rules) - 1; i >= 0; i-- {
		if rule := f.rules[i]; (!rule.onlyDirs || isDir) && rule.match(relative) {
			return !rule.negated, true
		}
	}
	return false, false
}

func (f *ignoreFile) addLine(line string) {
	if strings.HasPrefix(line, "#") {
		return
	}
	if !strings.HasSuffix(line, `\ `) {
		line = strings.TrimRightFunc(line, unicode.IsSpace)
	}
	if line == "" {
		return
	}
	var rule ignoreRule
	absolute := false
	if strings.HasPrefix(line, `\!`) || strings.HasPrefix(line, `\#`) {
		line = line[1:]
		absolute = strings.HasPrefix(line, "/")
	} else {
		line, rule.negated = strings.CutPrefix(line, "!")
		line, absolute = strings.CutPrefix(line, "/")
	}
	if trimmed, ok := strings.CutSuffix(line, "/"); ok {
		rule.onlyDirs = true
		line = strings.TrimSuffix(trimmed, `\`)
	}
	actual := line
	if !absolute && !strings.Contains(line, "/") && line != "**" && !strings.HasPrefix(line, "**/") {
		actual = "**/" + actual
	}
	if strings.HasSuffix(actual, "/**") {
		actual += "/*"
	}
	match, err := policy.IgnoreMatcher(actual)
	if err != nil {
		return
	}
	rule.match = match
	f.rules = append(f.rules, rule)
}

// readIgnoreFile reads the rules of a file. A missing or special file has none.
func readIgnoreFile(directory, path string) ignoreFile {
	out := ignoreFile{directory: directory}
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
	if err != nil {
		return out
	}
	defer cleanup.Close(file)
	if info, err := file.Stat(); err != nil || !info.Mode().IsRegular() {
		return out
	}
	data, err := io.ReadAll(file)
	if err != nil {
		return out
	}
	text := strings.TrimPrefix(string(data), "\ufeff")
	for line := range strings.Lines(text) {
		if trimmed, ok := strings.CutSuffix(line, "\n"); ok {
			line = strings.TrimSuffix(trimmed, "\r")
		}
		if !utf8.ValidString(line) {
			break
		}
		out.addLine(line)
	}
	return out
}

// gitCommonDir gives the directory that holds info/exclude.
func gitCommonDir(directory string) (string, bool) {
	dotGit := filepath.Join(directory, ".git")
	info, err := os.Stat(dotGit)
	if err != nil || info.IsDir() {
		return dotGit, true
	}
	firstLine := func(path string) (string, bool) {
		data, err := os.ReadFile(path)
		if err != nil || len(data) == 0 {
			return "", false
		}
		line, _, _ := strings.Cut(string(data), "\n")
		return strings.TrimSuffix(line, "\r"), true
	}
	line, ok := firstLine(dotGit)
	real, found := strings.CutPrefix(line, "gitdir: ")
	if !ok || !found {
		return "", false
	}
	common, ok := firstLine(join(real, "commondir"))
	if !ok {
		return "", false
	}
	if strings.HasPrefix(common, ".") {
		return join(real, common), true
	}
	return common, true
}

// The kinds of ignore file, the strongest first.
const (
	dotIgnore = iota
	gitIgnore
	gitExclude
	ignoreKinds
)

// ignoreScope holds the rules of one directory and of its parents in the walk.
type ignoreScope struct {
	parent *ignoreScope
	files  [ignoreKinds]ignoreFile
}

func newIgnoreScope(parent *ignoreScope, directory string, names map[string]bool) *ignoreScope {
	scope := &ignoreScope{parent: parent}
	if names[".ignore"] {
		scope.files[dotIgnore] = readIgnoreFile(directory, directory+"/.ignore")
	}
	if names[".gitignore"] {
		scope.files[gitIgnore] = readIgnoreFile(directory, directory+"/.gitignore")
	}
	if names[".git"] {
		if common, ok := gitCommonDir(directory); ok {
			scope.files[gitExclude] = readIgnoreFile(directory, join(common, "info/exclude"))
		}
	}
	return scope
}

// ignored asks the nearest file of each kind that has a matching rule.
func (s *ignoreScope) ignored(path string, isDir bool) bool {
	for kind := range ignoreKinds {
		for scope := s; scope != nil; scope = scope.parent {
			if ignored, found := scope.files[kind].check(path, isDir); found {
				return ignored
			}
		}
	}
	return false
}
