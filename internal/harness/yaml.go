// YAML and JSON conversion for configuration files.
package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"math/big"
	"strconv"
	"strings"

	"go.yaml.in/yaml/v3"
)

func yamlToJSON(data []byte) ([]byte, error) {
	decoder := yaml.NewDecoder(bytes.NewReader(data))
	var document yaml.Node
	if err := decoder.Decode(&document); err != nil {
		return nil, err
	}
	var extra yaml.Node
	if err := decoder.Decode(&extra); err == nil {
		return nil, errors.New("multiple YAML documents")
	}
	if len(document.Content) == 0 {
		return []byte("null"), nil
	}
	var out bytes.Buffer
	active := map[*yaml.Node]bool{}
	if err := writeYAMLNodeJSON(&out, document.Content[0], active); err != nil {
		return nil, err
	}
	return out.Bytes(), nil
}

func writeYAMLNodeJSON(out *bytes.Buffer, node *yaml.Node, active map[*yaml.Node]bool) error {
	if node == nil {
		return errors.New("empty YAML node")
	}
	if node.Kind == yaml.AliasNode {
		if node.Alias == nil || active[node.Alias] {
			return errors.New("invalid YAML alias")
		}
		return writeYAMLNodeJSON(out, node.Alias, active)
	}
	switch node.Kind {
	case yaml.MappingNode:
		if len(node.Content)%2 != 0 {
			return errors.New("invalid YAML mapping")
		}
		active[node] = true
		defer delete(active, node)
		out.WriteByte('{')
		seen := map[string]bool{}
		for i := 0; i < len(node.Content); i += 2 {
			key := node.Content[i]
			if key.Kind == yaml.AliasNode && key.Alias != nil {
				key = key.Alias
			}
			if key.Kind != yaml.ScalarNode || key.ShortTag() != "!!str" {
				return errors.New("YAML object keys must be strings")
			}
			if seen[key.Value] {
				return errors.New("duplicate YAML key")
			}
			seen[key.Value] = true
			if i > 0 {
				out.WriteByte(',')
			}
			encoded, err := json.Marshal(key.Value, json.Deterministic(true))
			if err != nil {
				return err
			}
			out.Write(encoded)
			out.WriteByte(':')
			if err := writeYAMLNodeJSON(out, node.Content[i+1], active); err != nil {
				return err
			}
		}
		out.WriteByte('}')
	case yaml.SequenceNode:
		active[node] = true
		defer delete(active, node)
		out.WriteByte('[')
		for i, item := range node.Content {
			if i > 0 {
				out.WriteByte(',')
			}
			if err := writeYAMLNodeJSON(out, item, active); err != nil {
				return err
			}
		}
		out.WriteByte(']')
	case yaml.ScalarNode:
		return writeYAMLScalarJSON(out, node)
	default:
		return errors.New("unsupported YAML node")
	}
	return nil
}

func writeYAMLScalarJSON(out *bytes.Buffer, node *yaml.Node) error {
	switch node.ShortTag() {
	case "!!null":
		out.WriteString("null")
	case "!!bool":
		var value bool
		if err := node.Decode(&value); err != nil {
			return err
		}
		if value {
			out.WriteString("true")
		} else {
			out.WriteString("false")
		}
	case "!!int":
		text, err := yamlIntJSON(node.Value)
		if err != nil {
			return err
		}
		out.WriteString(text)
	case "!!float":
		text, err := yamlFloatJSON(node.Value)
		if err != nil {
			return err
		}
		out.WriteString(text)
	case "!!timestamp":
		encoded, err := json.Marshal(node.Value, json.Deterministic(true))
		if err != nil {
			return err
		}
		out.Write(encoded)
	case "!!str":
		encoded, err := json.Marshal(node.Value, json.Deterministic(true))
		if err != nil {
			return err
		}
		out.Write(encoded)
	default:
		// YAML merge keys and application tags have no JSON value meaning.
		return errors.New("unsupported YAML tag")
	}
	return nil
}

func yamlIntJSON(value string) (string, error) {
	text := strings.ReplaceAll(strings.TrimSpace(value), "_", "")
	if text == "" {
		return "", errors.New("empty YAML integer")
	}
	sign := ""
	if text[0] == '+' || text[0] == '-' {
		if text[0] == '-' {
			sign = "-"
		}
		text = text[1:]
	}
	base := 10
	if len(text) > 2 {
		switch strings.ToLower(text[:2]) {
		case "0x":
			base, text = 16, text[2:]
		case "0o":
			base, text = 8, text[2:]
		case "0b":
			base, text = 2, text[2:]
		}
	}
	number := new(big.Int)
	if _, ok := number.SetString(text, base); !ok {
		return "", errors.New("invalid YAML integer")
	}
	if sign == "-" {
		number.Neg(number)
	}
	return number.String(), nil
}

func yamlFloatJSON(value string) (string, error) {
	text := strings.ReplaceAll(strings.TrimSpace(value), "_", "")
	lower := strings.ToLower(text)
	if strings.Contains(lower, "inf") || strings.Contains(lower, "nan") {
		return "", errors.New("non-finite YAML number")
	}
	if _, err := strconv.ParseFloat(text, 64); err != nil {
		return "", err
	}
	text = strings.TrimPrefix(text, "+")
	negative := strings.HasPrefix(text, "-")
	if negative {
		text = text[1:]
	} else if text == "" {
		return "", errors.New("empty YAML number")
	}
	if strings.HasPrefix(text, ".") {
		text = "0" + text
	}
	if base, exponent, found := strings.Cut(text, "e"); found {
		if !strings.Contains(base, ".") {
			base += ".0"
		}
		text = base + "e" + exponent
	} else if base, exponent, found := strings.Cut(text, "E"); found {
		if !strings.Contains(base, ".") {
			base += ".0"
		}
		text = base + "E" + exponent
	} else if !strings.Contains(text, ".") {
		text += ".0"
	}
	if strings.HasSuffix(text, ".") {
		text += "0"
	}
	if negative {
		text = "-" + text
	}
	return text, nil
}

func jsonToYAML(data []byte) ([]byte, error) {
	decoder := jsontext.NewDecoder(bytes.NewReader(data))
	node, err := jsonTokenToYAML(decoder)
	if err != nil {
		return nil, err
	}
	document := &yaml.Node{Kind: yaml.DocumentNode, Content: []*yaml.Node{node}}
	var out bytes.Buffer
	encoder := yaml.NewEncoder(&out)
	encoder.SetIndent(2)
	if err := encoder.Encode(document); err != nil {
		return nil, err
	}
	if err := encoder.Close(); err != nil {
		return nil, err
	}
	return out.Bytes(), nil
}

func jsonTokenToYAML(decoder *jsontext.Decoder) (*yaml.Node, error) {
	token, err := decoder.ReadToken()
	if err != nil {
		return nil, err
	}
	switch token.Kind() {
	case '{':
		node := &yaml.Node{Kind: yaml.MappingNode, Tag: "!!map"}
		for decoder.PeekKind() != '}' {
			key, err := decoder.ReadToken()
			if err != nil {
				return nil, err
			}
			keyText := key.String()
			value, err := jsonTokenToYAML(decoder)
			if err != nil {
				return nil, err
			}
			node.Content = append(node.Content,
				&yaml.Node{Kind: yaml.ScalarNode, Tag: "!!str", Value: keyText}, value)
		}
		if _, err := decoder.ReadToken(); err != nil {
			return nil, err
		}
		return node, nil
	case '[':
		node := &yaml.Node{Kind: yaml.SequenceNode, Tag: "!!seq"}
		for decoder.PeekKind() != ']' {
			value, err := jsonTokenToYAML(decoder)
			if err != nil {
				return nil, err
			}
			node.Content = append(node.Content, value)
		}
		if _, err := decoder.ReadToken(); err != nil {
			return nil, err
		}
		return node, nil
	case 'n':
		return &yaml.Node{Kind: yaml.ScalarNode, Tag: "!!null", Value: "null"}, nil
	case 't', 'f':
		return &yaml.Node{Kind: yaml.ScalarNode, Tag: "!!bool", Value: token.String()}, nil
	case '"':
		return &yaml.Node{Kind: yaml.ScalarNode, Tag: "!!str", Value: token.String()}, nil
	case '0':
		tag := "!!int"
		text := token.String()
		if strings.ContainsAny(text, ".eE") {
			tag = "!!float"
		}
		return &yaml.Node{Kind: yaml.ScalarNode, Tag: tag, Value: text}, nil
	}
	return nil, errors.New("invalid JSON token")
}
