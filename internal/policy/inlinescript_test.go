package policy

import (
	"slices"
	"strings"
	"testing"
)

func TestLiteralScriptPaths(t *testing.T) {
	for script, want := range map[string][]string{
		"open('a.md','w').write('x')": {"a.md", "w"},
		"import pathlib\nfrom pathlib import Path\ntext = Path('plan.md').read_text()\nPath('plan.md').write_text(text.replace('a', 'b'))": {"plan.md", "plan.md", "a", "b"},
		"print(1 + 2)":                 {},
		"Path('d').unlink()  # remove": {"d"},
	} {
		if got, ok := literalScriptPaths(script); !ok || !slices.Equal(got, want) {
			t.Error(script, got, ok)
		}
	}
	for _, script := range []string{
		"import os", "import subprocess", "import json as j", "from os import system", "from pathlib import Path as P",
		"import os.path", "open(name)", "open('a' + b)", "open('a' 'b')", "open('%s' % x)", "f = open", "p = Path\np('x')",
		"Path('a') / 'b'", "Path('a').joinpath('b')", "Path('a').resolve()", "Path.cwd()", "Path('a').rename(target)",
		"Path('a').glob('*')", "Path('a').iterdir()", "Path('/ws/a').parent.parent.rmdir()", "eval('1')", "exec('1')",
		"__import__('os')", "x.__class__", "f'{x}'", "b'x'", "'''x'''", "'a\\x2e'", "'a'.join(x)", "'{}'.format(x)",
		"chr(47)", "open('a', opener=f)", "open('a\nb')", "open('unterminated", "x = \\\n1", "open()",
	} {
		if got, ok := literalScriptPaths(script); ok {
			t.Errorf("accepted %q: %v", script, got)
		}
	}
}

func TestInspectionArgumentBounds(t *testing.T) {
	for _, path := range []string{"/etc", "/etc/nginx/nginx.conf", "/proc/self", "/sys/class", "/var/log", "/usr/bin", "/opt/app",
		"/srv/data", "/proc/self/root", "/proc/self/cwd", "/proc/thread-self/root"} {
		if err := ValidateListDirPath(path); err != nil {
			t.Error(path, err)
		}
	}
	for _, path := range []string{"", "/", "/home/user", "/root", "/tmp", "/workspace", "/etc/../home/user", "../etc", "etc",
		"/etc/passwd\x00", "/etcfoo", "/etc/" + strings.Repeat("a", maxListDirPath)} {
		if ValidateListDirPath(path) == nil {
			t.Error("accepted", path)
		}
	}
	for _, unit := range []string{"nginx.service", "ssh.service", "getty@tty1.service", "a_b-c:d@e.f", strings.Repeat("a", maxSystemctlUnit)} {
		if err := ValidateSystemctlUnit(unit); err != nil {
			t.Error(unit, err)
		}
	}
	for _, unit := range []string{"", "nginx service", "nginx.service;id", "$(id)", "nginx/../other.service", "nginx.service\n",
		"nginx.service\t", "/bin/sh", strings.Repeat("a", maxSystemctlUnit+1)} {
		if ValidateSystemctlUnit(unit) == nil {
			t.Error("accepted", unit)
		}
	}
}
