package computeruse

import "testing"

func TestFixtureE1E2E3E7(t *testing.T) {
	// An X11 fixture does not satisfy a Wayland kind.
	wantCode(t, CheckFixture(FixtureSpec{Kind: SwayBackend}), Unsupported)
	wantCode(t, CheckFixture(FixtureSpec{Kind: SwayBackend, Available: []BackendKind{X11Backend}}), Unsupported)
	wantCode(t, CheckFixture(FixtureSpec{Available: []BackendKind{""}}), Unsupported)
	ready := FixtureSpec{Kind: SwayBackend, Available: []BackendKind{SwayBackend}}
	if err := CheckFixture(ready); err != nil {
		t.Fatal(err)
	}
	visible, shared := ready, ready
	visible.HostWindow, shared.OperatorIPC = true, true
	wantCode(t, CheckFixture(visible), PermissionDenied)
	wantCode(t, CheckFixture(shared), PermissionDenied)
}
