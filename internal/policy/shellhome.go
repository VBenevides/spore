package policy

import (
	"errors"
	"slices"
	"strings"
	"unicode/utf8"
)

// ExpandTilde replaces "~" words with the quoted home of the user, because the
// sandbox has another HOME. A script with broken syntax stays unchanged.
// ExpandTilde replaces each leading tilde of a path word with home.
func ExpandTilde(script, home string) (string, error) {
	switch {
	case !strings.HasPrefix(home, "/"):
		return "", errors.New("user home must be absolute")
	case !utf8.ValidString(home):
		return "", errors.New("user home must be UTF-8")
	case strings.ContainsRune(home, 0):
		return "", errors.New("user home contains NUL")
	}
	tree, ok := parseShell(script)
	if !ok {
		return "", errors.New("shell parser unavailable")
	}
	if !tree.complete || tree.root.HasError() {
		return script, nil
	}
	type entry struct {
		node, parent shellNode
	}
	var positions []int
	pending := []entry{{node: tree.top()}}
	var substitutions func(shellNode)
	substitutions = func(node shellNode) {
		for _, child := range node.children() {
			switch {
			case !child.node.IsNamed() || child.kind() == "raw_string":
			case child.kind() == "command_substitution":
				pending = append(pending, entry{child, node})
			default:
				substitutions(child)
			}
		}
	}
	for len(pending) > 0 {
		current := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		node, parent := current.node, current.parent
		switch node.kind() {
		case "raw_string", "ansi_c_string", "comment", "heredoc_body":
			continue
		case "string":
			substitutions(node)
			continue
		case "word":
			text := node.text()
			eligible := parent.node == nil || parent.kind() != "concatenation" ||
				(parent.node.StartByte() == node.node.StartByte() &&
					(strings.HasPrefix(text, "~/") || parent.node.EndByte() == node.node.EndByte()))
			if eligible && (text == "~" || strings.HasPrefix(text, "~/")) {
				positions = append(positions, int(node.node.StartByte()))
			}
		}
		for _, child := range node.children() {
			if child.node.IsNamed() {
				pending = append(pending, entry{child, node})
			}
		}
	}
	slices.Sort(positions)
	quoted := "'" + strings.ReplaceAll(home, "'", `'\''`) + "'"
	output := script
	for _, position := range slices.Backward(slices.Compact(positions)) {
		output = output[:position] + quoted + output[position+1:]
	}
	return output, nil
}
