package sandbox

import (
	"context"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/policy"
)

// A mounted file has more than one path in the sandbox. A hidden or read-only
// file stays so at each of them.
func TestMasksCoverEveryPathOfAMount(t *testing.T) {
	workspace, profile := fixture(t)
	reference := t.TempDir()
	write(t, reference+"/.env", "REF-SECRET", 0o600)
	write(t, workspace+"/early.pem", "EARLY-SECRET", 0o600)
	profile.ReadOnlyRoots = []string{reference}
	environment := create(t, "bubblewrap", profile)
	output, err := environment.Execute(context.Background(), shellOp(
		"cat /workspace/sub/.env /workspace/early.pem /references/0/.env "+
			workspace+"/sub/.env "+workspace+"/early.pem "+reference+"/.env; echo done"))
	if err != nil || output.Stdout != "done\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
}

// A read-only rule over a parent keeps the hidden files hidden and covers the
// host path of the workspace.
func TestReadOnlyRuleKeepsSecretsHidden(t *testing.T) {
	workspace, profile := fixture(t)
	rules := policy.DefaultDenyPaths()
	rules.DenyWrite = []string{workspace}
	profile.DenyPaths = &rules
	environment := create(t, "bubblewrap", profile)
	output, err := environment.Execute(context.Background(), shellOp(
		"cat /workspace/sub/.env "+workspace+"/sub/.env; "+
			"(echo x >/workspace/new) || echo KEPT; (echo x >"+workspace+"/new) || echo KEPT"))
	if err != nil || output.Stdout != "KEPT\nKEPT\n" {
		t.Fatal(err, output.Stdout, output.Stderr)
	}
	if _, err := os.Stat(workspace + "/new"); err == nil {
		t.Fatal("a read-only workspace was written")
	}
}
