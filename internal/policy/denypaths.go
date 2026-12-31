package policy

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"slices"
	"strings"
	"sync"
	"syscall"
)

// Access is the kind of use of a path.
type Access int

const (
	Read Access = iota
	Write
)

func (a Access) verb() string {
	if a == Write {
		return "write"
	}
	return "read"
}

const (
	maxDenyRows     = 32
	maxPatternBytes = 256

	// DenyFileName is the saved path rules file in the state directory.
	DenyFileName     = "path-permissions.json"
	denyFileVersion  = 1
	maxDenyFileBytes = 64 * 1024
)

var (
	defaultDenyRead = []string{
		"~/.ssh/**", "~/.aws/**", "~/.gnupg/**", "~/.kube/**", "~/.docker/config.json",
		"~/.config/gcloud/**", "~/.azure/**", "~/.config/gh/**", "~/.config/op/**",
		"~/.password-store/**", "~/.spore/auth/**", "~/.spore/auth.json", "~/.spore/auth.lock",
		"~/.local/share/spore/auth/**", "~/.local/share/spore/auth.json", "~/.netrc",
		"~/.git-credentials", "~/.pypirc", "~/.npmrc", "~/.cargo/credentials",
		"~/.cargo/credentials.toml", "**/.env", "**/.env.*", "**/*.pem", "**/id_rsa*",
		"**/id_ed25519*",
	}
	defaultDenyWrite = []string{
		"~/.spore/approval-grants.json", "~/.spore/approval-policy.json",
		"~/.spore/approval-profile.jsonl", "~/.spore/path-permissions.json",
		"~/.local/share/spore/path-permissions.json",
	}
	defaultAllowExceptions = []string{"**/.env.example", "**/.env.sample"}

	// StateDenyRead and StateDenyWrite are relative to the state directory.
	StateDenyRead  = []string{"auth/**", "auth.json", "auth.lock", "agents/**"}
	StateDenyWrite = []string{
		"approval-grants.json", "approval-policy.json", "approval-profile.jsonl",
		"path-permissions.json",
	}
)

// DenyPaths are the path rules that no approval can pass.
type DenyPaths struct {
	DenyRead        []string `json:"deny_read"`
	DenyWrite       []string `json:"deny_write"`
	AllowExceptions []string `json:"allow_exceptions"`
	WritableRoots   []string `json:"writable_roots"`
}

// DefaultDenyPaths returns the built-in rules.
func DefaultDenyPaths() DenyPaths {
	return DenyPaths{
		DenyRead:        slices.Clone(defaultDenyRead),
		DenyWrite:       slices.Clone(defaultDenyWrite),
		AllowExceptions: slices.Clone(defaultAllowExceptions),
		WritableRoots:   []string{},
	}
}

func (p DenyPaths) Equal(other DenyPaths) bool {
	return slices.Equal(p.DenyRead, other.DenyRead) && slices.Equal(p.DenyWrite, other.DenyWrite) &&
		slices.Equal(p.AllowExceptions, other.AllowExceptions) && slices.Equal(p.WritableRoots, other.WritableRoots)
}

func (p DenyPaths) clone() DenyPaths {
	return DenyPaths{
		slices.Clone(p.DenyRead), slices.Clone(p.DenyWrite),
		slices.Clone(p.AllowExceptions), slices.Clone(p.WritableRoots),
	}
}

// Validate checks every pattern.
func (p DenyPaths) Validate() error {
	if err := ValidateRows("deny_read", p.DenyRead); err != nil {
		return err
	}
	if err := ValidateRows("deny_write", p.DenyWrite); err != nil {
		return err
	}
	return ValidateRows("allow_exceptions", p.AllowExceptions)
}

// ValidateRows checks one list of patterns.
func ValidateRows(label string, rows []string) error {
	if len(rows) > maxDenyRows {
		return fmt.Errorf("%s has %d rows; the maximum is %d", label, len(rows), maxDenyRows)
	}
	for i, row := range rows {
		switch {
		case strings.TrimSpace(row) == "":
			return fmt.Errorf("%s[%d] is empty", label, i)
		case len(row) > maxPatternBytes:
			return fmt.Errorf("%s[%d] is %d bytes; patterns are limited to %d", label, i, len(row), maxPatternBytes)
		case strings.ContainsRune(row, 0):
			return fmt.Errorf("%s[%d] contains a NUL byte", label, i)
		}
		if _, err := compileGlob(row, true); err != nil {
			return fmt.Errorf("%s[%d] is invalid: %w", label, i, err)
		}
	}
	return nil
}

type denyRule struct {
	pattern  string
	matcher  *glob
	baseText string // set when the base of "x/**" has no glob syntax
	base     *glob
}

func (r *denyRule) match(value string) bool {
	return r.matcher.match(value) || (r.baseText != "" && r.baseText == value) ||
		(r.base != nil && r.base.match(value))
}

// DenyMatcher is a compiled form of DenyPaths.
type DenyMatcher struct {
	read, write, exceptions []denyRule
}

// Denial names the list and rule that block a path.
type Denial struct{ List, Rule string }

func compileDenyRules(label string, rows []string, home string) ([]denyRule, error) {
	rules := make([]denyRule, 0, len(rows))
	for i, row := range rows {
		expanded := row
		if rest, ok := strings.CutPrefix(row, "~/"); ok {
			expanded = strings.TrimRight(lossy(home), "/") + "/" + rest
		}
		build := func(text string) (*glob, error) {
			g, err := compileGlob(text, true)
			if err != nil {
				return nil, fmt.Errorf("%s[%d] is invalid: %w", label, i, err)
			}
			return g, nil
		}
		rule := denyRule{pattern: row}
		var err error
		if base, ok := strings.CutSuffix(expanded, "/**"); ok && base != "" {
			if strings.ContainsAny(base, `*?[]{}\`) {
				if rule.base, err = build(base); err != nil {
					return nil, err
				}
			} else {
				rule.baseText = base
			}
		}
		if rule.matcher, err = build(expanded); err != nil {
			return nil, err
		}
		rules = append(rules, rule)
	}
	return rules, nil
}

// NewDenyMatcher validates and compiles the rules.
func NewDenyMatcher(paths DenyPaths, home string) (*DenyMatcher, error) {
	if err := paths.Validate(); err != nil {
		return nil, err
	}
	var m DenyMatcher
	var err error
	if m.read, err = compileDenyRules("deny_read", paths.DenyRead, home); err != nil {
		return nil, err
	}
	if m.write, err = compileDenyRules("deny_write", paths.DenyWrite, home); err != nil {
		return nil, err
	}
	if m.exceptions, err = compileDenyRules("allow_exceptions", paths.AllowExceptions, home); err != nil {
		return nil, err
	}
	return &m, nil
}

func pathVariants(path string) []string {
	variants := []string{lossy(path)}
	for _, suffix := range pathSuffixes(path) {
		variants = append(variants, lossy(suffix))
	}
	return variants
}

func firstMatch(rules []denyRule, variants []string) (string, bool) {
	for i := range rules {
		if slices.ContainsFunc(variants, rules[i].match) {
			return rules[i].pattern, true
		}
	}
	return "", false
}

// publicBundle is the certifi bundle. It holds public certificates, and Python
// needs it for TLS, so publicRule does not cover it. Other rules still do.
const (
	publicBundle = "/certifi/cacert.pem"
	publicRule   = "**/*.pem"
)

func (m *DenyMatcher) readRule(path string, variants []string) (string, bool) {
	bundle := strings.HasSuffix(path, publicBundle)
	for i := range m.read {
		if (!bundle || m.read[i].pattern != publicRule) && slices.ContainsFunc(variants, m.read[i].match) {
			return m.read[i].pattern, true
		}
	}
	return "", false
}

// Check reports the rule that denies the access. A deny_write rule wins over an
// exception. An exception only lifts a deny_read rule.
func (m *DenyMatcher) Check(path string, access Access) (Denial, bool) {
	variants := pathVariants(path)
	if access == Write {
		if rule, ok := firstMatch(m.write, variants); ok {
			return Denial{"deny_write", rule}, true
		}
	}
	if rule, ok := m.readRule(path, variants); ok {
		if _, excepted := firstMatch(m.exceptions, variants); !excepted {
			return Denial{"deny_read", rule}, true
		}
	}
	return Denial{}, false
}

// Opens reports a path with a secret name that stays readable: an exception
// names it, or it is the public bundle. A deny_write rule keeps it hidden.
func (m *DenyMatcher) Opens(path string) bool {
	variants := pathVariants(path)
	if _, protected := firstMatch(m.write, variants); protected {
		return false
	}
	if _, excepted := firstMatch(m.exceptions, variants); excepted {
		return true
	}
	_, denied := m.readRule(path, variants)
	return !denied && strings.HasSuffix(path, publicBundle)
}

// TouchesDeniedPrefix reports a path that any deny rule matches.
func (m *DenyMatcher) TouchesDeniedPrefix(path string) bool {
	variants := pathVariants(path)
	_, read := firstMatch(m.read, variants)
	_, write := firstMatch(m.write, variants)
	return read || write
}

type compiledDeny struct {
	paths   DenyPaths
	home    string
	matcher *DenyMatcher
}

var (
	compiledMu sync.Mutex
	compiled   []compiledDeny
)

// Matcher compiles the rules and keeps the last few results.
func (p DenyPaths) Matcher(home string) (*DenyMatcher, error) {
	compiledMu.Lock()
	defer compiledMu.Unlock()
	for _, entry := range compiled {
		if entry.home == home && entry.paths.Equal(p) {
			return entry.matcher, nil
		}
	}
	matcher, err := NewDenyMatcher(p, home)
	if err != nil {
		return nil, err
	}
	if len(compiled) >= 4 {
		compiled = compiled[1:]
	}
	compiled = append(compiled, compiledDeny{p.clone(), home, matcher})
	return matcher, nil
}

// Load errors of the saved path rules.
var (
	ErrDenySymlink    = errors.New(DenyFileName + " is a symbolic link")
	ErrDenyNotRegular = errors.New(DenyFileName + " is not a regular file")
	ErrDenyTooLarge   = fmt.Errorf("%s is larger than %d bytes", DenyFileName, maxDenyFileBytes)
	ErrDenyPublic     = errors.New(DenyFileName + " must be readable by its owner only")
	ErrDenyUnreadable = errors.New(DenyFileName + " cannot be read")
	ErrDenyInvalid    = errors.New(DenyFileName + " is invalid")
	ErrDenyNewer      = errors.New(DenyFileName + " has the newer version")
)

type denyLoad struct {
	state pathState
	paths DenyPaths
	err   error
}

var (
	denyLoadMu sync.Mutex
	denyLoads  = map[string]denyLoad{}
)

// LoadDenyPaths reads the saved rules. A missing file gives the default rules.
func LoadDenyPaths(stateDir string) (DenyPaths, error) {
	path := joinPath(stateDir, DenyFileName)
	state, err := readPathState(path)
	if err != nil {
		return DenyPaths{}, ErrDenyUnreadable
	}
	if info, err := os.Lstat(path); err == nil && info.Mode()&fs.ModeSymlink != 0 {
		return DenyPaths{}, ErrDenySymlink
	}
	denyLoadMu.Lock()
	defer denyLoadMu.Unlock()
	if cached, ok := denyLoads[path]; ok && cached.state == state {
		return cached.paths.clone(), cached.err
	}
	paths, loadErr := loadDenyFile(path, state)
	if now, err := readPathState(path); err == nil && now == state {
		if _, known := denyLoads[path]; !known && len(denyLoads) >= 32 {
			clear(denyLoads)
		}
		denyLoads[path] = denyLoad{state, paths, loadErr}
	}
	return paths.clone(), loadErr
}

func loadDenyFile(path string, state pathState) (paths DenyPaths, err error) {
	if !state.present {
		return DefaultDenyPaths(), nil
	}
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if errors.Is(err, fs.ErrNotExist) {
		return DefaultDenyPaths(), nil
	}
	if err != nil {
		return DenyPaths{}, ErrDenyUnreadable
	}
	defer func() {
		if closeErr := file.Close(); closeErr != nil && err == nil {
			paths, err = DenyPaths{}, ErrDenyUnreadable
		}
	}()
	info, err := file.Stat()
	switch {
	case err != nil:
		return DenyPaths{}, ErrDenyUnreadable
	case !info.Mode().IsRegular():
		return DenyPaths{}, ErrDenyNotRegular
	case info.Size() > maxDenyFileBytes:
		return DenyPaths{}, ErrDenyTooLarge
	case info.Mode().Perm()&0o077 != 0:
		return DenyPaths{}, ErrDenyPublic
	}
	data, err := io.ReadAll(io.LimitReader(file, maxDenyFileBytes+1))
	if err != nil {
		return DenyPaths{}, ErrDenyUnreadable
	}
	if len(data) > maxDenyFileBytes {
		return DenyPaths{}, ErrDenyTooLarge
	}
	return parseDenyFile(data)
}

func parseDenyFile(data []byte) (DenyPaths, error) {
	invalid := func(reason any) (DenyPaths, error) {
		return DenyPaths{}, fmt.Errorf("%w: %v", ErrDenyInvalid, reason)
	}
	var members map[string]jsontext.Value
	if err := json.Unmarshal(data, &members); err != nil {
		return invalid(err)
	}
	paths := DefaultDenyPaths()
	lists := map[string]*[]string{
		"deny_read": &paths.DenyRead, "deny_write": &paths.DenyWrite,
		"allow_exceptions": &paths.AllowExceptions, "writable_roots": &paths.WritableRoots,
	}
	var version uint32
	seen := false
	for name, value := range members {
		var target any = lists[name]
		if name == "version" {
			target, seen = &version, true
		} else if lists[name] == nil {
			return invalid("unknown field " + quoteRust(name))
		}
		if value.Kind() == 'n' {
			return invalid(name + " is null")
		}
		if err := json.Unmarshal(value, target); err != nil {
			return invalid(err)
		}
	}
	if !seen {
		return invalid("missing field `version`")
	}
	if version > denyFileVersion {
		return DenyPaths{}, fmt.Errorf("%w %d", ErrDenyNewer, version)
	}
	if err := paths.Validate(); err != nil {
		return invalid(err)
	}
	return paths, nil
}

// SaveDenyPaths replaces the saved rules with mode 0600.
func SaveDenyPaths(stateDir string, paths DenyPaths) (err error) {
	if err := paths.Validate(); err != nil {
		return err
	}
	saved := struct {
		Version         uint32   `json:"version"`
		DenyRead        []string `json:"deny_read"`
		DenyWrite       []string `json:"deny_write"`
		AllowExceptions []string `json:"allow_exceptions"`
		WritableRoots   []string `json:"writable_roots"`
	}{denyFileVersion, paths.DenyRead, paths.DenyWrite, paths.AllowExceptions, paths.WritableRoots}
	data, err := json.Marshal(saved, jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	// os.CreateTemp creates the file with mode 0600.
	temporary, err := os.CreateTemp(stateDir, ".tmp*")
	if err != nil {
		return err
	}
	defer func() {
		if removeErr := os.Remove(temporary.Name()); removeErr != nil && !errors.Is(removeErr, fs.ErrNotExist) {
			err = errors.Join(err, removeErr)
		}
	}()
	defer func() {
		if closeErr := temporary.Close(); closeErr != nil {
			err = errors.Join(err, closeErr)
		}
	}()
	if _, err := temporary.Write(data); err != nil {
		return err
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	if err := os.Rename(temporary.Name(), joinPath(stateDir, DenyFileName)); err != nil {
		return err
	}
	dir, err := os.Open(stateDir)
	if err != nil {
		return err
	}
	defer func() {
		if closeErr := dir.Close(); closeErr != nil {
			err = errors.Join(err, closeErr)
		}
	}()
	return dir.Sync()
}
