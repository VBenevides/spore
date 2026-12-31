package policy

import (
	"slices"
	"strings"
)

// This file has the rules about command words. It does not use the file system.

const maxShellDepth = 16

func oneOf(value string, set ...string) bool { return slices.Contains(set, value) }

func normalizeWhitespace(text string) string { return strings.Join(strings.Fields(text), " ") }

func commandBasename(name string) string { return name[strings.LastIndexByte(name, '/')+1:] }

type commandInfo struct {
	original  string
	unwrapped string
	tokens    []string
}

func commandInfoOf(node shellNode) (commandInfo, bool) {
	names := node.childrenByField("name")
	if len(names) == 0 {
		return commandInfo{}, false
	}
	name := literalShellText(names[0])
	if name == "" {
		return commandInfo{}, false
	}
	tokens := []string{name}
	for _, child := range node.children() {
		if child.node == names[0].node || !child.node.IsNamed() ||
			oneOf(child.kind(), "variable_assignment", "file_redirect", "herestring_redirect", "subshell") {
			continue
		}
		if token := literalShellText(child); token != "" {
			tokens = append(tokens, token)
		}
	}
	tokens = unwrapTokens(tokens)
	return commandInfo{normalizeWhitespace(node.text()), strings.Join(tokens, " "), tokens}, true
}

func isAssignment(token string) bool {
	name, _, ok := strings.Cut(token, "=")
	if !ok || name == "" || ('0' <= name[0] && name[0] <= '9') {
		return false
	}
	for _, c := range name {
		if c != '_' && !isASCIIAlnum(c) {
			return false
		}
	}
	return true
}

func isASCIIAlnum(c rune) bool {
	return ('0' <= c && c <= '9') || ('a' <= c && c <= 'z') || ('A' <= c && c <= 'Z')
}

func allDigits(text string) bool {
	return strings.IndexFunc(text, func(c rune) bool { return c < '0' || c > '9' }) < 0
}

func wrapperOptionTakesValue(wrapper, option string) bool {
	if strings.Contains(option, "=") {
		return false
	}
	switch wrapper {
	case "env":
		return oneOf(option, "-u", "--unset", "-C", "--chdir", "-S", "--split-string")
	case "nice":
		return oneOf(option, "-n", "--adjustment")
	case "time":
		return oneOf(option, "-f", "--format", "-o", "--output")
	case "stdbuf":
		return oneOf(option, "-i", "-o", "-e", "--input", "--output", "--error")
	}
	return false
}

func wrappedCommandStart(wrapper string, tokens []string) int {
	index := 1
	for index < len(tokens) {
		token := tokens[index]
		switch {
		case token == "--":
			return index + 1
		case isAssignment(token):
			index++
		case strings.HasPrefix(token, "-") && token != "-":
			if wrapperOptionTakesValue(wrapper, token) && index+1 < len(tokens) {
				index++
			}
			index++
		default:
			return index
		}
	}
	return index
}

func unwrapTokens(tokens []string) []string {
	for range maxShellDepth {
		if len(tokens) < 2 {
			break
		}
		wrapper := commandBasename(tokens[0])
		if !oneOf(wrapper, "env", "nice", "time", "command", "nohup", "stdbuf") {
			break
		}
		index := wrappedCommandStart(wrapper, tokens)
		if index >= len(tokens) {
			break
		}
		tokens = tokens[index:]
	}
	return tokens
}

func isShell(name string) bool { return oneOf(name, "bash", "sh", "dash", "zsh", "ksh") }

func shortOptionContainsC(token string) bool {
	if !strings.HasPrefix(token, "-") || strings.HasPrefix(token, "--") || len(token) <= 2 ||
		!strings.Contains(token[1:], "c") {
		return false
	}
	return strings.IndexFunc(token[1:], func(c rune) bool { return !isASCIIAlnum(c) || c <= '9' }) < 0
}

// shellScript returns the script of "sh -c script".
func shellScript(tokens []string) (string, bool) {
	if len(tokens) == 0 || !isShell(commandBasename(tokens[0])) {
		return "", false
	}
	for index := 1; index < len(tokens); index++ {
		token := tokens[index]
		if token == "--" || token == "-" || !strings.HasPrefix(token, "-") {
			break
		}
		if token == "-c" || shortOptionContainsC(token) {
			if index+1 < len(tokens) {
				return tokens[index+1], true
			}
			break
		}
		if oneOf(token, "-o", "+o", "--rcfile", "--init-file") {
			index++
		}
	}
	return "", false
}

func xargsOptionTakesValue(option string) bool {
	return !strings.Contains(option, "=") && oneOf(option, "-n", "-L", "-P", "-s", "-I", "-d", "-E", "-a",
		"--max-args", "--max-lines", "--max-procs", "--max-chars", "--replace", "--delimiter", "--eof", "--arg-file")
}

func xargsInner(tokens []string) ([]string, bool) {
	if len(tokens) == 0 || commandBasename(tokens[0]) != "xargs" {
		return nil, false
	}
	index := 1
	for index < len(tokens) {
		token := tokens[index]
		if token == "--" {
			index++
			break
		}
		if token == "-" || !strings.HasPrefix(token, "-") {
			break
		}
		index++
		if xargsOptionTakesValue(token) && index < len(tokens) {
			index++
		}
	}
	return tokens[index:], true
}

func hasInPlace(tokens []string) bool {
	for _, token := range tokens[min(1, len(tokens)):] {
		if strings.HasPrefix(token, "-i") || strings.HasPrefix(token, "--in-place") {
			return true
		}
		if !strings.HasPrefix(token, "--") && strings.HasPrefix(token, "-") && strings.Contains(token[1:], "i") {
			return true
		}
	}
	return false
}

func opaqueInterpreter(tokens []string) bool {
	if len(tokens) == 0 {
		return false
	}
	name := commandBasename(tokens[0])
	if name == "perl" && hasInPlace(tokens) {
		return false
	}
	switch name {
	case "python", "python3", "node", "nodejs", "ruby", "php", "lua", "perl":
		return slices.ContainsFunc(tokens[1:], func(a string) bool {
			return !strings.HasPrefix(a, "-") || oneOf(a, "-c", "-e", "-m")
		})
	case "bash", "sh", "zsh", "dash", "fish":
		return slices.ContainsFunc(tokens[1:], func(a string) bool { return !strings.HasPrefix(a, "-") })
	}
	return false
}

func gitGlobalOptionTakesValue(option string) bool {
	return oneOf(option, "-C", "-c", "--git-dir", "--work-tree", "--namespace")
}

func gitOptionTakesValue(option string) bool {
	return oneOf(option, "-m", "--message", "-c", "--author", "--date", "--grep", "-S", "-G",
		"--format", "--pretty", "-n", "--max-count", "--since", "--until", "--before", "--after")
}

func gitAccess(tokens []string) Access {
	for index := 1; index < len(tokens); index++ {
		token := tokens[index]
		if token == "--" {
			continue
		}
		if strings.HasPrefix(token, "-") {
			if gitGlobalOptionTakesValue(token) {
				index++
			}
			continue
		}
		if oneOf(token, "status", "diff", "log", "show", "rev-parse", "grep", "blame", "ls-files",
			"ls-tree", "cat-file", "describe", "shortlog", "reflog", "branch", "remote", "tag",
			"whatchanged", "show-ref") {
			return Read
		}
		return Write
	}
	return Read
}

// destructiveGit returns the form of a git command that destroys work.
func destructiveGit(tokens []string) (string, bool) {
	if len(tokens) == 0 || commandBasename(tokens[0]) != "git" {
		return "", false
	}
	index := 1
	for index < len(tokens) {
		token := tokens[index]
		if token == "--" {
			index++
			break
		}
		if !strings.HasPrefix(token, "-") {
			break
		}
		if gitGlobalOptionTakesValue(token) {
			index++
		}
		index++
	}
	if index >= len(tokens) {
		return "", false
	}
	arguments := tokens[index+1:]
	var destructive bool
	switch tokens[index] {
	case "stash":
		action := ""
		if at := slices.IndexFunc(arguments, func(a string) bool { return !strings.HasPrefix(a, "-") }); at >= 0 {
			action = arguments[at]
		}
		destructive = !oneOf(action, "list", "show", "pop", "apply")
	case "reset":
		destructive = slices.Contains(arguments, "--hard")
	case "clean":
		destructive = slices.ContainsFunc(arguments, func(a string) bool {
			return a == "--force" || (strings.HasPrefix(a, "-") && !strings.HasPrefix(a, "--") && strings.Contains(a[1:], "f"))
		})
	case "checkout":
		destructive = slices.Contains(arguments, "--")
	case "restore":
		destructive = true
	}
	if !destructive {
		return "", false
	}
	return strings.Join(tokens[index:], " "), true
}

func ignoresPathArguments(name string) bool {
	return oneOf(name, "pwd", "true", "false", "echo", "printf", "date", "whoami", "uname", "which", "command")
}

func readsFileOperands(name string) bool {
	return oneOf(name, "cat", "head", "tail", "wc", "rg", "grep", "awk", "less", "more", "sort", "uniq",
		"cut", "tr", "find", "ls", "stat", "file", "diff", "cmp", "md5sum", "sha1sum", "sha256sum",
		"sha512sum", "strings", "tree", "sed", "perl", "git", "python", "python3", "bash", "sh", "dash",
		"zsh", "ksh", "node", "ruby", "php", "source", ".", "pytest", "go", "test", "[", "touch", "mkdir",
		"rm", "rmdir", "mv", "cp", "ln", "install", "truncate", "tee", "chmod", "chown", "chgrp")
}

func writesFiles(name string) bool {
	return oneOf(name, "touch", "mkdir", "rm", "rmdir", "mv", "cp", "ln", "install", "truncate", "tee",
		"dd", "chmod", "chown", "chgrp")
}

func knownPathCommand(name string) bool { return readsFileOperands(name) || writesFiles(name) }

func commandAccess(name string, tokens []string) Access {
	switch {
	case writesFiles(name), (name == "sed" || name == "perl") && hasInPlace(tokens):
		return Write
	case name == "git":
		return gitAccess(tokens)
	}
	return Read
}

func readOnlyShellCommand(tokens []string) bool {
	if len(tokens) == 0 {
		return false
	}
	name := commandBasename(tokens[0])
	if ignoresPathArguments(name) {
		return true
	}
	if name == "git" {
		return gitAccess(tokens) == Read
	}
	return oneOf(name, "basename", "cat", "comm", "cut", "df", "diff", "dirname", "du", "file", "grep",
		"head", "join", "less", "ls", "more", "nl", "od", "paste", "pwd", "readlink", "realpath", "rg",
		"sort", "stat", "tail", "tr", "tree", "uniq", "wc", "xxd") && commandAccess(name, tokens) == Read
}

func shellContextCommand(name string) bool {
	return oneOf(name, "cd", "pushd", "source", ".", "eval", "bash", "sh", "dash", "zsh", "ksh",
		"python", "python3", "node", "ruby", "perl", "php", "go")
}

// patternIndex is the position of the search pattern of grep-like commands.
func patternIndex(name string, tokens []string) int {
	if !oneOf(name, "grep", "rg", "ag", "ack") {
		return -1
	}
	for index := 1; index < len(tokens); index++ {
		token := tokens[index]
		if option, ok := strings.CutPrefix(token, "--"); ok {
			if strings.HasPrefix(option, "regexp=") || strings.HasPrefix(option, "file=") ||
				option == "regexp" || option == "file" {
				return -1
			}
			continue
		}
		if shorts, ok := strings.CutPrefix(token, "-"); ok {
			if strings.HasPrefix(shorts, "e") || strings.HasPrefix(shorts, "f") {
				return -1
			}
			continue
		}
		return index
	}
	return -1
}

func targetDirectory(name string, tokens []string) (int, string, bool) {
	if !oneOf(name, "cp", "mv", "ln", "install") {
		return 0, "", false
	}
	for index := 1; index < len(tokens); index++ {
		token := tokens[index]
		if token == "--" {
			break
		}
		if token == "-t" || token == "--target-directory" {
			if index+1 < len(tokens) {
				return index + 1, tokens[index+1], true
			}
			break
		}
		if value, ok := strings.CutPrefix(token, "--target-directory="); ok {
			return index, value, true
		}
		if value, ok := strings.CutPrefix(token, "-t"); ok && value != "" {
			return index, value, true
		}
	}
	return 0, "", false
}

func pathToken(token string, fileOperand bool) bool {
	if token == "" || strings.HasPrefix(token, "-") {
		return false
	}
	return fileOperand || strings.Contains(token, "/") || strings.HasPrefix(token, ".") || strings.HasPrefix(token, "~")
}

func pathCandidates(name string, tokens []string) []string {
	fileOperand := readsFileOperands(name)
	expression := patternIndex(name, tokens)
	target, _, hasTarget := targetDirectory(name, tokens)
	var out []string
	skipNext := false
	for index := 1; index < len(tokens); index++ {
		token := tokens[index]
		skipped := skipNext
		skipNext = false
		if skipped || index == expression || (hasTarget && index == target) {
			continue
		}
		if token == "--" || token == "-" || (name == "git" && index == 1) {
			continue
		}
		if strings.HasPrefix(token, "-") {
			skipNext = name == "git" && gitOptionTakesValue(token)
			continue
		}
		if pathToken(token, fileOperand) {
			out = append(out, token)
		}
	}
	return out
}

func isNullDevice(value string) bool { return strings.TrimSpace(value) == "/dev/null" }

func isFileDescriptor(value string) bool {
	value = strings.TrimSpace(value)
	if value == "" || value == "-" || allDigits(value) {
		return true
	}
	rest, ok := strings.CutPrefix(value, "&")
	return ok && allDigits(rest)
}

// stripDynamic removes expansions. $HOME becomes the home directory.
func stripDynamic(token, home string, hasHome bool) string {
	chars := []rune(token)
	var out strings.Builder
	i := 0
	for i < len(chars) {
		c := chars[i]
		i++
		switch c {
		case '`':
			for i < len(chars) {
				i++
				if chars[i-1] == '`' {
					break
				}
			}
		case '$':
			var name string
			switch {
			case i < len(chars) && chars[i] == '{':
				i++
				start := i
				for i < len(chars) && chars[i] != '}' {
					i++
				}
				name = string(chars[start:i])
				if i < len(chars) {
					i++
				}
			case i < len(chars) && chars[i] == '(':
				i++
				for depth := 1; i < len(chars) && depth > 0; i++ {
					switch chars[i] {
					case '(':
						depth++
					case ')':
						depth--
					}
				}
				continue
			default:
				start := i
				for i < len(chars) && (isASCIIAlnum(chars[i]) || chars[i] == '_') {
					i++
				}
				name = string(chars[start:i])
			}
			if name == "HOME" && hasHome {
				out.WriteString(lossy(home))
			}
		default:
			out.WriteRune(c)
		}
	}
	return out.String()
}
