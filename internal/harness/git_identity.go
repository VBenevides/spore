// Git author and committer identity used by agent shell commands.
package harness

import (
	"errors"
	"os"
	"os/exec"
	"strings"
	"sync"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/protocol"
)

// Git identity bounds.
const (
	MaxGitNameBytes  = 256
	MaxGitEmailBytes = 254
)

func cleanGitValue(value string, max int) (string, bool) {
	value = strings.TrimSpace(value)
	if value == "" || len(value) > max || strings.ContainsRune(value, 0) || hasControl(value) {
		return "", false
	}
	return value, true
}

func hasControl(value string) bool {
	for _, r := range value {
		if unicode.IsControl(r) {
			return true
		}
	}
	return false
}

// GitIdentity holds explicit local overrides. A nil field inherits from Git
// config; a pointer to "" is explicitly empty.
type GitIdentity struct {
	protocol.Closed
	Name  *string `json:"name" wire:"default"`
	Email *string `json:"email" wire:"default"`
}

// ValidateGitIdentity checks explicit values.
func (g GitIdentity) ValidateGitIdentity() error {
	if g.Name != nil && *g.Name != "" {
		if cleaned, ok := cleanGitValue(*g.Name, MaxGitNameBytes); !ok || cleaned != *g.Name {
			return errors.New("invalid Git author name; use 1 to 256 visible bytes")
		}
	}
	if g.Email != nil && *g.Email != "" {
		cleaned, ok := cleanGitValue(*g.Email, MaxGitEmailBytes)
		if !ok || cleaned != *g.Email || !ValidGitEmail(*g.Email) {
			return errors.New("invalid Git author email; use a bounded address without spaces")
		}
	}
	return nil
}

// ValidGitEmail checks the address form.
func ValidGitEmail(email string) bool {
	local, domain, found := strings.Cut(email, "@")
	if !found || local == "" || domain == "" || strings.Contains(domain, "@") {
		return false
	}
	if len(local)+len(domain) >= MaxGitEmailBytes {
		return false
	}
	for _, r := range email {
		if unicode.IsSpace(r) || unicode.IsControl(r) {
			return false
		}
	}
	return true
}

// GitSource is where an inherited value came from.
type GitSource int

// Git identity sources.
const (
	GitLocal GitSource = iota
	GitGlobal
)

// Inherited is a value read from Git config.
type Inherited struct {
	Value  string
	Source GitSource
}

// ResolvedGitIdentity is the effective identity.
type ResolvedGitIdentity struct {
	Name           *string
	Email          *string
	NameInherited  *Inherited
	EmailInherited *Inherited
}

// Environment lists the variables for a worker.
func (r ResolvedGitIdentity) Environment() [][2]string {
	var environment [][2]string
	if r.Name != nil {
		environment = append(environment, [2]string{"GIT_AUTHOR_NAME", *r.Name}, [2]string{"GIT_COMMITTER_NAME", *r.Name})
	}
	if r.Email != nil {
		environment = append(environment, [2]string{"GIT_AUTHOR_EMAIL", *r.Email}, [2]string{"GIT_COMMITTER_EMAIL", *r.Email})
	}
	return environment
}

// gitScope is the identity that one configuration scope sets.
type gitScope struct {
	source GitSource
	values map[string]string
}

func readGitScope(workspace, scope, global string, hasGlobal bool) map[string]string {
	command := exec.Command("git", "-C", workspace, "config", scope, "-z", "--get-regexp", `^user\.(name|email)$`)
	environment := append([]string{}, os.Environ()...)
	environment = append(environment, "GIT_OPTIONAL_LOCKS=0", "GIT_CONFIG_NOSYSTEM=1", "LC_ALL=C")
	if hasGlobal {
		environment = append(environment, "GIT_CONFIG_GLOBAL="+global)
	}
	command.Env = environment
	command.Stdin = nil
	output, err := command.Output()
	if err != nil {
		return nil
	}
	values := map[string]string{}
	for entry := range strings.SplitSeq(string(output), "\x00") {
		// The last value of a key wins, as in "git config --get".
		if key, value, found := strings.Cut(entry, "\n"); found {
			values[key] = value
		}
	}
	return values
}

// gitScopes reads the local and the global scope at the same time, with one
// process for each.
func gitScopes(workspace, global string, hasGlobal bool) []gitScope {
	scopes := []gitScope{{source: GitLocal}, {source: GitGlobal}}
	var reads sync.WaitGroup
	reads.Go(func() { scopes[0].values = readGitScope(workspace, "--local", global, hasGlobal) })
	scopes[1].values = readGitScope(workspace, "--global", global, hasGlobal)
	reads.Wait()
	return scopes
}

// gitConfigured is the first valid value of key. The local scope is first.
func gitConfigured(scopes []gitScope, key string) (Inherited, bool) {
	limit := MaxGitEmailBytes
	if key == "user.name" {
		limit = MaxGitNameBytes
	}
	for _, scope := range scopes {
		output, ok := scope.values[key]
		if !ok || !utf8.ValidString(output) {
			continue
		}
		if value, ok := cleanGitValue(output, limit); ok && (key != "user.email" || ValidGitEmail(value)) {
			return Inherited{Value: value, Source: scope.source}, true
		}
	}
	return Inherited{}, false
}

// ResolveGitIdentity uses explicit overrides, then local, then global config.
func ResolveGitIdentity(workspace string, identity GitIdentity) ResolvedGitIdentity {
	return ResolveGitIdentityWithGlobal(workspace, identity, "", false)
}

// ResolveGitIdentityWithGlobal resolves with an explicit global config file.
func ResolveGitIdentityWithGlobal(workspace string, identity GitIdentity, global string, hasGlobal bool) ResolvedGitIdentity {
	var resolved ResolvedGitIdentity
	scopes := sync.OnceValue(func() []gitScope { return gitScopes(workspace, global, hasGlobal) })
	if identity.Name != nil {
		if *identity.Name == "" {
			empty := ""
			resolved.Name = &empty
		} else if value, ok := cleanGitValue(*identity.Name, MaxGitNameBytes); ok {
			resolved.Name = &value
		}
	}
	if resolved.Name == nil {
		if inherited, ok := gitConfigured(scopes(), "user.name"); ok {
			resolved.Name = &inherited.Value
			copied := inherited
			resolved.NameInherited = &copied
		}
	}
	if identity.Email != nil {
		if *identity.Email == "" {
			empty := ""
			resolved.Email = &empty
		} else if value, ok := cleanGitValue(*identity.Email, MaxGitEmailBytes); ok {
			resolved.Email = &value
		}
	}
	if resolved.Email == nil {
		if inherited, ok := gitConfigured(scopes(), "user.email"); ok {
			resolved.Email = &inherited.Value
			copied := inherited
			resolved.EmailInherited = &copied
		}
	}
	return resolved
}
