package computeruse

import (
	"embed"
	"encoding/json/jsontext"
	"fmt"
)

// These schemas were exported from the project's original Rust schemars
// implementation, preserving its public schema rather than generator details.
//
//go:embed schemas/*.json
var schemas embed.FS

func InputSchema(tool Tool) (jsontext.Value, error) {
	var name string
	switch tool {
	case ToolSession:
		name = "session"
	case ToolObserve:
		name = "observe"
	case ToolExecute:
		name = "execute"
	default:
		return nil, fmt.Errorf("unknown Computer Use tool")
	}
	b, err := schemas.ReadFile("schemas/" + name + ".json")
	return jsontext.Value(b), err
}
