package policy

import "errors"

// Mode is the plan or exec mode of a session.
type Mode string

const (
	ModePlan Mode = "plan"
	ModeExec Mode = "exec"
)

// ParseMode accepts the names and the old aliases "ask" and "act".
func ParseMode(value string) (Mode, bool) {
	switch value {
	case "plan", "ask":
		return ModePlan, true
	case "exec", "act":
		return ModeExec, true
	}
	return "", false
}

// UnmarshalText reads a mode or an old alias.
func (m *Mode) UnmarshalText(text []byte) error {
	mode, ok := ParseMode(string(text))
	if !ok {
		return errors.New("mode must be plan or exec")
	}
	*m = mode
	return nil
}

// PermissionMode is the permission preset.
type PermissionMode string

const (
	PermissionStrict     PermissionMode = "strict"
	PermissionGuarded    PermissionMode = "guarded"
	PermissionPermissive PermissionMode = "permissive"
	PermissionYolo       PermissionMode = "yolo"
)

var errPermissionMode = errors.New("permission mode must be strict, guarded, permissive, or yolo")

// ParsePermissionMode accepts the four preset names.
func ParsePermissionMode(value string) (PermissionMode, error) {
	switch mode := PermissionMode(value); mode {
	case PermissionStrict, PermissionGuarded, PermissionPermissive, PermissionYolo:
		return mode, nil
	}
	return "", errPermissionMode
}

// UnmarshalText rejects unknown presets.
func (p *PermissionMode) UnmarshalText(text []byte) error {
	mode, err := ParsePermissionMode(string(text))
	if err != nil {
		return err
	}
	*p = mode
	return nil
}

// Mode is the session mode of the preset.
func (p PermissionMode) Mode() Mode {
	if p == PermissionStrict {
		return ModePlan
	}
	return ModeExec
}

// GuardEnabled reports a preset that uses the guard.
func (p PermissionMode) GuardEnabled() bool { return p == PermissionStrict || p == PermissionGuarded }

// ApprovalsRequired reports a preset that asks the user.
func (p PermissionMode) ApprovalsRequired() bool { return p == PermissionGuarded }
