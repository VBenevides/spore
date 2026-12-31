package tui

import (
	"os/exec"
	"strings"
	"testing"
)

func TestSSHQuotesArgumentsAndDisablesSideChannels(t *testing.T) {
	args := []string{"--workspace", "/project with space", "$(touch /no)", "it's literal", "; exit 1", ""}
	actual, e := SSHArguments("user@host", "/usr/local/bin/spore-server", args)
	if e != nil {
		t.Fatal(e)
	}
	if actual[len(actual)-2] != "user@host" || actual[len(actual)-3] != "--" {
		t.Fatal(actual)
	}
	remote := actual[len(actual)-1]
	want := `exec '/usr/local/bin/spore-server' '--workspace' '/project with space' '$(touch /no)' 'it'\''s literal' '; exit 1' ''`
	if remote != want {
		t.Fatalf("%s", remote)
	}
	for _, s := range []string{"BatchMode=yes", "StrictHostKeyChecking=yes", "ClearAllForwardings=yes", "ForwardAgent=no", "ForwardX11=no", "PermitLocalCommand=no", "RemoteCommand=none", "ConnectTimeout=10"} {
		if !strings.Contains(strings.Join(actual, " "), s) {
			t.Fatal(s)
		}
	}
	// Ask a local shell only to decode quoting, never to execute the remote command.
	quoted := strings.TrimPrefix(remote, "exec '/usr/local/bin/spore-server' ")
	out, e := exec.Command("/bin/sh", "-c", "printf '%s\\000' "+quoted).Output()
	if e != nil {
		t.Fatal(e)
	}
	if got := strings.Split(strings.TrimSuffix(string(out), "\x00"), "\x00"); strings.Join(got, "\x00") != strings.Join(args, "\x00") {
		t.Fatal(got)
	}
}
func TestSSHRejectsOptionsAndUnboundedInput(t *testing.T) {
	for _, host := range []string{"", "-oProxyCommand=sh", "host name", "user@@host", "host;exec", strings.Repeat("x", 256), "[::1]"} {
		if _, e := SSHArguments(host, "/bin/server", nil); e == nil {
			t.Fatal(host)
		}
	}
	for _, program := range []string{"server", "/bin/server;sh", "/bin/a b", "/bin/é", strings.Repeat("/", 1025)} {
		if _, e := SSHArguments("host", program, nil); e == nil {
			t.Fatal(program)
		}
	}
	for _, args := range [][]string{{"x\ny"}, {"x\x00y"}, {"\u0085"}, {strings.Repeat("x", 16385)}, make([]string, 129)} {
		if _, e := SSHArguments("host", "/bin/server", args); e == nil {
			t.Fatal("invalid args")
		}
	}
}
func TestSSHEnvironmentIsMinimal(t *testing.T) {
	t.Setenv("OPENAI_API_KEY", "must-not-pass")
	t.Setenv("HOME", "/private/home")
	t.Setenv("SSH_AUTH_SOCK", "/private/agent")
	cmd, e := SSHCommand("host", "/bin/server", nil)
	if e != nil {
		t.Fatal(e)
	}
	if len(cmd.Env) != 4 {
		t.Fatal(cmd.Env)
	}
	for _, v := range cmd.Env {
		if strings.Contains(v, "must-not-pass") {
			t.Fatal("credential forwarded")
		}
	}
	if cmd.Path != "/usr/bin/ssh" {
		t.Fatal(cmd.Path)
	}
}
