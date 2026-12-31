// Optional parser-backed search through a host-installed ast-grep executable.

package sandbox

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/VBenevides/spore/internal/cleanup"
)

type astRequest struct {
	Path     string
	Pattern  string
	Language string
	Limit    int
}

func astExecutable(paths []string) (string, error) {
	for _, path := range paths {
		if info, err := os.Stat(path); err == nil && info.Mode().IsRegular() {
			return path, nil
		}
	}
	return "", failed("AST search requires a host-installed ast-grep executable; none was found in trusted system paths")
}

var astExecutablePaths = []string{
	"/usr/bin/ast-grep",
	"/usr/sbin/ast-grep",
	"/usr/local/bin/ast-grep",
}

func astInvoke(ctx, lifetime context.Context, executable, home, path, language string, matcher [2]string) (Output, error) {
	arguments := []string{
		"run",
		"--config", filepath.Join(home, "sgconfig.yml"),
		"--lang", language,
		matcher[0], matcher[1],
		"--json=stream",
		"--color=never",
		"--threads=1",
		"--no-ignore=parent",
		"--no-ignore=global",
		"--globs=!**/.git/**",
		"--globs=!**/.agent-work/**",
		"--globs=!**/target/**",
		"--globs=!**/node_modules/**",
		"--", path,
	}
	command := exec.Command(executable, arguments...)
	command.Dir = home
	command.Env = []string{"HOME=" + home, "TMPDIR=" + home, "PATH=/usr/bin:/bin"}
	output, err := supervise(ctx, lifetime, command, supervision{timeoutMS: 1500, visibleLimit: 48_000})
	if err != nil {
		return Output{}, err
	}
	if (output.ExitCode != 0 && output.ExitCode != 1) || output.Stderr != "" || output.Truncated {
		return Output{}, failed("AST search did not complete cleanly (exit " +
			itoa(output.ExitCode) + ", truncated " + boolText(output.Truncated) + "): " + output.Stderr)
	}
	return output, nil
}

func itoa(value int) string {
	if value == 0 {
		return "0"
	}
	negative := value < 0
	var digits [20]byte
	index := len(digits)
	n := uint64(value)
	if negative {
		n = uint64(-value)
	}
	for n > 0 {
		index--
		digits[index] = byte('0' + n%10)
		n /= 10
	}
	if negative {
		index--
		digits[index] = '-'
	}
	return string(digits[index:])
}

func boolText(value bool) string {
	if value {
		return "true"
	}
	return "false"
}

func astSearch(profile *Profile, request astRequest, ctx, lifetime context.Context) (Output, error) {
	if request.Pattern == "" || len(request.Pattern) > 4096 ||
		strings.ContainsRune(request.Pattern, 0) || request.Limit < 1 || request.Limit > 200 {
		return Output{}, denied("invalid AST pattern or result limit")
	}
	switch request.Language {
	case "rust", "python", "javascript", "typescript", "go", "json":
	default:
		return Output{}, denied("unsupported AST language; use rust, python, javascript, typescript, go, or json")
	}
	if ctx.Err() != nil || lifetime.Err() != nil {
		return Output{}, ErrCancelled
	}
	path, err := ResolvePath(profile, request.Path, false)
	if err != nil {
		return Output{}, err
	}
	executable, err := astExecutable(astExecutablePaths)
	if err != nil {
		return Output{}, err
	}
	home, err := privateDirectory(profile.Scratch, "spore-ast-")
	if err != nil {
		return Output{}, err
	}
	defer cleanup.RemoveAll(home)
	if err := os.WriteFile(filepath.Join(home, "sgconfig.yml"), nil, 0o600); err != nil {
		return Output{}, &Error{Kind: KindIO, Message: err.Error()}
	}
	syntax, err := astInvoke(ctx, lifetime, executable, home, path, request.Language, [2]string{"--kind", "ERROR"})
	if err != nil {
		return Output{}, err
	}
	if strings.TrimSpace(syntax.Stdout) != "" {
		return Output{}, failed("AST source contains parser ERROR nodes; repair the source or narrow the path")
	}
	output, err := astInvoke(ctx, lifetime, executable, home, path, request.Language, [2]string{"--pattern", request.Pattern})
	if err != nil {
		return Output{}, err
	}
	base := path
	if info, statErr := os.Stat(path); statErr != nil || !info.IsDir() {
		base = filepath.Dir(path)
	}
	type match struct {
		Path  string         `json:"path"`
		Range jsontext.Value `json:"range"`
		Text  string         `json:"text"`
	}
	matches := []match{}
	truncated := false
	bytes := 0
	for _, line := range strings.Split(output.Stdout, "\n") {
		if strings.TrimSpace(line) == "" {
			continue
		}
		var value map[string]jsontext.Value
		if utf8err := unmarshalString(line, &value); utf8err != nil {
			return Output{}, failed("invalid ast-grep response: " + utf8err.Error())
		}
		file, ok := jsonString(value["file"])
		if !ok {
			return Output{}, failed("ast-grep response lacks a file")
		}
		confirmed, err := ResolvePath(profile, file, false)
		if err != nil {
			return Output{}, err
		}
		relative, err := filepath.Rel(base, confirmed)
		if err != nil || relative == ".." || strings.HasPrefix(relative, "../") {
			return Output{}, denied("AST result is outside the requested root")
		}
		text, ok := jsonString(value["text"])
		if !ok {
			return Output{}, failed("ast-grep response lacks match text")
		}
		rng, present := value["range"]
		if !present || rng.Kind() != '{' {
			return Output{}, failed("ast-grep response lacks a range")
		}
		result := match{Path: filepath.ToSlash(relative), Range: rng, Text: text}
		encoded, marshalErr := json.Marshal(result, json.Deterministic(true))
		if marshalErr != nil {
			return Output{}, failed(marshalErr.Error())
		}
		bytes += len(encoded)
		if len(matches) == request.Limit || bytes > 40_000 {
			truncated = true
			break
		}
		matches = append(matches, result)
	}
	data, marshalErr := json.Marshal(map[string]any{
		"backend":    "ast-grep",
		"matching":   "parser_ast",
		"range_base": 0,
		"matches":    matches,
		"truncated":  truncated,
	}, json.Deterministic(true))
	if marshalErr != nil {
		return Output{}, failed(marshalErr.Error())
	}
	return Output{Stdout: string(data), Truncated: truncated}, nil
}

func unmarshalString(text string, target any) error {
	return json.Unmarshal(jsontext.Value(text), target)
}

func jsonString(value jsontext.Value) (string, bool) {
	if len(value) == 0 || value.Kind() != '"' {
		return "", false
	}
	var text string
	if json.Unmarshal(value, &text) != nil {
		return "", false
	}
	return text, true
}
