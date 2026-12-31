package policy

import (
	"errors"
	"io/fs"
	"os"
	"slices"
	"strconv"
	"strings"
	"unicode"
)

var githubHosts = []string{
	"github.com", "objects.githubusercontent.com", "raw.githubusercontent.com",
	"release-assets.githubusercontent.com", "codeload.github.com",
}

var uploadFlags = []string{
	"-d", "--data", "--data-ascii", "--data-binary", "--data-raw", "--data-urlencode",
	"-F", "--form", "--form-string", "-T", "--upload-file", "--json", "--post-data", "--post-file",
}

var interpreters = []string{"sh", "bash", "dash", "zsh", "python", "python3", "node", "deno", "ruby", "perl", "php", "lua"}

type downloadKind int

const (
	downloadNone downloadKind = iota
	downloadAllowed
	downloadAsk
	downloadUpload
	downloadDenied
)

func uploadReason(tokens []string) (string, bool) {
	for _, token := range tokens {
		if isUploadFlag(token) {
			return token + " sends data to the server", true
		}
	}
	for _, token := range tokens {
		if strings.HasPrefix(token, "--post-data") || strings.HasPrefix(token, "--post-file") ||
			strings.HasPrefix(token, "--method=") || token == "--method" {
			return "a wget post method sends data to the server", true
		}
	}
	for i, token := range tokens {
		next := ""
		if i+1 < len(tokens) {
			next = tokens[i+1]
		}
		if method, ok := requestMethod(token, next); ok && uploadingMethod(method) {
			return "a data method sends data to the server", true
		}
	}
	return "", false
}

func requestMethod(token, next string) (string, bool) {
	if value, ok := strings.CutPrefix(token, "--request="); ok {
		return value, true
	}
	if value, ok := strings.CutPrefix(token, "-X"); ok {
		if value == "" {
			return next, true
		}
		return value, true
	}
	return next, token == "--request"
}

func uploadingMethod(value string) bool {
	upper := []byte(value)
	for i, b := range upper {
		if 'a' <= b && b <= 'z' {
			upper[i] = b - 'a' + 'A'
		}
	}
	return value == "" || strings.HasPrefix(value, "-") || isURL(value) ||
		slices.Contains([]string{"POST", "PUT", "PATCH", "DELETE"}, string(upper))
}

func transferProblem(name string, tokens []string, url string) (string, bool) {
	if reason, ok := urlProblem(url); ok {
		return reason, true
	}
	follows := slices.ContainsFunc(tokens, func(token string) bool {
		return token == "-L" || token == "--location" || token == "--location-trusted"
	})
	if follows && !githubURL(url) {
		return "a redirect is allowed only for a GitHub download host", true
	}
	if name == "wget" {
		if limit, ok := redirectLimit(tokens); ok && limit > 5 && githubURL(url) {
			return "a GitHub redirect limit above five is blocked", true
		}
	}
	return "", false
}

// classifyDownload judges a curl or wget command for the download folder.
func classifyDownload(script, workspace, downloadDir string, spelling ...func(string) string) (downloadKind, string) {
	// A sandbox names the folders differently from the host.
	host := func(path string) string {
		for _, spell := range spelling {
			path = spell(path)
		}
		return path
	}
	command := strings.TrimSpace(script)
	tokens := downloadTokens(command)
	if len(tokens) == 0 {
		return downloadNone, ""
	}
	name := downloadName(tokens[0])
	if slices.Contains(interpreters, name) && len(tokens) > 1 && resolvesInside(host(tokens[1]), workspace, downloadDir) {
		return downloadAsk, ""
	}
	if name != "curl" && name != "wget" {
		return downloadNone, ""
	}
	if strings.ContainsAny(command, "|`") || strings.Contains(command, "$(") {
		return downloadDenied, "a download that feeds a pipe is blocked"
	}
	if reason, ok := uploadReason(tokens); ok {
		return downloadUpload, reason
	}
	at := slices.IndexFunc(tokens, isURL)
	if at < 0 {
		return downloadDenied, "a download command needs one literal URL"
	}
	if reason, ok := transferProblem(name, tokens, tokens[at]); ok {
		return downloadDenied, reason
	}
	target, ok := outputTarget(name, tokens)
	switch {
	case !ok:
		return downloadDenied, "a download must name an output inside " + lossy(downloadDir)
	case resolvesInside(host(target), workspace, downloadDir):
		return downloadAllowed, ""
	default:
		return downloadDenied, "a download must write inside " + lossy(downloadDir)
	}
}

func downloadName(token string) string {
	return strings.Trim(commandBasename(token), `'"`)
}

func isURL(token string) bool {
	return strings.HasPrefix(token, "http://") || strings.HasPrefix(token, "https://") ||
		strings.HasPrefix(token, "ftp://")
}

func isUploadFlag(token string) bool {
	for _, flag := range uploadFlags {
		if token == flag || strings.HasPrefix(token, flag+"=") {
			return true
		}
	}
	return strings.HasPrefix(token, "-") && !strings.HasPrefix(token, "--") && len(token) > 2 &&
		strings.Contains(token[1:], "d")
}

func cutScheme(url string) (string, bool) {
	for _, scheme := range []string{"https://", "http://", "ftp://"} {
		if rest, ok := strings.CutPrefix(url, scheme); ok {
			return rest, true
		}
	}
	return url, false
}

func urlProblem(url string) (string, bool) {
	rest, _ := cutScheme(url)
	authority, _, _ := strings.Cut(rest, "/")
	switch {
	case strings.Contains(authority, "@"):
		return "a URL with user information is blocked", true
	case strings.Contains(url, "?"):
		return "a URL with a query string is blocked", true
	case strings.Contains(url, "#"):
		return "a URL with a fragment is blocked", true
	case authority == "" || strings.ContainsFunc(authority, unicode.IsSpace):
		return "a URL without a host is blocked", true
	}
	return "", false
}

func githubURL(url string) bool {
	rest, ok := cutScheme(url)
	if !ok {
		return false
	}
	authority, _, _ := strings.Cut(rest, "/")
	host, _, _ := strings.Cut(authority, ":")
	return slices.Contains(githubHosts, host)
}

func redirectLimit(tokens []string) (uint64, bool) {
	parse := func(text string) (uint64, bool) {
		n, err := strconv.ParseUint(strings.TrimPrefix(text, "+"), 10, 32)
		return n, err == nil
	}
	for i, token := range tokens {
		if value, ok := strings.CutPrefix(token, "--max-redirect="); ok {
			return parse(value)
		}
		if token == "--max-redirect" || token == "-t" {
			if i+1 < len(tokens) {
				return parse(tokens[i+1])
			}
			return 0, false
		}
	}
	return 0, false
}

func outputTarget(name string, tokens []string) (string, bool) {
	flags := []string{"-o", "--output", "-O", "--output-document", "-P", "--directory-prefix"}
	for i, token := range tokens {
		if (token == "-O" || token == "--output-document") && name != "wget" {
			return "", false
		}
		if slices.Contains(flags, token) {
			if i+1 < len(tokens) {
				return tokens[i+1], true
			}
			return "", false
		}
		for _, prefix := range []string{"--output=", "--output-document=", "--directory-prefix="} {
			if value, ok := strings.CutPrefix(token, prefix); ok {
				return value, true
			}
		}
	}
	return "", false
}

func resolvesInside(text, workspace, downloadDir string) bool {
	if text == "" || strings.HasPrefix(text, "-") {
		return false
	}
	var parts []string
	for _, part := range components(joinPath(workspace, text)) {
		switch part {
		case ".":
		case "..":
			if len(parts) > 0 && parts[len(parts)-1] != "/" {
				parts = parts[:len(parts)-1]
			}
		default:
			parts = append(parts, part)
		}
	}
	cleaned := fromComponents(parts)
	return hasPathPrefix(cleaned, downloadDir) && confinedToFolder(cleaned, downloadDir)
}

func confinedToFolder(target, downloadDir string) bool {
	info, err := os.Lstat(downloadDir)
	if err != nil {
		return errors.Is(err, fs.ErrNotExist)
	}
	if !info.IsDir() {
		return false
	}
	relative, ok := stripPathPrefix(target, downloadDir)
	if !ok {
		return false
	}
	current := downloadDir
	for _, part := range components(relative) {
		current = joinPath(current, part)
		info, err := os.Lstat(current)
		if err != nil {
			return errors.Is(err, fs.ErrNotExist)
		}
		if info.Mode()&fs.ModeSymlink != 0 {
			return false
		}
	}
	return true
}

// downloadTokens splits on white space and removes simple quotes.
func downloadTokens(command string) []string {
	var tokens []string
	var current strings.Builder
	var quote rune
	flush := func() {
		if current.Len() > 0 {
			tokens = append(tokens, current.String())
			current.Reset()
		}
	}
	for _, c := range command {
		switch {
		case quote != 0 && c == quote:
			quote = 0
		case quote != 0:
			current.WriteRune(c)
		case c == '\'' || c == '"':
			quote = c
		case unicode.IsSpace(c):
			flush()
		default:
			current.WriteRune(c)
		}
	}
	flush()
	return tokens
}
