package harness

import (
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestDamagedApprovalFileGivesStrict(t *testing.T) {
	dir := t.TempDir()
	if LoadApprovalMode(dir) != policy.ApprovalLax {
		t.Fatal("a missing file must give lax")
	}
	if err := WriteApprovalMode(dir, policy.ApprovalOff); err != nil {
		t.Fatal(err)
	}
	if LoadApprovalMode(dir) != policy.ApprovalOff {
		t.Fatal("the saved mode was lost")
	}
	// Rust reads the array form as a saved mode. Go treats it as damage.
	for _, text := range []string{`["off"]`, `{"mode":"off"`, "\x00"} {
		if err := os.WriteFile(ApprovalModePath(dir), []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
		if LoadApprovalMode(dir) != policy.ApprovalStrict {
			t.Errorf("%q did not give strict", text)
		}
	}
	if err := os.WriteFile(ApprovalModePath(dir), []byte(`{"mode":"off"}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(ApprovalModePath(dir), 0o644); err != nil {
		t.Fatal(err)
	}
	if LoadApprovalMode(dir) != policy.ApprovalStrict {
		t.Error("a public file did not give strict")
	}
	testutil.Check(t, os.Remove(ApprovalModePath(dir)))
	if err := os.Symlink("x", ApprovalModePath(dir)); err != nil {
		t.Fatal(err)
	}
	if LoadApprovalMode(dir) != policy.ApprovalStrict {
		t.Error("a symbolic link did not give strict")
	}
}
