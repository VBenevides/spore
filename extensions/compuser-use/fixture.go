package computeruse

// FixtureSpec describes a private graphical environment before any startup.
type FixtureSpec struct {
	Kind BackendKind
	// Available lists the kinds whose prerequisites the host found.
	Available   []BackendKind
	HostWindow  bool
	OperatorIPC bool
}

// CheckFixture refuses a fixture that is absent or not isolated. It never
// installs a prerequisite or selects another kind.
func CheckFixture(spec FixtureSpec) *EngineError {
	if spec.HostWindow || spec.OperatorIPC {
		return Rejected(PermissionDenied)
	}
	for _, kind := range spec.Available {
		if !kind.valid() {
			continue
		}
		if kind == spec.Kind {
			return nil
		}
	}
	return Rejected(Unsupported)
}
