package policy

import (
	"strings"
	"sync"
	"unicode/utf8"

	ts "github.com/odvcencio/gotreesitter"
	"github.com/odvcencio/gotreesitter/grammars"
)

// maxParseBytes limits the memory of one parse. The library default allows
// 2 GiB. A parse that stops here is incomplete, and the guard denies it.
const maxParseBytes = 256 << 20

// shellTree is one parsed Bash script.
type shellTree struct {
	source   string
	language *ts.Language
	root     *ts.Node
	// complete is false when the parser stopped before the end of the script.
	// Commands can then be absent from the tree.
	complete bool
}

type shellNode struct {
	tree *shellTree
	node *ts.Node
}

func parseShell(script string) (tree *shellTree, ok bool) {
	defer func() {
		if recover() != nil {
			tree, ok = nil, false
		}
	}()
	language := grammars.BashLanguage()
	parser := ts.NewParser(language)
	parser.SetMemoryBudgetBytes(maxParseBytes)
	parsed, err := parser.Parse([]byte(script))
	if err != nil || parsed == nil || parsed.RootNode() == nil {
		return nil, false
	}
	return &shellTree{script, language, parsed.RootNode(), !parsed.ParseStoppedEarly()}, true
}

var loadShellParser = sync.OnceFunc(func() { parseShell("true") })

// WarmShellParser loads the Bash grammar and its tables in the background. The
// first parse of a process takes tens of milliseconds, and a turn can do that
// work while it waits for the model. A check never depends on this call.
func WarmShellParser() { go loadShellParser() }

func (t *shellTree) top() shellNode { return shellNode{t, t.root} }

func (n shellNode) kind() string { return n.node.Type(n.tree.language) }

func (n shellNode) text() string {
	start, end := int(n.node.StartByte()), int(n.node.EndByte())
	if start > end || end > len(n.tree.source) || !utf8.ValidString(n.tree.source[start:end]) {
		return ""
	}
	return n.tree.source[start:end]
}

func (n shellNode) children() []shellNode {
	out := make([]shellNode, 0, n.node.ChildCount())
	for i := range n.node.ChildCount() {
		out = append(out, shellNode{n.tree, n.node.Child(i)})
	}
	return out
}

func (n shellNode) childrenByField(name string) []shellNode {
	var out []shellNode
	for i := range n.node.ChildCount() {
		if n.node.FieldNameForChild(i, n.tree.language) == name {
			out = append(out, shellNode{n.tree, n.node.Child(i)})
		}
	}
	return out
}

// walkShell visits each node before its children. parent is nil at the root.
func walkShell(root shellNode, visit func(node shellNode, parent *shellNode) error) error {
	type entry struct {
		node   shellNode
		parent *shellNode
	}
	stack := []entry{{node: root}}
	for len(stack) > 0 {
		current := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if err := visit(current.node, current.parent); err != nil {
			return err
		}
		children := current.node.children()
		parent := current.node
		for i := len(children) - 1; i >= 0; i-- {
			stack = append(stack, entry{children[i], &parent})
		}
	}
	return nil
}

func literalShellText(n shellNode) string {
	text := n.text()
	var prefix, suffix string
	switch n.kind() {
	case "raw_string":
		prefix, suffix = "'", "'"
	case "string":
		prefix, suffix = `"`, `"`
	case "ansi_c_string":
		prefix, suffix = "$'", "'"
	default:
		return text
	}
	if inner, ok := strings.CutPrefix(text, prefix); ok {
		if inner, ok := strings.CutSuffix(inner, suffix); ok {
			return inner
		}
	}
	return text
}
