package policy

import (
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"testing"
)

func TestBrokenSyntaxDeniesPaths(t *testing.T) {
	root := guardFixture(t)
	t.Setenv("HOME", root+"/home")
	guard := fixtureGuard(t, root, false)
	for _, mode := range []ApprovalMode{ApprovalOff, ApprovalLax, ApprovalStrict} {
		guard.SetApprovalPolicy(mode)
		for _, command := range []string{
			"cat ~/.ssh/id_rsa\n((", "((\necho x > ~/.spore/auth.json\n\\", "for\ncat ~/.ssh/id_rsa\n\\",
		} {
			if d := guard.CheckCommand(command); d.Action != GuardDeny {
				t.Errorf("%s %q: %v", mode, command, d.Action)
			}
		}
	}
}

func TestDeepShellInputDoesNotPass(t *testing.T) {
	root := guardFixture(t)
	t.Setenv("HOME", root+"/home")
	guard := fixtureGuard(t, root, false)
	for _, command := range []string{
		strings.Repeat("$(", 2000) + "cat ~/.ssh/id_rsa",
		strings.Repeat("{ ", 2000) + "cat ~/.ssh/id_rsa",
		strings.Repeat("ls;", 2000) + "cat ~/.ssh/id_rsa",
	} {
		if d := guard.CheckCommand(command); d.Action == GuardAllow {
			t.Errorf("%.20q was allowed", command)
		}
	}
}

func TestFailedDenyFileReplacementRemovesTemporaryFile(t *testing.T) {
	dir := t.TempDir()
	if err := os.Mkdir(filepath.Join(dir, DenyFileName), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := SaveDenyPaths(dir, DefaultDenyPaths()); err == nil {
		t.Fatal("replaced a directory with a deny file")
	}
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != 1 || entries[0].Name() != DenyFileName || !entries[0].IsDir() {
		t.Fatal("failed replacement left temporary files or changed the destination", entries, err)
	}
}

func TestDenyFile(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, DenyFileName)
	load := func() error { _, err := LoadDenyPaths(dir); return err }

	if paths, err := LoadDenyPaths(dir); err != nil || !paths.Equal(DefaultDenyPaths()) {
		t.Fatalf("missing file: %v", err)
	}
	saved := DefaultDenyPaths()
	saved.DenyRead = []string{"secret/**"}
	if err := SaveDenyPaths(dir, saved); err != nil {
		t.Fatal(err)
	}
	if paths, err := LoadDenyPaths(dir); err != nil || !paths.Equal(saved) {
		t.Fatalf("saved file: %v %v", paths, err)
	}
	for text, want := range map[string]error{
		`{}`:                               ErrDenyInvalid,
		`{"version":1,"other":[]}`:         ErrDenyInvalid,
		`{"version":1,"deny_read":null}`:   ErrDenyInvalid,
		`{"version":1,"deny_read":["["]}`:  ErrDenyInvalid,
		`{"version":1,"version":1}`:        ErrDenyInvalid,
		`{"version":2}`:                    ErrDenyNewer,
		strings.Repeat(" ", 64*1024) + `1`: ErrDenyTooLarge,
	} {
		if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := load(); !errors.Is(err, want) {
			t.Errorf("%.40q: %v", text, err)
		}
	}
	if err := os.WriteFile(path, []byte(`{"version":1}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := load(); !errors.Is(err, ErrDenyPublic) {
		t.Errorf("public file: %v", err)
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("elsewhere", path); err != nil {
		t.Fatal(err)
	}
	if err := load(); !errors.Is(err, ErrDenySymlink) {
		t.Errorf("symlink: %v", err)
	}
}

func TestGuardPolicyParsing(t *testing.T) {
	policy, err := ParseGuardPolicy([]byte(`{"workspace":"/w","outside_read":"deny","home":null}`))
	if err != nil || policy.OutsideRead != GuardDeny || policy.OutsideWrite != GuardDeny ||
		!slices.Equal(policy.BashDeny, defaultBashDeny) {
		t.Fatal(policy, err)
	}
	for _, text := range []string{
		`{"unknown":1}`, `{"bash_deny":null}`, `{"deny_paths":{"deny_read":null}}`,
		`{"outside_read":"maybe"}`, `{"outside_read":1}`, `[]`, `{`,
	} {
		if _, err := ParseGuardPolicy([]byte(text)); err == nil {
			t.Errorf("%s was accepted", text)
		}
	}
	bad := DefaultGuardPolicy()
	bad.BashDeny = []string{"["}
	if _, err := NewGuard(bad); err == nil {
		t.Error("an invalid rule was accepted")
	}
}

func TestPathSwapAfterCheckIsSeenAgain(t *testing.T) {
	root := guardFixture(t)
	t.Setenv("HOME", root+"/home")
	guard := fixtureGuard(t, root, false)
	read := func() GuardAction {
		return guard.CheckFileTool("read", map[string]any{"path": "notes.txt"}).Action
	}
	if read() != GuardAllow {
		t.Fatal("the plain file was not allowed")
	}
	if err := os.Remove(root + "/ws/notes.txt"); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(root+"/home/.ssh/id_rsa", root+"/ws/notes.txt"); err != nil {
		t.Fatal(err)
	}
	if read() != GuardDeny {
		t.Fatal("the swapped link was not denied")
	}
}

func TestProfileIsBoundedAndPrivate(t *testing.T) {
	dir := t.TempDir()
	profile := OpenProfile(dir)
	long := strings.Repeat("é", 3000)
	profile.Record(NewProfileEntry("lax", VerdictPass, VerdictAsk, long, 1))
	got := profile.Entries()
	if len(got) != 1 || len([]rune(got[0].Command)) != 2000 {
		t.Fatal(got)
	}
	info, err := os.Stat(profile.Path())
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info.Mode(), err)
	}
	// A large log is rewritten and keeps the newest entries.
	for i := range 400 {
		profile.Record(NewProfileEntry("lax", VerdictPass, VerdictBlock, long, int64(i+2)))
	}
	got = profile.Entries()
	if len(got) != 401 || got[len(got)-1].At != 401 {
		t.Fatal(len(got), got[len(got)-1].At)
	}
	for i := range 700 {
		profile.Record(NewProfileEntry("lax", VerdictPass, VerdictPass, "ls", int64(i+1000)))
	}
	got = profile.Entries()
	if len(got) != maxProfileEntries || got[len(got)-1].At != 1699 || got[0].At != 102 {
		t.Fatal(len(got), got[0].At, got[len(got)-1].At)
	}
	// A symbolic link is neither written nor read.
	other := t.TempDir()
	if err := os.Symlink(profile.Path(), filepath.Join(other, "approval-profile.jsonl")); err != nil {
		t.Fatal(err)
	}
	linked := OpenProfile(other)
	linked.Record(NewProfileEntry("lax", VerdictPass, VerdictPass, "x", 999))
	if len(linked.Entries()) != 0 || profile.Entries()[len(got)-1].At == 999 {
		t.Fatal("the link was followed")
	}
}

func TestListDirectoryNeverFollowsALink(t *testing.T) {
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(root+"/real/inner", 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("real", root+"/link"); err != nil {
		t.Fatal(err)
	}
	fd, err := OpenListDirectory(root + "/real/inner")
	if err != nil {
		t.Fatal(err)
	}
	if err := syscall.Close(fd); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{root + "/link", root + "/link/inner", root + "/real/inner/.."} {
		if fd, err := OpenListDirectory(path); err == nil {
			if err := syscall.Close(fd); err != nil {
				t.Error(err)
			}
			t.Errorf("%s was opened", path)
		}
	}
}
