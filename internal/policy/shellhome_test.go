package policy

import (
	"os/exec"
	"testing"
)

func TestExpandTildeCases(t *testing.T) {
	for _, row := range [][2]string{
		{"printf '%s\\n' ~ ~/repo '~' \"~/literal\" foo~ ~other/repo \\~ # ~/comment\ncat <<'EOF'\n~/literal\nEOF\n",
			"printf '%s\\n' '/home/user' '/home/user'/repo '~' \"~/literal\" foo~ ~other/repo \\~ # ~/comment\ncat <<'EOF'\n~/literal\nEOF\n"},
		{`printf '%s' ~"literal" "prefix"~/literal ~/"with spaces"`, `printf '%s' ~"literal" "prefix"~/literal '/home/user'/"with spaces"`},
		{`echo "literal ~ $(printf '%s' ~/repo)"; cat < ~/input`, `echo "literal ~ $(printf '%s' '/home/user'/repo)"; cat < '/home/user'/input`},
		{"echo 'unfinished ~", "echo 'unfinished ~"},
	} {
		if got, err := ExpandTilde(row[0], "/home/user"); err != nil || got != row[1] {
			t.Errorf("%q: %q %v", row[0], got, err)
		}
	}
	if _, err := ExpandTilde("echo ~", "relative"); err == nil {
		t.Error("accepted a relative home")
	}
	// The home stays one literal, also with shell characters.
	home := "/home/user's space;$(false)"
	command, err := ExpandTilde(`printf '%s\n' ~ ~/repo "$HOME"`, home)
	if err != nil {
		t.Fatal(err)
	}
	shell := exec.Command("/bin/bash", "-c", command)
	shell.Env = []string{"HOME=/private-shell-home"}
	if output, err := shell.Output(); err != nil || string(output) != home+"\n"+home+"/repo\n/private-shell-home\n" {
		t.Errorf("%q %v", output, err)
	}
}
