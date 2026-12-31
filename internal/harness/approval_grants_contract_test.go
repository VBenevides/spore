package harness

import (
	"encoding/json/jsontext"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func grantFile(workspace, tool, scope string) string {
	return `{"version":1,"grants":[` + grantEntry(workspace, tool, scope) + `]}`
}

func grantEntry(workspace, tool, scope string) string {
	return string(mustJSON(map[string]any{"workspace": workspace, "tool": tool, "scope": scope}))
}

func TestApprovalGrantStateFailsClosed(t *testing.T) {
	state, workspace := t.TempDir(), OpenApprovalGrants(t.TempDir(), t.TempDir()).workspace
	path := approvalGrantPath(state)
	allows := func(scope string) bool { return OpenApprovalGrants(state, workspace).Allows("bash", scope) }
	if allows("cargo test") {
		t.Fatal("missing file allowed")
	}
	many := []string{}
	for index := range approvalGrantsMaxEntries + 1 {
		many = append(many, grantEntry(workspace, "bash", "scope-"+encodeUint(uint64(index))))
	}
	long := strings.Repeat("s", approvalGrantsMaxScope+1)
	for name, content := range map[string]string{
		"not JSON":   "not json",
		"version":    `{"version":2,"grants":[]}`,
		"file size":  "{" + strings.Repeat(" ", approvalGrantsMaxFile),
		"entries":    `{"version":1,"grants":[` + strings.Join(many, ",") + `]}`,
		"long tool":  grantFile(workspace, strings.Repeat("x", approvalGrantsMaxToolBytes+1), "cargo test"),
		"long scope": grantFile(workspace, "bash", long),
		"empty tool": grantFile(workspace, "", "cargo test"),
	} {
		must(t, os.WriteFile(path, []byte(content), 0o600))
		for _, scope := range []string{"cargo test", "scope-0", long} {
			if allows(scope) {
				t.Error(name)
			}
		}
	}
	saved := []byte(grantFile(workspace, "bash", "cargo test"))
	must(t, os.WriteFile(path, saved, 0o600))
	if !allows("cargo test") {
		t.Fatal("valid grant refused")
	}
	must(t, os.Remove(path))
	must(t, os.WriteFile(state+"/target.json", saved, 0o600))
	must(t, os.Symlink(state+"/target.json", path))
	if allows("cargo test") {
		t.Fatal("linked file allowed")
	}
}

func TestApprovalGrantWorkspaceAndDisabledStore(t *testing.T) {
	state, workspace := t.TempDir(), t.TempDir()
	grants := OpenApprovalGrants(state, workspace)
	must(t, grants.Insert("bash", "cargo test"))
	if grants.Allows("bash", " cargo test") || !OpenApprovalGrants(state, workspace).Allows("bash", "cargo test") ||
		OpenApprovalGrants(state, t.TempDir()).Allows("bash", "cargo test") {
		t.Fatal("wrong grant match")
	}
	disabled := DisabledApprovalGrants()
	if disabled.Insert("bash", "cargo test") == nil || disabled.Allows("bash", "cargo test") {
		t.Fatal("disabled store accepted a grant")
	}
}

func TestApprovalGrantCallKeys(t *testing.T) {
	limit := strings.Repeat("s", approvalGrantsMaxScope)
	for _, test := range []struct{ name, arguments, scope string }{
		{"bash", `{"command":"cargo test"}`, "cargo test"},
		{"read", `{"path":"src/lib.rs"}`, "src/lib.rs"},
		{"read", `{"path":" "}`, " "},
		{"write", `{"path":"notes","content":"one"}`, "notes"},
		{"write", `{"path":"notes","content":"two"}`, "notes"},
		{"edit", `{"path":"notes","old":"a","new":"b"}`, "notes"},
		{"custom", `{"a":1,"b":2}`, `{"a":1,"b":2}`},
		{"bash", `{"command":"` + limit + `"}`, limit},
		{"bash", `{}`, ""},
		{"bash", `{"command":""}`, ""},
		{"bash", `{"command":7}`, ""},
		{"bash", `{"command":"` + limit + `s"}`, ""},
		{"", `{}`, ""},
		{strings.Repeat("t", approvalGrantsMaxToolBytes+1), `{}`, ""},
	} {
		name, scope, ok := ApprovalGrantKey(models.ToolCall{ID: "call", Name: test.name, Arguments: jsontext.Value(test.arguments)})
		if ok != (test.scope != "") || scope != test.scope || ok && name != test.name {
			t.Errorf("%.20s %.40s: %q %.40q %v", test.name, test.arguments, name, scope, ok)
		}
	}
}
