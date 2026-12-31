package policy

import (
	"net/netip"
	"os"
	"slices"
	"strconv"
	"strings"
)

// RequiresDownloadApproval reports a script that can start a download tool.
func RequiresDownloadApproval(script string) bool { return downloadScript(script, 0) }

func downloadWord(word string) bool {
	literal := strings.NewReplacer(`\`, "", "'", "", `"`, "").Replace(word)
	return oneOf(commandBasename(literal), "curl", "wget", "aria2c", "http", "https")
}

func downloadLiteral(text string) bool {
	return slices.ContainsFunc(strings.FieldsFunc(text, func(c rune) bool {
		return !isAlphanumeric(c) && !strings.ContainsRune("_-/.", c)
	}), downloadWord)
}

func downloadScript(script string, depth int) bool {
	if depth > maxShellDepth {
		return downloadLiteral(script)
	}
	tree, ok := parseShell(script)
	if !ok {
		return downloadLiteral(script)
	}
	found := false
	_ = walkShell(tree.top(), func(node shellNode, _ *shellNode) error {
		if node.kind() != "command" {
			return nil
		}
		info, ok := commandInfoOf(node)
		if !ok {
			return nil
		}
		name := ""
		if len(info.tokens) > 0 {
			name = commandBasename(info.tokens[0])
			found = found || downloadWord(name)
		}
		if inner, ok := shellScript(info.tokens); ok && !found {
			found = downloadScript(inner, depth+1)
		}
		if name == "sudo" || name == "xargs" || opaqueInterpreter(info.tokens) {
			found = found || slices.ContainsFunc(info.tokens[min(1, len(info.tokens)):], downloadLiteral)
		}
		return nil
	})
	return found || ((tree.root.HasError() || !tree.complete) && downloadLiteral(script))
}

const maxLoopbackCommand = 4096

var (
	curlLoopbackFlags = []string{
		"-s", "-sS", "-Ss", "--silent", "-S", "--show-error", "-i", "--include", "-I", "--head", "-f",
		"--fail", "--fail-with-body", "--compressed", "--no-progress-meter", "--globoff", "-4", "-6",
		"--raw", "--path-as-is", "-v", "--verbose",
	}
	curlLoopbackValues = []string{"-m", "--max-time", "--max-filesize", "-0"}
	wgetLoopbackFlags  = []string{
		"-q", "--quiet", "-S", "--server-response", "--spider", "--no-progress", "-4", "-6", "-v",
		"--verbose", "-nv", "--no-verbose",
	}
	wgetLoopbackValues = []string{"-t", "--tries", "-T", "--timeout", "--max-redirect"}
)

// LoopbackDownload reports one plain curl or wget command to this machine.
func LoopbackDownload(script string) bool {
	proxy := slices.ContainsFunc([]string{
		"http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
	}, func(name string) bool { return os.Getenv(name) != "" })
	return loopbackDownload(script, proxy)
}

func loopbackDownload(script string, proxy bool) bool {
	command := strings.TrimSpace(script)
	if proxy || command == "" || len(command) > maxLoopbackCommand {
		return false
	}
	tree, ok := parseShell(command)
	if !ok || !tree.complete || tree.root.HasError() {
		return false
	}
	var statements []shellNode
	for _, child := range tree.top().children() {
		if child.node.IsNamed() {
			statements = append(statements, child)
		}
	}
	if len(statements) != 1 {
		return false
	}
	node := statements[0]
	if node.kind() != "command" || node.node.StartByte() != 0 || int(node.node.EndByte()) != len(command) {
		return false
	}
	rewrites := false
	_ = walkShell(tree.top(), func(child shellNode, _ *shellNode) error {
		rewrites = rewrites || oneOf(child.kind(), "redirect", "herestring_redirect", "heredoc_redirect",
			"redirected_statement", "pipeline", "list", "subshell", "command_substitution",
			"process_substitution", "expansion", "simple_expansion", "variable_name",
			"variable_assignment", "arithmetic_expansion")
		return nil
	})
	if rewrites {
		return false
	}
	var words []string
	for _, child := range node.children() {
		if !child.node.IsNamed() {
			continue
		}
		if !oneOf(child.kind(), "word", "number", "raw_string", "string", "command_name", "concatenation") {
			return false
		}
		words = append(words, literalShellText(child))
	}
	if len(words) == 0 {
		return false
	}
	tool := commandBasename(words[0])
	return (tool == "curl" || tool == "wget") && loopbackTransfer(tool, words)
}

func loopbackTransfer(tool string, words []string) bool {
	flags, values := wgetLoopbackFlags, wgetLoopbackValues
	if tool == "curl" {
		flags, values = curlLoopbackFlags, curlLoopbackValues
	}
	urls, redirectBound := 0, false
	for index := 1; index < len(words); {
		word := words[index]
		next, hasNext := "", index+1 < len(words)
		if hasNext {
			next = words[index+1]
		}
		maxRedirect := func(flag string) bool { return tool == "wget" && flag == "--max-redirect" }
		if tool == "curl" && (word == "-w" || word == "--write-out" || strings.HasPrefix(word, "--write-out=")) {
			format, used := strings.CutPrefix(word, "--write-out=")
			count := 1
			if !used {
				if !hasNext {
					return false
				}
				format, count = next, 2
			}
			if format != "%{http_code}" && format != `\nHTTP %{http_code}\n` {
				return false
			}
			index += count
			continue
		}
		if rest, ok := strings.CutPrefix(word, "-"); ok {
			if flag, value, ok := strings.Cut(rest, "="); ok {
				if !allDigits(value) {
					return false
				}
				flag = "-" + flag
				if maxRedirect(flag) {
					redirectBound = value == "0"
				} else if !slices.Contains(values, flag) {
					return false
				}
				index++
				continue
			}
		}
		if strings.HasPrefix(word, "-") && word != "-" {
			if slices.Contains(flags, word) {
				if maxRedirect(word) {
					redirectBound = true
				}
				index++
				continue
			}
			if !hasNext || !slices.Contains(values, word) || !allDigits(next) {
				return false
			}
			if maxRedirect(word) {
				redirectBound = next == "0"
			}
			index += 2
			continue
		}
		if !loopbackURL(word) {
			return false
		}
		urls++
		index++
	}
	return urls > 0 && (tool == "curl" || redirectBound)
}

func loopbackURL(text string) bool {
	rest, ok := strings.CutPrefix(text, "http://")
	if !ok {
		rest, ok = strings.CutPrefix(text, "https://")
	}
	if !ok || strings.Contains(rest, "@") {
		return false
	}
	authority := rest
	if at := strings.IndexAny(rest, "/?#"); at >= 0 {
		authority = rest[:at]
	}
	if authority == "" {
		return false
	}
	var host, port string
	var hasPort bool
	if inner, ok := strings.CutPrefix(authority, "["); ok {
		var tail string
		if host, tail, ok = strings.Cut(inner, "]"); !ok {
			return false
		}
		if port, hasPort = strings.CutPrefix(tail, ":"); !hasPort && tail != "" {
			return false
		}
	} else {
		host, port, hasPort = strings.Cut(authority, ":")
	}
	if hasPort {
		if _, err := strconv.ParseUint(strings.TrimPrefix(port, "+"), 10, 16); err != nil {
			return false
		}
	}
	// Rust has no zones and does not treat a mapped IPv4 address as loopback.
	address, err := netip.ParseAddr(host)
	return err == nil && address.Zone() == "" && !address.Is4In6() && address.IsLoopback()
}
