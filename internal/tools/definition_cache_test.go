package tools

import (
	"reflect"
	"testing"
)

// A caller that changes a definition must not change the next one.
func TestCachedDefinitionsAreIndependent(t *testing.T) {
	for _, tool := range Builtins() {
		builtin := tool.(*Builtin)
		want := toolDefinition(builtin.name)
		first := builtin.Definition()
		if !reflect.DeepEqual(first, want) {
			t.Fatal(builtin.name, "differs")
		}
		first.Parameters[0], first.Description = 'x', "changed"
		if !reflect.DeepEqual(builtin.Definition(), want) {
			t.Fatal(builtin.name, "was changed")
		}
	}
}
