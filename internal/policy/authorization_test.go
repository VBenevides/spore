package policy

import (
	"context"
	"encoding/json/v2"
	"os"
	"os/exec"
	"slices"
	"testing"
)

func defaultGuard(t *testing.T) *Guard {
	t.Helper()
	guard, err := NewGuard(DefaultGuardPolicy())
	if err != nil {
		t.Fatal(err)
	}
	return guard
}

func TestModeNames(t *testing.T) {
	for _, mode := range []ApprovalMode{ApprovalOff, ApprovalLax, ApprovalStrict} {
		if got, ok := ParseApprovalMode(string(mode)); !ok || got != mode {
			t.Error(mode, got)
		}
	}
	if got, ok := ParseApprovalMode("other"); ok || got != ApprovalLax {
		t.Error("other", got)
	}
	for text, mode := range map[string]PermissionMode{
		"strict": PermissionStrict, "guarded": PermissionGuarded, "permissive": PermissionPermissive, "yolo": PermissionYolo,
	} {
		var read PermissionMode
		got, err := ParsePermissionMode(text)
		encoded, _ := json.Marshal(mode)
		if err != nil || got != mode || string(encoded) != `"`+text+`"` || json.Unmarshal(encoded, &read) != nil || read != mode {
			t.Error(text, got, err)
		}
	}
	for _, text := range []string{"", "Strict", "yolo ", "guarded!", "safe"} {
		if _, err := ParsePermissionMode(text); err != errPermissionMode {
			t.Error(text, err)
		}
	}
}

func TestPresets(t *testing.T) {
	guard := defaultGuard(t)
	for _, test := range []struct {
		preset                   PermissionMode
		mode                     Mode
		guarded, asks, uniformly bool
	}{
		{PermissionStrict, ModePlan, true, false, false},
		{PermissionGuarded, ModeExec, true, true, false},
		{PermissionPermissive, ModeExec, false, false, true},
		{PermissionYolo, ModeExec, false, false, false},
	} {
		policy := NewToolPolicy(ModeExec, "bash").WithGuard(test.preset, guard)
		if test.preset.Mode() != test.mode || test.preset.GuardEnabled() != test.guarded || test.preset.ApprovalsRequired() != test.asks ||
			policy.PermissionMode() != test.preset || policy.UniformApprovals() != test.uniformly {
			t.Error(test.preset)
		}
	}
	plain := NewToolPolicy(ModeExec, "bash")
	if _, judged := plain.GuardDecision("bash", map[string]any{"command": "rm -rf /"}); judged || !plain.UniformApprovals() || plain.PermissionMode() != "" {
		t.Error("a policy without a guard")
	}
}

func TestGuardDecisions(t *testing.T) {
	policy := NewToolPolicy(ModeExec, "bash", "write").WithGuard(PermissionGuarded, defaultGuard(t))
	for command, want := range map[string]GuardAction{"pwd": GuardAllow, "rm -rf /": GuardAsk, "python script.py": GuardAsk} {
		if decision, judged := policy.GuardDecision("bash", map[string]any{"command": command}); !judged || decision.Action != want {
			t.Error(command, decision.Action)
		}
	}
	decision, _ := policy.GuardDecision("bash", map[string]any{})
	if decision.Ask == nil || decision.Ask.Risk != RiskHigh || !slices.Equal(decision.Ask.Reasons, []string{"bash command must be a string"}) {
		t.Error(decision)
	}
}

func TestPlanModeAllowsOnlyProvedReads(t *testing.T) {
	policy := NewToolPolicy(ModePlan, "read", "edit", "bash").WithGuard(PermissionPermissive, defaultGuard(t))
	ctx := context.Background()
	bash := func(command string) error {
		return policy.AuthorizeCall(ctx, "bash", false, map[string]any{"command": command})
	}
	if err := policy.AuthorizeCall(ctx, "read", true, map[string]any{"path": "Cargo.toml"}); err != nil {
		t.Error(err)
	}
	for _, command := range []string{"ls", "pwd", "git status", "git diff", "wc"} {
		if err := bash(command); err != nil {
			t.Error(command, err)
		}
	}
	for _, command := range []string{"rm -rf src", "sed -i s/a/b/ src/lib.rs", "printf x > out.txt", "python build.py", "make install", "rg TODO | tee out.txt"} {
		if bash(command) == nil {
			t.Error("allowed", command)
		}
	}
	if policy.AuthorizeCall(ctx, "edit", false, map[string]any{"path": "Cargo.toml"}) == nil {
		t.Error("edit was allowed")
	}
}

func TestPlanWritesOnlyThePlanDirectory(t *testing.T) {
	work := t.TempDir() + "/work"
	for _, directory := range []string{work + "/.agent-work", work + "/src"} {
		if err := os.MkdirAll(directory, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(work+"/src/main.rs", []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(work+"/src", work+"/.agent-work/link"); err != nil {
		t.Fatal(err)
	}
	if err := os.Link(work+"/src/main.rs", work+"/.agent-work/hard"); err != nil {
		t.Fatal(err)
	}
	policy := NewToolPolicy(ModePlan, "write", "edit", "bash").WithPlanRoots(work, "/workspace")
	call := func(name string, arguments map[string]any) error {
		return policy.AuthorizeCall(context.Background(), name, false, arguments)
	}
	file := func(path string) map[string]any { return map[string]any{"path": path} }
	for _, path := range []string{".agent-work/a.md", "./.agent-work/new/deep.md", "/workspace/.agent-work/a.md", work + "/.agent-work/a.md"} {
		if call("write", file(path)) != nil || call("edit", file(path)) != nil {
			t.Error("refused", path)
		}
	}
	for _, path := range []string{"src/main.rs", ".agent-work", ".agent-work/../src/main.rs", ".agent-work-x/a.md",
		"src/.agent-work/a.md", "/tmp/.agent-work/a.md", ".agent-work/link/main.rs", ".agent-work/hard"} {
		if call("write", file(path)) == nil {
			t.Error("allowed", path)
		}
	}
	mixed := map[string]any{"files": []any{file(".agent-work/a.md"), file("src/main.rs")}}
	if call("edit", mixed) == nil || call("edit", map[string]any{"files": []any{}}) == nil ||
		call("bash", map[string]any{"command": "touch .agent-work/a"}) == nil {
		t.Error("a mixed edit, an empty edit or a command was allowed")
	}
	locked := NewToolPolicy(ModePlan, "write")
	if locked.AuthorizeCall(context.Background(), "write", false, file(".agent-work/a.md")) == nil {
		t.Error("a write without plan roots was allowed")
	}
}

func TestProfileRecordsBothVerdictsWhileOff(t *testing.T) {
	guard := defaultGuard(t)
	guard.SetApprovalPolicy(ApprovalOff)
	profile := OpenProfile(t.TempDir())
	policy := NewToolPolicy(ModeExec, "bash").WithGuard(PermissionGuarded, guard).WithProfile(profile)
	for _, command := range []string{"pwd", "rm -rf /"} {
		if decision, _ := policy.GuardDecision("bash", map[string]any{"command": command}); decision.Action != GuardAllow {
			t.Error(command, decision.Action)
		}
	}
	entries := profile.Entries()
	if len(entries) != 2 {
		t.Fatal(entries)
	}
	for index, want := range []ProfileEntry{{0, "off", VerdictPass, VerdictPass, "pwd"}, {0, "off", VerdictAsk, VerdictAsk, "rm -rf /"}} {
		want.At = entries[index].At
		if entries[index] != want {
			t.Error(entries[index])
		}
	}
}

func commandsOf(profile *Profile) (out []string) {
	for _, entry := range profile.Entries() {
		out = append(out, entry.Command)
	}
	return out
}

func record(profile *Profile, command string) {
	profile.Record(NewProfileEntry("off", VerdictPass, VerdictAsk, command, 1))
}

func TestProfileSharesItsFile(t *testing.T) {
	// The second process records one decision and stops.
	if directory := os.Getenv("SPORE_PROFILE_CHILD_DIR"); directory != "" {
		record(OpenProfile(directory), "child")
		return
	}
	directory := t.TempDir()
	first, second := OpenProfile(directory), OpenProfile(directory)
	if len(first.Entries()) != 0 {
		t.Fatal("not empty")
	}
	record(first, "first")
	record(second, "second")
	child := exec.Command(os.Args[0], "-test.run=^TestProfileSharesItsFile$")
	child.Env = append(os.Environ(), "SPORE_PROFILE_CHILD_DIR="+directory)
	if out, err := child.CombinedOutput(); err != nil {
		t.Fatal(err, string(out))
	}
	record(first, "third")
	want := []string{"first", "second", "child", "third"}
	if !slices.Equal(commandsOf(first), want) || !slices.Equal(commandsOf(second), want) {
		t.Fatal(commandsOf(first), commandsOf(second))
	}
	// An external write replaces the cached entries, and a bad line is skipped.
	line, err := json.Marshal(NewProfileEntry("off", VerdictPass, VerdictAsk, "outside", 1))
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(first.Path(), append([]byte("not json\n"), append(line, '\n')...), 0o600); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(commandsOf(first), []string{"outside"}) {
		t.Fatal(commandsOf(first))
	}
}

func TestToolNamesAreExact(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	plan := NewToolPolicy(ModePlan, "read", "write", "bash")
	if plan.Authorize(ctx, "read", true) != nil {
		t.Error("read was refused")
	}
	for name, readOnly := range map[string]bool{"write": false, "bash": false, "read_extra": true, "disabled": true} {
		if plan.Authorize(ctx, name, readOnly) == nil {
			t.Error("allowed", name)
		}
	}
	exec := NewToolPolicy(ModeExec, "write")
	if exec.Authorize(ctx, "write", false) != nil || exec.Authorize(ctx, "bash", false) == nil {
		t.Error("exec mode does not enable all tools")
	}
	cancel()
	if plan.Authorize(ctx, "read", true) == nil {
		t.Error("allowed after cancellation")
	}
}
