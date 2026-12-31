package tui

import (
	"reflect"
	"strings"
	"testing"
)

func TestClientLaunchParsing(t *testing.T) {
	options, e := ParseLaunch([]string{"--act", "--server", "build/go/spore-server", "--workspace", "/workspace"}, "/somewhere/spore-tui", true)
	if e != nil || options.Server != "build/go/spore-server" || options.Plain || !reflect.DeepEqual(options.Forwarded, []string{"--act", "--workspace", "/workspace", "--interactive-resume"}) {
		t.Fatal(options, e)
	}
	options, e = ParseLaunch(nil, "/somewhere/spore-tui", false)
	if e != nil || options.Server != "/somewhere/spore-server" || !options.Plain || len(options.Forwarded) != 0 {
		t.Fatal(options, e)
	}
	options, e = ParseLaunch([]string{"--ssh", "user@host", "--remote-server", "/usr/bin/spore-server", "--plain", "--act"}, "/somewhere/spore-tui", true)
	if e != nil || options.SSH != "user@host" || options.RemoteServer != "/usr/bin/spore-server" || !options.Plain || !reflect.DeepEqual(options.Forwarded, []string{"--act"}) {
		t.Fatal(options, e)
	}
	for _, args := range [][]string{{"--ssh"}, {"--remote-server"}, {"--server"}, {"--ssh", "host"}, {"--remote-server", "/bin/server"}, {"--ssh", "host", "--remote-server", "/bin/server", "--server", "local"}, {"--ssh", "-Funsafe", "--remote-server", "/bin/server"}} {
		if _, e := ParseLaunch(args, "/bin/spore", true); e == nil {
			t.Fatal(args)
		}
	}
	for _, command := range []string{"login", "logout", "key"} {
		if _, e := ParseLaunch([]string{command, "codex"}, "/bin/spore", true); e == nil || !strings.Contains(e.Error(), "outside the conversation") {
			t.Fatal(command, e)
		}
	}
}
func TestClientVersionAndHelpPrecedeInvalidFlags(t *testing.T) {
	for _, args := range [][]string{{"--ssh", "--version"}, {"--server", "-V"}, {"--remote-server", "--help"}, {"--server", "-h"}} {
		options, e := ParseLaunch(args, "/bin/spore", true)
		if e != nil || !options.Help && !options.Version {
			t.Fatal(options, e)
		}
	}
	options, e := ParseLaunch([]string{"--help", "--version"}, "/bin/spore", true)
	if e != nil || !options.Version || options.Help {
		t.Fatal(options, e)
	}
}
func TestAutoResumeKeepsExplicitPolicy(t *testing.T) {
	for _, args := range [][]string{{"--interactive-resume"}, {"--auto-resume"}, {"--no-auto-resume"}, {"--resume", "saved-session"}} {
		if got := ApplyAutoResume(args, false); !reflect.DeepEqual(got, args) {
			t.Fatal(got)
		}
	}
	for _, plain := range []bool{false, true} {
		for _, command := range []string{"login", "logout", "key"} {
			args := []string{command, "codex"}
			if got := ApplyAutoResume(args, plain); !reflect.DeepEqual(got, args) {
				t.Fatal(got)
			}
		}
	}
	args := []string{"--act"}
	if got := ApplyAutoResume(args, true); !reflect.DeepEqual(got, args) {
		t.Fatal(got)
	}
	got := ApplyAutoResume(args, false)
	got[0] = "changed"
	if args[0] != "--act" {
		t.Fatal("input modified")
	}
}
