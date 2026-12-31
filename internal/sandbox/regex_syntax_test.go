package sandbox

import "testing"

// Each answer is from the Rust regex crate.
func TestSearchRegexFollowsRustSyntax(t *testing.T) {
	for _, c := range []struct {
		pattern, text string
		match         bool
	}{
		{`^a{ 1 , 2 }$`, "aa", true},
		{`^[---a]+$`, "-a", true},
		{`^[---a-z]$`, "a", true},
		{`^[^---\dz]$`, "x", true},
		{`^[[a-c]-9]+$`, "a-9", true},
		{`^[!-[]$`, "A", true},
		{`[&&--a]`, "a", false},
		{`((?i)x)a`, "xA", false},
		{`((?i)x)a`, "Xa", true},
	} {
		match, err := compileSearchRegex(c.pattern, false)
		if err != nil {
			t.Error(c.pattern, err)
		} else if match(c.text) != c.match {
			t.Error(c.pattern, c.text, !c.match)
		}
	}
	for _, pattern := range []string{`(?<a>x)(?<a>y)`, `(?<1>x)`, `[a-\d]`, `a{ , }`} {
		if _, err := compileSearchRegex(pattern, false); err == nil {
			t.Error("accepted", pattern)
		}
	}
}
