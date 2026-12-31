package computeruse

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"os"
	"os/exec"
	"testing"
)

func TestSchemasMatchRust(t *testing.T) {
	program := os.Getenv("SPORE_RUST_COMPUTERUSE_HELPER")
	if program == "" {
		t.Skip("set SPORE_RUST_COMPUTERUSE_HELPER to the local Rust helper")
	}
	out, e := exec.Command(program, "schema").Output()
	if e != nil {
		t.Fatal(e)
	}
	var expected []jsontext.Value
	if e = json.Unmarshal(out, &expected); e != nil || len(expected) != 3 {
		t.Fatal(e)
	}
	for i, tool := range []Tool{ToolSession, ToolObserve, ToolExecute} {
		got, e := InputSchema(tool)
		if e != nil {
			t.Fatal(e)
		}
		if e = got.Canonicalize(); e != nil {
			t.Fatal(e)
		}
		if e = expected[i].Canonicalize(); e != nil {
			t.Fatal(e)
		}
		if string(got) != string(expected[i]) {
			t.Fatal("schema differs", tool)
		}
	}
}
