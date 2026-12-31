package harness

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/policy"
)

// The names of the path lists.
const (
	ListDenyRead        = "deny_read"
	ListDenyWrite       = "deny_write"
	ListAllowExceptions = "allow_exceptions"
	ListWritableRoots   = "writable_roots"
)

// The limits of one path list.
const (
	maxPathRows     = 32
	maxPathRowBytes = 256
)

// DangerousWritableRoots can never be writable roots.
var DangerousWritableRoots = []string{"/", "/etc", "/usr", "/var", "/proc", "/dev", "/boot", "/sys"}

const globSyntax = `*?[]{}\`

func listRows(paths *policy.DenyPaths, list string) (*[]string, bool) {
	switch list {
	case ListDenyRead:
		return &paths.DenyRead, true
	case ListDenyWrite:
		return &paths.DenyWrite, true
	case ListAllowExceptions:
		return &paths.AllowExceptions, true
	case ListWritableRoots:
		return &paths.WritableRoots, true
	}
	return nil, false
}

// CurrentDenyPaths gives the saved lists, or the defaults.
func CurrentDenyPaths(stateDir string) policy.DenyPaths {
	paths, err := policy.LoadDenyPaths(stateDir)
	if err != nil {
		return policy.DefaultDenyPaths()
	}
	return paths
}

// PathListWarning explains a list that has no effect or no protection.
func PathListWarning(paths policy.DenyPaths, list string) string {
	switch {
	case list == ListDenyRead && len(paths.DenyRead) == 0:
		return "deny_read is empty: no path is permanently denied in any approval mode"
	case list == ListAllowExceptions && len(paths.AllowExceptions) > 0 &&
		!slices.ContainsFunc(paths.AllowExceptions, func(row string) bool { return slices.Contains(paths.DenyRead, row) }):
		return "every exception matches no deny_read row, so no exception has an effect"
	}
	return ""
}

func expandHome(row, home string) (string, error) {
	rest, ok := strings.CutPrefix(row, "~/")
	switch {
	case !ok:
		return row, nil
	case !filepath.IsAbs(home):
		return "", errors.New("HOME is not set, so `~/` cannot be expanded")
	case strings.HasPrefix(rest, "/"):
		return rest, nil
	}
	return strings.TrimRight(home, "/") + "/" + rest, nil
}

// samePath compares by components, so "//etc/" is "/etc".
func samePath(a, b string) bool { return policy.HasPathPrefix(a, b) && policy.HasPathPrefix(b, a) }

func refusedRoot(path string) bool {
	return slices.ContainsFunc(DangerousWritableRoots, func(root string) bool { return samePath(path, root) })
}

func validateWritableRow(row string) (string, error) {
	home, hasHome := os.LookupEnv("HOME")
	row, err := expandHome(row, home)
	if err != nil {
		return "", err
	}
	if !filepath.IsAbs(row) {
		return "", errors.New("a writable root must be an absolute path")
	}
	if info, err := os.Stat(row); err != nil || !info.IsDir() {
		if refusedRoot(row) {
			return "", fmt.Errorf("this writable root is refused: %s", row)
		}
		return "", fmt.Errorf("a writable root must be an existing directory: %s", row)
	}
	resolved, err := filepath.EvalSymlinks(row)
	if err != nil {
		resolved = row
	}
	if refusedRoot(resolved) {
		return "", fmt.Errorf("this writable root is refused: %s", resolved)
	}
	// A HOME that is a symbolic link must not hide the home directory.
	if hasHome && home != "" {
		real, err := filepath.EvalSymlinks(home)
		if samePath(resolved, home) || (err == nil && samePath(resolved, real)) {
			return "", errors.New("the whole home directory cannot be a writable root")
		}
	}
	return row, nil
}

func validatePathRow(list, row string) (string, error) {
	switch trimmed := strings.TrimSpace(row); {
	case trimmed == "":
		return "", errors.New("the row is empty; type a path or pattern")
	case trimmed != row:
		return "", errors.New("the row has leading or trailing spaces")
	case len(row) > maxPathRowBytes:
		return "", fmt.Errorf("the row is longer than %d bytes", maxPathRowBytes)
	case strings.ContainsFunc(row, unicode.IsControl):
		return "", errors.New("the row contains a control character")
	case list == ListWritableRoots:
		return validateWritableRow(row)
	}
	if err := policy.ValidateRows("row", []string{row}); err != nil {
		return "", err
	}
	return row, nil
}

// EditDenyPaths applies "add", "update", "delete" or "reset" and saves the
// lists. A negative index means that no row is selected.
func EditDenyPaths(stateDir, list, action string, index int, value string) (policy.DenyPaths, error) {
	paths := CurrentDenyPaths(stateDir)
	save := func() (policy.DenyPaths, error) {
		if err := policy.SaveDenyPaths(stateDir, paths); err != nil {
			return policy.DenyPaths{}, fmt.Errorf("the lists were not saved: %w", err)
		}
		return paths, nil
	}
	fail := func(err error) (policy.DenyPaths, error) { return policy.DenyPaths{}, err }
	if action == "reset" {
		paths = policy.DefaultDenyPaths()
		return save()
	}
	rows, ok := listRows(&paths, list)
	if !ok {
		return fail(fmt.Errorf("unknown path list: %s", list))
	}
	switch action {
	case "add":
		row, err := validatePathRow(list, value)
		if err != nil {
			return fail(err)
		}
		if slices.Contains(*rows, row) {
			return fail(fmt.Errorf("this row already exists in %s: %s", list, row))
		}
		if len(*rows) >= maxPathRows {
			return fail(fmt.Errorf("%s already has %d rows, the maximum", list, maxPathRows))
		}
		*rows = append(*rows, row)
	case "update":
		if index < 0 {
			return fail(errors.New("no row is selected"))
		}
		row, err := validatePathRow(list, value)
		if err != nil {
			return fail(err)
		}
		if at := slices.Index(*rows, row); at >= 0 && at != index {
			return fail(fmt.Errorf("this row already exists in %s: %s", list, row))
		}
		if index >= len(*rows) {
			return fail(errors.New("the selected row no longer exists"))
		}
		(*rows)[index] = row
	case "delete":
		if index < 0 {
			return fail(errors.New("no row is selected"))
		}
		if index >= len(*rows) {
			return fail(errors.New("the selected row no longer exists"))
		}
		*rows = slices.Delete(*rows, index, index+1)
	default:
		return fail(fmt.Errorf("unknown path action: %s", action))
	}
	return save()
}

func canonicalPath(path string) (string, bool) {
	if !filepath.IsAbs(path) {
		return "", false
	}
	if resolved, err := filepath.EvalSymlinks(path); err == nil {
		return resolved, true
	}
	return path, true
}

func literalRow(row, home string) (string, bool) {
	expanded, err := expandHome(row, home)
	if err != nil {
		return "", false
	}
	text := strings.TrimSuffix(expanded, "/**")
	if strings.ContainsAny(text, globSyntax) {
		return "", false
	}
	return canonicalPath(text)
}

func globPrefix(row, home string) (string, bool) {
	expanded, err := expandHome(row, home)
	if err != nil {
		return "", false
	}
	wildcard := strings.IndexAny(expanded, globSyntax)
	if wildcard < 0 {
		return "", false
	}
	end := strings.LastIndexByte(expanded[:wildcard], '/')
	if end < 0 {
		return "", false
	}
	return canonicalPath(expanded[:max(end, 1)])
}

func writeDenied(rule, path, home string) bool {
	matcher, err := policy.NewDenyMatcher(policy.DenyPaths{DenyWrite: []string{rule}}, home)
	if err != nil {
		return false
	}
	_, denied := matcher.Check(path, policy.Write)
	return denied
}

func rootOverlap(target, rule, home string) (possible, partial, found bool) {
	root, hasRoot := literalRow(target, home)
	base, hasBase := literalRow(rule, home)
	var rootDenied, overlap bool
	if hasRoot && hasBase {
		rootDenied = policy.HasPathPrefix(root, base)
		overlap = rootDenied || policy.HasPathPrefix(base, root)
	} else {
		rootDenied = hasRoot && writeDenied(rule, root, home)
		overlap = rootDenied || (hasBase && writeDenied(target, base, home)) || target == rule
	}
	if !overlap {
		left, hasLeft := root, hasRoot
		if !hasLeft {
			left, hasLeft = globPrefix(target, home)
		}
		right, hasRight := base, hasBase
		if !hasRight {
			right, hasRight = globPrefix(rule, home)
		}
		possible = !hasLeft || !hasRight || policy.HasPathPrefix(left, right) || policy.HasPathPrefix(right, left)
	}
	return possible, !rootDenied, overlap || possible
}

// PathConflict is a writable root that a deny rule overrides.
type PathConflict struct {
	WinnerList    string `json:"winner_list"`
	WinnerIndex   int    `json:"winner_index"`
	ShadowedList  string `json:"shadowed_list"`
	ShadowedIndex int    `json:"shadowed_index"`
	Message       string `json:"message"`
	Kind          string `json:"kind"`
}

// PathConflicts lists the overlaps of the writable roots with the deny lists.
func PathConflicts(paths policy.DenyPaths, home string) []PathConflict {
	result := []PathConflict{}
	for targetIndex, target := range paths.WritableRoots {
		for _, deny := range []struct {
			list string
			rows []string
		}{{ListDenyRead, paths.DenyRead}, {ListDenyWrite, paths.DenyWrite}} {
			for denyIndex, rule := range deny.rows {
				possible, partial, found := rootOverlap(target, rule, home)
				if !found {
					continue
				}
				kind, prefix := "blocking", ""
				if partial {
					kind, prefix = "partial", "partial "
				}
				if possible {
					kind, prefix = "possible", "possible "+prefix
				}
				message := fmt.Sprintf("%soverlap: %s wins over %s (%s)", prefix, deny.list, ListWritableRoots, rule)
				result = append(result, PathConflict{deny.list, denyIndex, ListWritableRoots, targetIndex, message, kind})
			}
		}
	}
	return result
}
