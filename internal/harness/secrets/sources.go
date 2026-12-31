package secrets

import (
	"encoding/json/v2"
	"net/url"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unicode/utf8"
)

// Every value of a secret file is hidden, whatever its name. A filter holds no
// more than these of the values that have no sensitive name, so they leave room
// for the others.
const (
	maxExtraValues = 2048
	maxExtraBytes  = 64 << 10
)

type format uint8

const (
	notSecret format = iota
	dotenv
	// A template holds placeholders, so only its sensitive names count.
	template
	settings
	netrc
	gitCredentials
	privateKey
	jsonFile
	yamlFile
)

// formatOf names the syntax of a secret file.
func formatOf(path string) format {
	name, parent := filepath.Base(path), filepath.Base(filepath.Dir(path))
	switch {
	case name == ".env.example" || name == ".env.sample" || name == ".env.template" || name == ".env.dist":
		return template
	case name == ".env" || strings.HasPrefix(name, ".env."):
		return dotenv
	case name == ".netrc":
		return netrc
	case name == ".git-credentials":
		return gitCredentials
	case strings.HasSuffix(name, ".pem") || strings.HasPrefix(name, "id_rsa") || strings.HasPrefix(name, "id_ed25519") ||
		strings.HasPrefix(name, "id_ecdsa"):
		return privateKey
	case name == ".npmrc" || name == "npmrc" || name == ".pypirc" || name == "pip.conf" || name == "pip.ini" ||
		name == "credentials.toml" || name == "credentials" && (parent == ".aws" || parent == ".cargo"):
		return settings
	case name == "application_default_credentials.json" || name == "config.json" && parent == ".docker":
		return jsonFile
	case name == "hosts.yml" && parent == "gh" || name == "config" && parent == ".kube":
		return yamlFile
	}
	return notSecret
}

// homeFiles are the credential files of a user.
var homeFiles = []string{
	".aws/credentials", ".cargo/credentials", ".cargo/credentials.toml", ".config/gcloud/application_default_credentials.json",
	".config/gh/hosts.yml", ".config/pip/pip.conf", ".docker/config.json", ".git-credentials", ".kube/config", ".netrc",
	".npmrc", ".pypirc", ".ssh/id_ecdsa", ".ssh/id_ed25519", ".ssh/id_rsa",
}

// HomeFiles returns the paths of the credential files in the home folder, to
// pass to NewFilter.
func HomeFiles() []string {
	home, err := os.UserHomeDir()
	if err != nil || !filepath.IsAbs(home) {
		return nil
	}
	var paths []string
	for _, name := range homeFiles {
		paths = append(paths, filepath.Join(home, name))
	}
	return paths
}

// collector gathers the values of one discovery pass.
type collector struct {
	// values have a sensitive name, and other holds the rest.
	values, other map[string]bool
	// sources remembers only the first source category, never names or paths.
	sources map[string]source
	// roots are the scanned folders. Their paths are not secrets.
	roots []string
	// limited is set when a value was left out.
	limited bool
}

// extra adds a value that no sensitive name marks. A short one matches too much
// ordinary text to be hidden, and so does a part of a folder path.
func (c *collector) extra(value string) {
	if len(value) < minEncodedBytes || len(value) > maxValueBytes || tooCommon(value) || isKeyName("", value) || strings.ContainsRune(value, 0) || !utf8.ValidString(value) ||
		slices.ContainsFunc(c.roots, func(root string) bool { return strings.Contains(root, value) }) {
		return
	}
	if len(c.other) >= 2*maxExtraValues {
		c.limited = true
		return
	}
	if c.other == nil {
		c.other = map[string]bool{}
	}
	c.other[value] = true
}

// named adds a value of a tool's configuration. A username and a plain web
// address are not secrets, and hiding them would hide them in all other text.
func (c *collector) named(name, value string) error {
	if SensitiveName(name) && len(value) <= maxValueBytes {
		return addNamed(c.values, name, value)
	}
	switch strings.ToLower(name) {
	case "user", "username", "login", "email":
		return nil
	}
	if address, err := url.Parse(value); err == nil && address.Host != "" {
		password, ok := address.User.Password()
		if !ok {
			return nil
		}
		return c.named("password", password)
	}
	c.extra(value)
	return nil
}

// collect reads the values of a secret file other than a dotenv file.
func (c *collector) collect(kind format, text string) error {
	switch kind {
	case privateKey:
		c.keyLines(text)
		return nil
	case jsonFile:
		var document any
		if err := json.Unmarshal([]byte(text), &document); err != nil {
			return err
		}
		return c.member("", document)
	case netrc:
		fields := strings.Fields(text)
		for i := 0; i+1 < len(fields); i++ {
			switch fields[i] {
			case "password", "account":
				if err := c.named(fields[i], fields[i+1]); err != nil {
					return err
				}
				i++
			}
		}
		return nil
	}
	for line := range strings.Lines(text) {
		line = strings.TrimSpace(line)
		if kind == gitCredentials {
			address, err := url.Parse(line)
			if err != nil || address.User == nil {
				continue
			}
			// A token can stand in place of the username.
			secret, ok := address.User.Password()
			if !ok || secret == "x-oauth-basic" {
				secret = address.User.Username()
			}
			if err := c.named("password", secret); err != nil {
				return err
			}
			continue
		}
		separator := "="
		if kind == yamlFile {
			separator = ": "
			line = strings.TrimPrefix(line, "- ")
		}
		name, value, ok := strings.Cut(line, separator)
		if !ok || strings.HasPrefix(line, "#") || strings.HasPrefix(line, ";") {
			continue
		}
		value = strings.TrimSpace(value)
		if len(value) > 1 && (value[0] == '"' || value[0] == '\'') && value[len(value)-1] == value[0] {
			value = value[1 : len(value)-1]
		}
		if err := c.named(strings.TrimSpace(name), value); err != nil {
			return err
		}
	}
	return nil
}

// member adds each string of a JSON value under its member name.
func (c *collector) member(name string, value any) error {
	switch value := value.(type) {
	case string:
		return c.named(name, value)
	case []any:
		for _, item := range value {
			if err := c.member(name, item); err != nil {
				return err
			}
		}
	case map[string]any:
		for child, item := range value {
			if err := c.member(child, item); err != nil {
				return err
			}
		}
	}
	return nil
}

// keyLines adds each line of a private key, so a part of a key is hidden too. A
// certificate or a public key is not a secret.
func (c *collector) keyLines(text string) {
	private := false
	for line := range strings.Lines(text) {
		line = strings.TrimSpace(line)
		switch {
		case strings.HasPrefix(line, "-----"):
			private = strings.HasPrefix(line, "-----BEGIN ") && strings.Contains(line, "PRIVATE KEY")
		case private && !strings.Contains(line, ":"):
			c.extra(line)
		}
	}
}
