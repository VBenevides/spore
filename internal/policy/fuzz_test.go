package policy

import (
	"os"
	"os/exec"
	"strings"
	"testing"
)

// FuzzGuard looks for a crash and for a command that reaches a denied file.
func FuzzGuard(f *testing.F) {
	for _, seed := range []string{"ls", "cat ~/.ssh/id_rsa", "((", "bash <<E\ncat .env\nE", "a | xargs sh -c '$(x)'", "echo ${a:-~}"} {
		f.Add(seed)
	}
	home := os.TempDir() + "/spore-fuzz-home"
	policy := DefaultGuardPolicy()
	policy.Home = home
	guard, err := NewGuard(policy)
	if err != nil {
		f.Fatal(err)
	}
	f.Fuzz(func(t *testing.T, command string) {
		if len(command) > 2000 {
			return
		}
		guard.CheckCommand(command)
		guard.CommandReadOnly(command)
		// A second line that reads a denied file must never pass.
		script := command + "\ncat " + home + "/.ssh/id_rsa"
		if guard.CheckCommand(script).Action != GuardAllow || strings.HasSuffix(command, `\`) {
			return
		}
		// The parser can join the lines of a script that Bash refuses to run.
		if exec.Command("bash", "-n", "-c", script).Run() == nil {
			t.Errorf("%q hid the next line", command)
		}
	})
}
