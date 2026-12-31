package secrets

import (
	"errors"
	"strings"
	"unicode"
	"unicode/utf8"
)

const (
	maxValueBytes = 32 << 10
	maxValues     = 4096
)

var errRefused = errors.New("secret discovery failed or exceeded its safety limits")

// SensitiveName matches by substring after it removes punctuation and case. It
// also matches names such as MONKEY. Values, not names, are replaced.
func SensitiveName(name string) bool {
	normalized := strings.Map(func(r rune) rune {
		if r < utf8.RuneSelf && (unicode.IsLetter(r) || unicode.IsDigit(r)) {
			return unicode.ToLower(r)
		}
		return -1
	}, name)
	for _, part := range []string{"key", "secret", "token", "password", "passwd", "passphrase", "credential",
		"authorization", "connectionstring", "databaseurl", "cookie"} {
		if strings.Contains(normalized, part) {
			return true
		}
	}
	return false
}

// tooCommon reports a very short value, a short number, or a setting word, such
// as a test fixture or an expiry setting. It matches so much plain text that
// masking it breaks output and requests.
func tooCommon(value string) bool {
	return len(value) < len("abc") || len(value) < minEncodedBytes && strings.TrimFunc(value, unicode.IsDigit) == "" ||
		settingWords[strings.ToLower(value)]
}

// bareKeys are words that name a secret and are not one. settingWords are
// placeholder and default values of settings.
var bareKeys, settingWords = map[string]bool{}, map[string]bool{}

func init() {
	for _, word := range strings.Fields("none null nil true false yes off undefined unset empty enabled disabled localhost") {
		settingWords[word] = true
	}
	for _, word := range strings.Fields("key secret token password passwd passphrase credential credentials " +
		"authorization cookie apikey secretkey accesskey privatekey clientsecret accesstoken refreshtoken") {
		bareKeys[word] = true
	}
}

func letters(text string) string {
	return strings.Map(func(r rune) rune {
		if unicode.IsLetter(r) || unicode.IsDigit(r) {
			return unicode.ToLower(r)
		}
		return rune(-len("x"))
	}, text)
}

// isKeyName reports a value that only names a secret: a bare word such as
// password, its own name, or a variable name such as DB_PASSWORD.
func isKeyName(name, value string) bool {
	word := letters(value)
	if word == "" {
		return false
	}
	variable := strings.Contains(value, "_") && SensitiveName(value) &&
		!strings.ContainsFunc(value, func(r rune) bool { return r != '_' && !unicode.IsUpper(r) })
	return bareKeys[word] || word == letters(name) || variable
}

// addNamed adds the value of a sensitive name. A value that is a key name is
// masked only together with its key, so the word alone stays visible.
func addNamed(values map[string]bool, name, value string) error {
	if value == "" || !isKeyName(name, value) {
		return addValue(values, value)
	}
	name = strings.TrimSpace(name)
	for _, pair := range []string{
		name + "=" + value, name + `="` + value + `"`, name + "='" + value + "'",
		name + " = " + value, name + ` = "` + value + `"`,
		name + ": " + value, name + `: "` + value + `"`,
		`"` + name + `":"` + value + `"`, `"` + name + `": "` + value + `"`,
	} {
		if err := addValue(values, pair); err != nil {
			return err
		}
	}
	return nil
}

func addValue(values map[string]bool, value string) error {
	if tooCommon(value) {
		return nil
	}
	if len(value) > maxValueBytes || strings.ContainsRune(value, 0) || !utf8.ValidString(value) {
		return errRefused
	}
	values[value] = true
	if len(values) > maxValues {
		return errRefused
	}
	return nil
}

// closingQuote finds the end quote. Only double quotes allow an escape.
func closingQuote(raw string) int {
	quote, escape := raw[0], false
	for i := 1; i < len(raw); i++ {
		if raw[i] == quote && !escape {
			return i
		}
		escape = raw[i] == '\\' && !escape && quote == '"'
	}
	return -1
}

var unescape = map[byte]string{'n': "\n", 'r': "\r", 't': "\t", '"': `"`, '\\': `\`}

func unescaped(literal string) string {
	var value strings.Builder
	for i := 0; i < len(literal); i++ {
		if literal[i] == '\\' && i+1 < len(literal) {
			if replacement, ok := unescape[literal[i+1]]; ok {
				value.WriteString(replacement)
				i++
				continue
			}
		}
		value.WriteByte(literal[i])
	}
	return value.String()
}

// withoutComment ends an unquoted value at a # that starts a word.
func withoutComment(raw string) string {
	previous := ' '
	for i, r := range raw {
		if r == '#' && unicode.IsSpace(previous) {
			raw = raw[:i]
			break
		}
		previous = r
	}
	return strings.TrimRightFunc(raw, unicode.IsSpace)
}

func trimStart(text string) string { return strings.TrimLeftFunc(text, unicode.IsSpace) }

// parseEnv reads literal dotenv syntax: export, comments, quotes, multiline
// quoted values, and double-quoted escapes. It runs no shell. A value with a
// sensitive name is hidden. extra, when set, gets the other values.
func parseEnv(text string, values map[string]bool, extra func(string)) error {
	lines := strings.Split(strings.TrimSuffix(text, "\n"), "\n")
	for i := range lines {
		lines[i] = strings.TrimSuffix(lines[i], "\r")
	}
	for i := 0; i < len(lines); i++ {
		line := trimStart(strings.TrimLeft(lines[i], "\ufeff"))
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		if rest, ok := strings.CutPrefix(line, "export "); ok {
			line = rest
		} else if rest, ok := strings.CutPrefix(line, "export\t"); ok {
			line = rest
		}
		name, raw, ok := strings.Cut(trimStart(line), "=")
		if !ok {
			continue
		}
		raw = trimStart(raw)
		sensitive := SensitiveName(strings.TrimSpace(name))
		var value string
		if raw != "" && (raw[0] == '"' || raw[0] == '\'') {
			end := closingQuote(raw)
			for end < 0 {
				if i++; i >= len(lines) {
					return errRefused
				}
				raw += "\n" + lines[i]
				if len(raw) > maxValueBytes+2 {
					return errRefused
				}
				end = closingQuote(raw)
			}
			if suffix := trimStart(raw[end+1:]); suffix != "" && !strings.HasPrefix(suffix, "#") {
				return errRefused
			}
			value = raw[1:end]
			if sensitive {
				if err := addNamed(values, name, value); err != nil {
					return err
				}
			} else if extra != nil {
				extra(value)
			}
			if raw[0] == '"' {
				value = unescaped(value)
			}
		} else {
			value = withoutComment(raw)
		}
		if sensitive {
			if err := addNamed(values, name, value); err != nil {
				return err
			}
		} else if extra != nil {
			extra(value)
		}
	}
	return nil
}
