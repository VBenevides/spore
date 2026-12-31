package documents

// A small ordered XML tree for bounded package members.

import (
	"bytes"
	"encoding/xml"
	"io"
	"slices"
	"strings"
	"unicode/utf8"
)

const maxXMLDepth = 256

// node is an element, or a text when name is empty.
type node struct {
	name     string
	text     string
	attrs    map[string]string
	children []*node
}

func (n *node) attr(name string) string { return n.attrs[name] }

func (n *node) elements() func(func(int, *node) bool) {
	return func(yield func(int, *node) bool) {
		i := 0
		for _, child := range n.children {
			if child.name != "" {
				if !yield(i, child) {
					return
				}
				i++
			}
		}
	}
}

func (n *node) child(name string) *node {
	for _, child := range n.children {
		if child.name == name {
			return child
		}
	}
	return nil
}

// normalizeAttributes turns literal white space in quoted attribute values into
// spaces, as XML requires. The Go decoder does not do it.
func normalizeAttributes(data []byte) []byte {
	out := slices.Clone(data)
	for i := 0; i < len(out); i++ {
		if out[i] != '<' {
			continue
		}
		skipped := false
		for _, pair := range [][2]string{{"<!--", "-->"}, {"<![CDATA[", "]]>"}, {"<?", "?>"}} {
			if bytes.HasPrefix(out[i:], []byte(pair[0])) {
				end := bytes.Index(out[i+len(pair[0]):], []byte(pair[1]))
				if end < 0 {
					return out
				}
				i, skipped = i+len(pair[0])+end+len(pair[1])-1, true
				break
			}
		}
		if skipped {
			continue
		}
		quote := byte(0)
		for i++; i < len(out) && (quote != 0 || out[i] != '>'); i++ {
			switch c := out[i]; {
			case quote == 0 && (c == '"' || c == '\''):
				quote = c
			case c == quote:
				quote = 0
			case quote != 0 && (c == '\t' || c == '\n' || c == '\r'):
				if c == '\r' && i+1 < len(out) && out[i+1] == '\n' {
					out = slices.Delete(out, i, i+1)
				}
				out[i] = ' '
			}
		}
	}
	return out
}

func localName(name xml.Name) string { return name.Local[strings.LastIndexByte(name.Local, ':')+1:] }

// parseXML builds the tree of local names. It refuses a DTD, unknown entities,
// a second root, and deep nesting.
func parseXML(data []byte) (*node, error) {
	if !utf8.Valid(data) {
		return nil, ErrInvalidXML
	}
	data = bytes.TrimPrefix(data, []byte("\ufeff"))
	decoder := xml.NewDecoder(bytes.NewReader(normalizeAttributes(data)))
	var root *node
	var stack []*node
	var open []xml.Name
	for {
		token, err := decoder.RawToken()
		if err == io.EOF {
			break
		}
		if err != nil {
			return nil, ErrInvalidXML
		}
		switch t := token.(type) {
		case xml.Directive:
			return nil, ErrInvalidXML
		case xml.StartElement:
			n := &node{name: localName(t.Name), attrs: make(map[string]string, len(t.Attr))}
			seen := map[xml.Name]bool{}
			for _, a := range t.Attr {
				if _, repeated := n.attrs[localName(a.Name)]; repeated || seen[a.Name] {
					return nil, ErrInvalidXML
				}
				seen[a.Name] = true
				n.attrs[localName(a.Name)] = a.Value
			}
			switch {
			case len(stack) > 0:
				parent := stack[len(stack)-1]
				parent.children = append(parent.children, n)
			case root != nil:
				return nil, ErrInvalidXML
			default:
				root = n
			}
			if len(stack) >= maxXMLDepth {
				return nil, ErrInvalidXML
			}
			stack, open = append(stack, n), append(open, t.Name)
		case xml.EndElement:
			if len(open) == 0 || open[len(open)-1] != t.Name {
				return nil, ErrInvalidXML
			}
			stack, open = stack[:len(stack)-1], open[:len(open)-1]
		case xml.CharData:
			if len(stack) == 0 {
				if len(bytes.TrimSpace(t)) > 0 {
					return nil, ErrInvalidXML
				}
				continue
			}
			parent := stack[len(stack)-1]
			parent.children = append(parent.children, &node{text: string(t)})
		}
	}
	if root == nil || len(stack) != 0 {
		return nil, ErrInvalidXML
	}
	return root, nil
}

// validateXML checks each XML member of a package. It is less strict than
// parseXML: two prefixes can give the same local name.
func validateXML(data []byte) error {
	if !utf8.Valid(data) {
		return ErrInvalidXML
	}
	decoder := xml.NewDecoder(bytes.NewReader(bytes.TrimPrefix(data, []byte("\ufeff"))))
	var open []xml.Name
	roots := 0
	for {
		token, err := decoder.RawToken()
		if err == io.EOF {
			break
		}
		if err != nil {
			return ErrInvalidXML
		}
		switch t := token.(type) {
		case xml.Directive:
			return ErrInvalidXML
		case xml.StartElement:
			if len(open) == 0 {
				roots++
			}
			if len(open) >= maxXMLDepth {
				return ErrInvalidXML
			}
			seen := make(map[xml.Name]bool, len(t.Attr))
			for _, a := range t.Attr {
				if seen[a.Name] {
					return ErrInvalidXML
				}
				seen[a.Name] = true
			}
			open = append(open, t.Name)
		case xml.EndElement:
			if len(open) == 0 || open[len(open)-1] != t.Name {
				return ErrInvalidXML
			}
			open = open[:len(open)-1]
		case xml.CharData:
			if len(open) == 0 && len(bytes.TrimSpace(t)) > 0 {
				return ErrInvalidXML
			}
		}
	}
	if roots != 1 || len(open) != 0 {
		return ErrInvalidXML
	}
	return nil
}

// stripDeclaration removes the XML declaration. The Rust release ignored its
// version and encoding name, and the Go decoder rejects some of them.
func stripDeclaration(data []byte) []byte {
	text := bytes.TrimPrefix(data, []byte("\ufeff"))
	if len(text) > 5 && string(text[:5]) == "<?xml" && strings.IndexByte(" \t\r\n", text[5]) >= 0 {
		if declaration, rest, ok := bytes.Cut(text, []byte("?>")); ok && utf8.Valid(declaration) {
			return rest
		}
	}
	return data
}
