package policy

import (
	"slices"
	"strings"
	"unicode"
)

// This file finds the literal paths of a small Python script. It refuses every
// script that it cannot prove.

var scriptModules = []string{"json", "re", "pathlib", "textwrap", "collections", "datetime", "math", "itertools"}

var scriptDenied = []string{
	"eval", "exec", "compile", "getattr", "setattr", "delattr", "globals", "locals", "vars",
	"input", "breakpoint", "os", "sys", "subprocess", "socket", "shutil", "io", "builtins",
	"importlib", "ctypes", "opener", "resolve", "absolute", "expanduser", "home", "cwd",
	"parents", "parent", "glob", "rglob", "iterdir", "walk", "scandir", "listdir", "joinpath",
	"with_name", "with_stem", "with_suffix", "symlink_to", "hardlink_to", "link_to", "chr",
	"bytes", "bytearray", "memoryview", "format", "join", "PosixPath", "PurePath",
	"PurePosixPath", "WindowsPath", "PureWindowsPath",
}

type scriptKind int

const (
	scriptEnd scriptKind = iota
	scriptIdent
	scriptLiteral
	scriptPunct
	scriptNewline
)

type scriptToken struct {
	kind scriptKind
	text string
}

type scriptTokens []scriptToken

func (t scriptTokens) at(i int) scriptToken {
	if i < len(t) {
		return t[i]
	}
	return scriptToken{}
}

func (t scriptTokens) punct(i int, c string) bool {
	return t.at(i).kind == scriptPunct && t.at(i).text == c
}

func scriptString(chars []rune, start int) (string, int, bool) {
	quote := chars[start]
	if start > 0 && (isAlphanumeric(chars[start-1]) || chars[start-1] == '_') {
		return "", 0, false
	}
	if start+2 < len(chars) && chars[start+1] == quote && chars[start+2] == quote {
		return "", 0, false
	}
	var value strings.Builder
	index := start + 1
	for index < len(chars) {
		c := chars[index]
		index++
		switch c {
		case quote:
			return value.String(), index, true
		case '\n':
			return "", 0, false
		case '\\':
			if index >= len(chars) {
				return "", 0, false
			}
			switch next := chars[index]; next {
			case 'n':
				value.WriteByte('\n')
			case 't':
				value.WriteByte('\t')
			case 'r':
				value.WriteByte('\r')
			case '\\', '\'', '"':
				value.WriteRune(next)
			default:
				return "", 0, false
			}
			index++
		default:
			value.WriteRune(c)
		}
	}
	return "", 0, false
}

func scriptTokenize(script string) (scriptTokens, bool) {
	chars := []rune(script)
	word := func(c rune) bool { return isAlphanumeric(c) || c == '_' }
	var tokens scriptTokens
	for index := 0; index < len(chars); {
		switch current := chars[index]; {
		case current == '\n' || current == ';':
			tokens = append(tokens, scriptToken{kind: scriptNewline})
			index++
		case current == '#':
			for index < len(chars) && chars[index] != '\n' {
				index++
			}
		case current == '\'' || current == '"':
			value, next, ok := scriptString(chars, index)
			if !ok {
				return nil, false
			}
			tokens = append(tokens, scriptToken{scriptLiteral, value})
			index = next
		case current == '\\' || current == '/':
			return nil, false
		case unicode.IsSpace(current):
			index++
		case word(current):
			start := index
			for index < len(chars) && word(chars[index]) {
				index++
			}
			tokens = append(tokens, scriptToken{scriptIdent, string(chars[start:index])})
		default:
			tokens = append(tokens, scriptToken{scriptPunct, string(current)})
			index++
		}
	}
	return tokens, true
}

func (t scriptTokens) dotted(index int) (string, int, bool) {
	if t.at(index).kind != scriptIdent {
		return "", 0, false
	}
	root := t[index].text
	index++
	for t.punct(index, ".") {
		if t.at(index+1).kind != scriptIdent {
			return "", 0, false
		}
		index += 2
	}
	return root, index, true
}

func (t scriptTokens) plainImport(index int) (int, bool) {
	for {
		root, next, ok := t.dotted(index)
		if !ok || !slices.Contains(scriptModules, root) {
			return 0, false
		}
		if !t.punct(next, ",") {
			return next, true
		}
		index = next + 1
	}
}

func (t scriptTokens) fromImport(index int) (int, bool) {
	root, index, ok := t.dotted(index)
	if !ok || !slices.Contains(scriptModules, root) || t.at(index) != (scriptToken{scriptIdent, "import"}) {
		return 0, false
	}
	for index++; index < len(t); index++ {
		switch token := t[index]; {
		case token.kind == scriptNewline:
			return index, true
		case token.kind == scriptIdent && token.text != "as":
		case token.kind == scriptPunct && strings.Contains(",()*", token.text):
		default:
			return 0, false
		}
	}
	return index, true
}

func (t scriptTokens) literalArguments(open int, keywords bool, paths *[]string) (int, bool) {
	if !t.punct(open, "(") {
		return 0, false
	}
	index, first := open+1, true
	for {
		switch token := t.at(index); {
		case token.kind == scriptPunct && token.text == ")" && !first:
			return index + 1, true
		case token.kind == scriptLiteral:
			*paths = append(*paths, token.text)
			index++
		case token.kind == scriptIdent && keywords && !first && t.punct(index+1, "=") && t.at(index+2).kind == scriptLiteral:
			index += 3
		default:
			return 0, false
		}
		first = false
		switch {
		case t.punct(index, ","):
			index++
			if t.punct(index, ")") {
				return index + 1, true
			}
		case t.punct(index, ")"):
			return index + 1, true
		default:
			return 0, false
		}
	}
}

func literalScriptPaths(script string) ([]string, bool) {
	if len(script) > 16*1024 {
		return nil, false
	}
	tokens, ok := scriptTokenize(script)
	if !ok {
		return nil, false
	}
	var paths []string
	for index := 0; index < len(tokens); {
		token := tokens[index]
		if token.kind != scriptIdent {
			index++
			continue
		}
		switch name := token.text; {
		case name == "import":
			index, ok = tokens.plainImport(index + 1)
		case name == "from":
			index, ok = tokens.fromImport(index + 1)
		case name == "as" || strings.Contains(name, "__") || slices.Contains(scriptDenied, name):
			ok = false
		case name == "open" || name == "Path" || name == "replace" || name == "rename":
			index, ok = tokens.literalArguments(index+1, name == "open", &paths)
		default:
			index++
		}
		if !ok {
			return nil, false
		}
	}
	return paths, true
}
