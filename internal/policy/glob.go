package policy

import (
	"errors"
	"fmt"
	"regexp"
	"strings"
	"unicode/utf8"
)

// This file is a port of the glob syntax of the Rust globset crate (0.4.20,
// default options). globset matches bytes. Go regexp matches runes, so the
// pattern and the text both use one rune for each byte.

type globKind uint8

const (
	globLiteral globKind = iota
	globAny
	globZeroOrMore
	globRecursivePrefix
	globRecursiveSuffix
	globRecursiveMiddle
	globClass
	globAlternates
)

type globToken struct {
	kind     globKind
	char     rune
	negated  bool
	ranges   [][2]rune
	branches [][]globToken
}

type globParser struct {
	chars    []rune
	at       int
	prev     rune
	cur      rune
	starts   []int
	branches [][]globToken
}

const noChar rune = -1

var (
	errUnclosedClass     = errors.New("unclosed character class; missing ']'")
	errUnopenedAlternate = errors.New("unopened alternate group; missing '{' (maybe escape '}' with '[}]'?)")
	errUnclosedAlternate = errors.New("unclosed alternate group; missing '}' (maybe escape '{' with '[{]'?)")
	errDanglingEscape    = errors.New(`dangling '\'`)
)

func (p *globParser) bump() rune {
	p.prev = p.cur
	p.cur = noChar
	if p.at < len(p.chars) {
		p.cur = p.chars[p.at]
		p.at++
	}
	return p.cur
}

func (p *globParser) peek() rune {
	if p.at < len(p.chars) {
		return p.chars[p.at]
	}
	return noChar
}

func (p *globParser) push(token globToken) {
	last := len(p.branches) - 1
	p.branches[last] = append(p.branches[last], token)
}

func (p *globParser) star() {
	prev := p.prev
	if p.peek() != '*' {
		p.push(globToken{kind: globZeroOrMore})
		return
	}
	p.bump()
	two := func() {
		p.push(globToken{kind: globZeroOrMore})
		p.push(globToken{kind: globZeroOrMore})
	}
	last := len(p.branches) - 1
	if len(p.branches[last]) == 0 {
		if next := p.peek(); next != noChar && next != '/' {
			two()
		} else {
			p.push(globToken{kind: globRecursivePrefix})
			p.bump()
		}
		return
	}
	if prev != '/' && (len(p.branches) <= 1 || (prev != ',' && prev != '{')) {
		two()
		return
	}
	var suffix bool
	switch next := p.peek(); {
	case next == noChar:
		p.bump()
		suffix = true
	case (next == ',' || next == '}') && len(p.branches) >= 2:
		suffix = true
	case next == '/':
		p.bump()
	default:
		two()
		return
	}
	popped := p.branches[last][len(p.branches[last])-1]
	p.branches[last] = p.branches[last][:len(p.branches[last])-1]
	switch {
	case popped.kind == globRecursivePrefix || popped.kind == globRecursiveSuffix:
		p.push(popped)
	case suffix:
		p.push(globToken{kind: globRecursiveSuffix})
	default:
		p.push(globToken{kind: globRecursiveMiddle})
	}
}

func (p *globParser) class() error {
	var ranges [][2]rune
	negated := false
	if next := p.peek(); next == '!' || next == '^' {
		p.bump()
		negated = true
	}
	first, inRange := true, false
	extend := func(to rune) error {
		last := &ranges[len(ranges)-1]
		last[1] = to
		if last[1] < last[0] {
			return fmt.Errorf("invalid range; '%c' > '%c'", last[0], last[1])
		}
		return nil
	}
loop:
	for {
		c := p.bump()
		switch c {
		case noChar:
			return errUnclosedClass
		case ']':
			if !first {
				break loop
			}
			ranges = append(ranges, [2]rune{']', ']'})
		case '-':
			switch {
			case first:
				ranges = append(ranges, [2]rune{'-', '-'})
			case inRange:
				if err := extend('-'); err != nil {
					return err
				}
				inRange = false
			default:
				inRange = true
			}
		default:
			if inRange {
				if err := extend(c); err != nil {
					return err
				}
			} else {
				ranges = append(ranges, [2]rune{c, c})
			}
			inRange = false
		}
		first = false
	}
	if inRange {
		ranges = append(ranges, [2]rune{'-', '-'})
	}
	p.push(globToken{kind: globClass, negated: negated, ranges: ranges})
	return nil
}

func parseGlob(pattern string, unclosedClass bool) ([]globToken, error) {
	p := &globParser{chars: []rune(pattern), prev: noChar, cur: noChar, branches: [][]globToken{nil}}
	for {
		switch c := p.bump(); c {
		case noChar:
			if len(p.branches) > 1 {
				return nil, errUnclosedAlternate
			}
			return p.branches[0], nil
		case '?':
			p.push(globToken{kind: globAny})
		case '*':
			p.star()
		case '[':
			at, prev := p.at, p.prev
			err := p.class()
			if unclosedClass && errors.Is(err, errUnclosedClass) {
				p.at, p.prev, p.cur = at, prev, '['
				p.push(globToken{kind: globLiteral, char: '['})
			} else if err != nil {
				return nil, err
			}
		case '{':
			p.starts = append(p.starts, len(p.branches))
			p.branches = append(p.branches, nil)
		case '}':
			if len(p.starts) == 0 {
				return nil, errUnopenedAlternate
			}
			start := p.starts[len(p.starts)-1]
			p.starts = p.starts[:len(p.starts)-1]
			alternates := append([][]globToken(nil), p.branches[start:]...)
			p.branches = p.branches[:start]
			p.push(globToken{kind: globAlternates, branches: alternates})
		case ',':
			if len(p.starts) == 0 {
				p.push(globToken{kind: globLiteral, char: ','})
			} else {
				p.branches = append(p.branches, nil)
			}
		case '\\':
			next := p.bump()
			if next == noChar {
				return nil, errDanglingEscape
			}
			p.push(globToken{kind: globLiteral, char: next})
		default:
			p.push(globToken{kind: globLiteral, char: c})
		}
	}
}

func escapeGlobChar(out *strings.Builder, r rune) {
	for _, b := range []byte(string(r)) {
		switch {
		case b > 0x7f:
			fmt.Fprintf(out, `\x%02x`, b)
		case strings.IndexByte(`\.+*?()|[]{}^$#&-~`, b) >= 0:
			out.WriteByte('\\')
			out.WriteByte(b)
		default:
			out.WriteByte(b)
		}
	}
}

func globRegex(out *strings.Builder, tokens []globToken, separator bool) {
	for _, token := range tokens {
		switch token.kind {
		case globLiteral:
			escapeGlobChar(out, token.char)
		case globAny:
			if separator {
				out.WriteString("[^/]")
			} else {
				out.WriteString(".")
			}
		case globZeroOrMore:
			if separator {
				out.WriteString("[^/]*")
			} else {
				out.WriteString(".*")
			}
		case globRecursivePrefix:
			out.WriteString("(?:/?|.*/)")
		case globRecursiveSuffix:
			out.WriteString("/.*")
		case globRecursiveMiddle:
			out.WriteString("(?:/|/.*/)")
		case globClass:
			out.WriteByte('[')
			if token.negated {
				out.WriteByte('^')
			}
			for _, r := range token.ranges {
				escapeGlobChar(out, r[0])
				if r[0] != r[1] {
					out.WriteByte('-')
					escapeGlobChar(out, r[1])
				}
			}
			out.WriteByte(']')
		case globAlternates:
			var parts []string
			for _, branch := range token.branches {
				var part strings.Builder
				globRegex(&part, branch, separator)
				if part.Len() > 0 {
					parts = append(parts, part.String())
				}
			}
			if len(parts) > 0 {
				out.WriteString("(?:" + strings.Join(parts, "|") + ")")
			}
		}
	}
}

// glob is a compiled pattern. Its literal fields are text that every match
// holds. They reject most paths without the regexp.
type glob struct {
	re                     *regexp.Regexp
	prefix, suffix, inside string
}

// literals returns the literal text at the start and the end of the tokens, and
// the longest literal run. Any other token ends a run.
func literals(tokens []globToken) (prefix, suffix, inside string) {
	var run []byte
	atStart := true
	end := func() {
		if atStart {
			prefix, atStart = string(run), false
		}
		if len(run) > len(inside) {
			inside = string(run)
		}
		run = run[:0]
	}
	for _, token := range tokens {
		if token.kind == globLiteral {
			run = utf8.AppendRune(run, token.char)
			continue
		}
		end()
	}
	suffix = string(run)
	end()
	return prefix, suffix, inside
}

// compileGlob builds a matcher. With separator set, "*" and "?" do not match "/".
func compileGlob(pattern string, separator bool) (*glob, error) {
	return buildGlob(pattern, separator, false)
}

// buildGlob can read a "[" without "]" as a literal, as ignore files do.
func buildGlob(pattern string, separator, unclosedClass bool) (*glob, error) {
	wrap := func(err error) error {
		return fmt.Errorf("error parsing glob '%s': %w", pattern, err)
	}
	tokens, err := parseGlob(pattern, unclosedClass)
	if err != nil {
		return nil, wrap(err)
	}
	var out strings.Builder
	out.WriteString("(?s)^")
	if len(tokens) == 1 && tokens[0].kind == globRecursivePrefix {
		out.WriteString(".*")
	} else {
		globRegex(&out, tokens, separator)
	}
	out.WriteString("$")
	re, err := regexp.Compile(out.String())
	if err != nil {
		return nil, wrap(err)
	}
	compiled := &glob{re: re}
	compiled.prefix, compiled.suffix, compiled.inside = literals(tokens)
	return compiled, nil
}

func (g *glob) match(text string) bool {
	if !strings.HasPrefix(text, g.prefix) || !strings.HasSuffix(text, g.suffix) || !strings.Contains(text, g.inside) {
		return false
	}
	for i := 0; i < len(text); i++ {
		if text[i] >= 0x80 {
			wide := make([]rune, len(text))
			for j := range wide {
				wide[j] = rune(text[j])
			}
			return g.re.MatchString(string(wide))
		}
	}
	return g.re.MatchString(text)
}

// NameMatcher compiles a pattern that matches one file name.
func NameMatcher(pattern string) (func(string) bool, error) {
	compiled, err := compileGlob(pattern, true)
	if err != nil {
		return nil, err
	}
	return compiled.match, nil
}

// IgnoreMatcher compiles a pattern of an ignore file.
func IgnoreMatcher(pattern string) (func(string) bool, error) {
	compiled, err := buildGlob(pattern, true, true)
	if err != nil {
		return nil, err
	}
	return compiled.match, nil
}
