//go:build unix

package sandbox

import (
	"bufio"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"strings"
	"testing"
)

func TestMCPFrames(t *testing.T) {
	wire := func(text string, remaining, frame int) *mcpWire {
		return &mcpWire{output: bufio.NewReader(strings.NewReader(text)), remaining: remaining, frameLimit: frame}
	}
	read := func(w *mcpWire, want string, left int) {
		t.Helper()
		if got, err := w.readFrame(); err != nil || string(got) != want || w.remaining != left {
			t.Error(string(got), w.remaining, err)
		}
	}
	refuse := func(w *mcpWire, want string) {
		t.Helper()
		if _, err := w.readFrame(); err == nil || !strings.Contains(err.Error(), want) {
			t.Error(err)
		}
	}
	two := wire("ab\ncde\n", 100, 100)
	read(two, "ab", 97)
	read(two, "cde", 93)
	read(wire("aaaa\n", 100, 5), "aaaa", 95)
	refuse(wire("aaaaa\n", 100, 5), "budget exceeded")
	read(wire("aaaa\n", 5, 100), "aaaa", 0)
	refuse(wire("aaaa\n", 4, 100), "budget exceeded")
	refuse(wire("abc", 100, 100), "unexpected end")
	refuse(wire("", 100, 100), "unexpected end")
	read(wire("\n", 100, 100), "", 99)
}

func blobContents(t *testing.T, blob string) (string, error) {
	t.Helper()
	data, err := json.Marshal(map[string]any{"contents": []any{map[string]any{"uri": "test://blob", "blob": blob}}})
	if err != nil {
		t.Fatal(err)
	}
	output, err := mcpResourceContents(jsontext.Value(data))
	if err != nil {
		return "", err
	}
	data, err = json.Marshal(output)
	return string(data), err
}

func TestMCPBlobFixtures(t *testing.T) {
	data, err := os.ReadFile("../../tests/fixtures/mcp_base64.json")
	if err != nil {
		t.Fatal(err)
	}
	var rows []struct {
		Encoded string `json:"encoded"`
		Size    *int   `json:"size"`
	}
	if err := json.Unmarshal(data, &rows); err != nil || len(rows) == 0 {
		t.Fatal(len(rows), err)
	}
	boundary := strings.Repeat("A", 524_288)
	size := 393_216
	rows = append(rows, rows[0], rows[0], rows[0])
	rows[len(rows)-3].Encoded, rows[len(rows)-3].Size = boundary, &size
	rows[len(rows)-2].Encoded, rows[len(rows)-2].Size = boundary+"AAAA", nil
	rows[len(rows)-1].Encoded, rows[len(rows)-1].Size = boundary+" ", nil
	for _, row := range rows {
		got, sizeErr := mcpBase64Size(row.Encoded)
		contents, err := blobContents(t, row.Encoded)
		name := row.Encoded[:min(len(row.Encoded), 20)]
		if row.Size == nil {
			if sizeErr == nil || err == nil {
				t.Errorf("accepted %q", name)
			}
		} else if sizeErr != nil || got != *row.Size || err != nil || !strings.Contains(contents, fmt.Sprintf("%d bytes", got)) {
			t.Errorf("%q: %d %v %v", name, got, sizeErr, err)
		}
	}
}
