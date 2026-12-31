//go:build linux

package computeruse

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func privateDirectory(t *testing.T) (string, *PrivateDirectory) {
	t.Helper()
	root := t.TempDir()
	if e := os.Chmod(root, 0o700); e != nil {
		t.Fatal(e)
	}
	d, e := OpenPrivateDirectory(root)
	if e != nil {
		t.Fatal(e)
	}
	t.Cleanup(func() { closeTestResource(t, d) })
	return root, d
}
func TestPrivateDirectoryIdentityAndTraversal(t *testing.T) {
	root, d := privateDirectory(t)
	if ValidateOwner(uint32(os.Geteuid())+1, 0o700) == nil {
		t.Fatal("foreign owner")
	}
	for _, mode := range []os.FileMode{0o777, 0o755, 0o770, 0} {
		_ = os.Chmod(root, mode)
		if v, e := OpenPrivateDirectory(root); e == nil {
			closeTestResource(t, v)
			t.Fatal(mode)
		}
	}
	_ = os.Chmod(root, 0o700)
	parent := t.TempDir()
	link := filepath.Join(parent, "link")
	_ = os.Symlink(root, link)
	for _, path := range []string{link, link + "/.", root + "/../", root + "/missing"} {
		if v, e := OpenPrivateDirectory(path); e == nil {
			closeTestResource(t, v)
			t.Fatal(path)
		}
	}
	for _, name := range []string{"tcp://0.0.0.0:9000", "../other.sock", "/tmp/other.sock", ".", "..", ""} {
		if l, e := d.Listen(name); e == nil {
			closeTestResource(t, l)
			t.Fatal(name)
		}
	}
	_ = os.Symlink("/tmp/foreign.sock", filepath.Join(root, "foreign.sock"))
	if c, e := d.Connect("foreign.sock"); e == nil {
		closeTestResource(t, c)
		t.Fatal("symlink connection")
	}
	if l, e := d.Listen("foreign.sock"); e == nil {
		closeTestResource(t, l)
		t.Fatal("symlink listener")
	}
}
func TestPrivatePeersAndSocketCleanup(t *testing.T) {
	root, d := privateDirectory(t)
	l, e := d.Listen("engine.sock")
	if e != nil {
		t.Fatal(e)
	}
	defer closeTestResource(t, l)
	if info, e := os.Stat(filepath.Join(root, "engine.sock")); e != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info, e)
	}
	client, e := d.Connect("engine.sock")
	if e != nil {
		t.Fatal(e)
	}
	defer closeTestResource(t, client)
	server, e := l.Accept()
	if e != nil {
		t.Fatal(e)
	}
	defer closeTestResource(t, server)
	if ValidatePeerUID(uint32(os.Geteuid())+1, uint32(os.Geteuid())) == nil {
		t.Fatal("foreign peer")
	}
	_ = os.Chmod(filepath.Join(root, "engine.sock"), 0o666)
	if c, e := d.Connect("engine.sock"); e == nil {
		closeTestResource(t, c)
		t.Fatal("public socket")
	}
	_ = os.Chmod(filepath.Join(root, "engine.sock"), 0o600)
	if duplicate, e := d.Listen("engine.sock"); e == nil {
		closeTestResource(t, duplicate)
		t.Fatal("replaced listener")
	}
	if e := l.Cleanup(); e != nil {
		t.Fatal(e)
	}
	if e := l.Cleanup(); e != nil {
		t.Fatal(e)
	}
	replacement, e := d.Listen("second.sock")
	if e != nil {
		t.Fatal(e)
	}
	path := filepath.Join(root, "second.sock")
	_ = os.Remove(path)
	_ = os.WriteFile(path, []byte("replacement"), 0o600)
	if replacement.Cleanup() == nil {
		t.Fatal("replacement removed")
	}
	_ = replacement.Close()
	b, err := os.ReadFile(path)
	if err != nil || string(b) != "replacement" {
		t.Fatal(string(b), err)
	}
}
func TestArtifactsPrivacyExpiryAndRootRename(t *testing.T) {
	root, d := privateDirectory(t)
	now := time.Now()
	if a, e := d.Retain(false, []byte("SECRET"), now.Add(time.Second), now); a != nil || e != nil {
		t.Fatal(a, e)
	}
	a, e := d.Retain(true, []byte("private bytes"), now.Add(time.Second), now)
	if e != nil {
		t.Fatal(e)
	}
	defer closeTestResource(t, a)
	path := a.Path()
	info, err := os.Stat(path)
	if err != nil || info.Mode().Perm() != 0o600 {
		t.Fatal(info, err)
	}
	if expired, e := a.Expire(now); e != nil || expired {
		t.Fatal(e)
	}
	if expired, e := a.Expire(now.Add(time.Second)); e != nil || !expired {
		t.Fatal(e)
	}
	if e := a.Cleanup(); e != nil {
		t.Fatal(e)
	}
	a2, e := d.Retain(true, []byte("x"), now.Add(time.Second), now)
	if e != nil {
		t.Fatal(e)
	}
	path = a2.Path()
	_ = os.Remove(path)
	_ = os.Symlink("/etc/passwd", path)
	if a2.Cleanup() == nil {
		t.Fatal("symlink removed")
	}
	_ = a2.Close()
	rows, err := os.ReadDir(root)
	if err != nil || len(rows) != 1 {
		t.Fatal(rows, err)
	}
	if a, e := d.Retain(true, nil, now, now); e == nil {
		closeTestResource(t, a)
		t.Fatal("expired artifact")
	}
	if a, e := d.Retain(true, make([]byte, MaxFrameBytes+1), now.Add(time.Second), now); e == nil {
		closeTestResource(t, a)
		t.Fatal("oversized artifact")
	}
	moved := filepath.Join(t.TempDir(), "runtime")
	if e := os.Rename(root, moved); e != nil {
		t.Fatal(e)
	}
	t.Cleanup(func() { _ = os.RemoveAll(moved) })
	a3, e := d.Retain(true, []byte("x"), now.Add(time.Second), now)
	if e != nil {
		t.Fatal(e)
	}
	if e := a3.Close(); e != nil {
		t.Fatal(e)
	}
}
func TestCapturePermissionsAreSeparate(t *testing.T) {
	now := time.Now()
	r, e := Parse(ToolObserve, []byte(`{"operation":"state","session_id":"ses_fixture","target":{"window_id":"win_fixture"},"include":{"screenshot":true}}`))
	if e != nil {
		t.Fatal(e)
	}
	call, e := Validate(r, "1.0", now, now)
	if e != nil {
		t.Fatal(e)
	}
	for _, v := range []struct{ capture, export, remote, allowed bool }{{false, false, false, false}, {false, true, true, false}, {true, false, false, true}, {true, false, true, false}, {true, true, true, true}} {
		p := CapturePolicy{v.capture, v.export}
		if (p.Check(call, v.remote) == nil) != v.allowed {
			t.Fatal(v)
		}
	}
}
func TestAuditBoundariesNoPayloadAndPanic(t *testing.T) {
	if a, e := NewAudit(0); a != nil || e == nil {
		t.Fatal(e)
	}
	if a, e := NewAudit(257); a != nil || e == nil {
		t.Fatal(e)
	}
	audit, e := NewAudit(16)
	if e != nil {
		t.Fatal(e)
	}
	for _, secret := range []string{"AX_SECRET", "TYPED_SECRET", "SCREENSHOT_SECRET", "OCR_SECRET", "CLIPBOARD_SECRET", "ERROR_SECRET"} {
		err := UnknownOutcome(secret, 0)
		err.Message = secret
		err.Recovery = secret
		_, _ = audit.Execute(secret, secret, true, func() (any, *EngineError) { return nil, err })
	}
	records := audit.Drain()
	for _, s := range []string{"AX_SECRET", "TYPED_SECRET", "SCREENSHOT_SECRET", "OCR_SECRET", "CLIPBOARD_SECRET", "ERROR_SECRET"} {
		if bytes.Contains(encoded(t, records), []byte(s)) {
			t.Fatal("private payload leaked")
		}
	}
	if len(records) != 6 {
		t.Fatal(len(records))
	}
	audit, _ = NewAudit(1)
	dispatches := 0
	op := func() (any, *EngineError) { dispatches++; return nil, nil }
	_, _ = audit.Execute("req", "win", true, op)
	if _, e := audit.Execute("req2", "win", true, op); e == nil || dispatches != 1 {
		t.Fatal(e, dispatches)
	}
	audit.Drain()
	if _, e := audit.Execute("req", "win", false, op); e == nil || dispatches != 1 || audit.Counters().PolicyDeniedTotal != 1 {
		t.Fatal(e, dispatches)
	}
	audit.Drain()
	if _, e := audit.Execute(strings.Repeat("x", 129), "win", true, op); e == nil || dispatches != 1 {
		t.Fatal(e, dispatches)
	}
	func() {
		defer func() {
			if recover() == nil {
				t.Fatal("panic swallowed")
			}
		}()
		_, _ = audit.Execute("panic_req", "win", true, func() (any, *EngineError) { panic("fixture") })
	}()
	records = audit.Drain()
	if len(records) != 1 || records[0].Dispatched != DispatchUnknown || records[0].Status == nil || *records[0].Status != OutcomeUnknown {
		t.Fatal(records)
	}
}
