// Search patterns with the meaning that the Rust regex crate gives them. Go
// reads \w, \d, \s and \b as ASCII, and Go syntax differs from Rust syntax, so
// this file parses a Rust pattern into the tree of package regexp/syntax.

package sandbox

import (
	"regexp/syntax"
	"strconv"
	"strings"
	"sync"
	"unicode"
	"unicode/utf8"
)

// maxRegexInstructions bounds the memory of one compiled pattern.
const maxRegexInstructions = 50_000

// Assertions that package regexp/syntax does not have.
const (
	emptyWordStart     uint32 = 64
	emptyWordEnd       uint32 = 128
	emptyWordStartHalf uint32 = 256
	emptyWordEndHalf   uint32 = 512
	emptyAsciiBoundary uint32 = 1024
	emptyAsciiNoBound  uint32 = 2048
	emptyAsciiStart    uint32 = 4096
	emptyAsciiEnd      uint32 = 8192
	emptyAsciiStartH   uint32 = 16384
	emptyAsciiEndH     uint32 = 32768
)

// firstSentinel begins the private use runes that stand for the assertions
// above. No pattern may contain them.
const firstSentinel rune = 0x100000

type runeRanges [][2]rune

func invalidRegex() error { return denied("invalid search regex") }

type parseError struct{}

func fail() { panic(parseError{}) }

func rangesOf(tables ...*unicode.RangeTable) runeRanges {
	var out runeRanges
	for r := rune(0); r <= unicode.MaxRune; r++ {
		if !unicode.In(r, tables...) {
			continue
		}
		if n := len(out); n > 0 && out[n-1][1] == r-1 {
			out[n-1][1] = r
		} else {
			out = append(out, [2]rune{r, r})
		}
	}
	return out
}

func (ranges runeRanges) complement() runeRanges {
	var out runeRanges
	next := rune(0)
	for _, r := range ranges {
		if r[0] > next {
			out = append(out, [2]rune{next, r[0] - 1})
		}
		next = r[1] + 1
	}
	if next <= unicode.MaxRune {
		out = append(out, [2]rune{next, unicode.MaxRune})
	}
	return out
}

func (ranges runeRanges) union(other runeRanges) runeRanges {
	all := append(append(runeRanges{}, ranges...), other...)
	for i := 1; i < len(all); i++ {
		for j := i; j > 0 && all[j][0] < all[j-1][0]; j-- {
			all[j], all[j-1] = all[j-1], all[j]
		}
	}
	var out runeRanges
	for _, r := range all {
		if n := len(out); n > 0 && r[0] <= out[n-1][1]+1 {
			out[n-1][1] = max(out[n-1][1], r[1])
		} else {
			out = append(out, r)
		}
	}
	return out
}

func (ranges runeRanges) contains(r rune) bool {
	lo, hi := 0, len(ranges)
	for lo < hi {
		m := int(uint(lo+hi) >> 1)
		switch {
		case r < ranges[m][0]:
			hi = m
		case r > ranges[m][1]:
			lo = m + 1
		default:
			return true
		}
	}
	return false
}

func (ranges runeRanges) intersect(other runeRanges) runeRanges {
	var out runeRanges
	i, j := 0, 0
	for i < len(ranges) && j < len(other) {
		lo, hi := max(ranges[i][0], other[j][0]), min(ranges[i][1], other[j][1])
		if lo <= hi {
			out = append(out, [2]rune{lo, hi})
		}
		if ranges[i][1] < other[j][1] {
			i++
		} else {
			j++
		}
	}
	return out
}

func (ranges runeRanges) difference(other runeRanges) runeRanges {
	var out runeRanges
	j := 0
	for _, r := range ranges {
		lo := r[0]
		for j < len(other) && other[j][1] < lo {
			j++
		}
		for k := j; k < len(other) && other[k][0] <= r[1]; k++ {
			if other[k][0] > lo {
				out = append(out, [2]rune{lo, other[k][0] - 1})
			}
			lo = max(lo, other[k][1]+1)
			if lo > r[1] {
				break
			}
		}
		if lo <= r[1] {
			out = append(out, [2]rune{lo, r[1]})
		}
	}
	return out
}

func (ranges runeRanges) symmetric(other runeRanges) runeRanges {
	return ranges.difference(other).union(other.difference(ranges))
}

func (ranges runeRanges) toRunes() []rune {
	out := make([]rune, 0, len(ranges)*2)
	for _, r := range ranges {
		out = append(out, r[0], r[1])
	}
	return out
}

// wordTables are the Unicode word characters of UTS #18.
var wordTables = []*unicode.RangeTable{
	unicode.L, unicode.Nl, unicode.Other_Alphabetic, unicode.M, unicode.Nd, unicode.Pc, unicode.Join_Control,
}

func isWordRune(r rune) bool { return r >= 0 && unicode.In(r, wordTables...) }

func isASCIIWord(r rune) bool {
	return r == '_' || r >= '0' && r <= '9' || r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z'
}

var unicodeDigits = sync.OnceValue(func() runeRanges { return rangesOf(unicode.Nd) })
var unicodeSpace = sync.OnceValue(func() runeRanges { return rangesOf(unicode.White_Space) })
var unicodeWord = sync.OnceValue(func() runeRanges { return rangesOf(wordTables...) })

var asciiDigits = runeRanges{{'0', '9'}}
var asciiSpace = runeRanges{{'\t', '\r'}, {' ', ' '}}
var asciiWord = runeRanges{{'0', '9'}, {'A', 'Z'}, {'_', '_'}, {'a', 'z'}}

// foldOrbits are the groups of characters that simple case folding equates.
var foldOrbits = sync.OnceValue(func() [][]rune {
	var orbits [][]rune
	seen := map[rune]bool{}
	for r := rune(0); r <= unicode.MaxRune; r++ {
		if seen[r] {
			continue
		}
		var orbit []rune
		for f := r; !seen[f]; f = unicode.SimpleFold(f) {
			seen[f] = true
			orbit = append(orbit, f)
		}
		if len(orbit) > 1 {
			orbits = append(orbits, orbit)
		}
	}
	return orbits
})

func (ranges runeRanges) fold() runeRanges {
	out := ranges
	for _, orbit := range foldOrbits() {
		in := false
		for _, r := range orbit {
			if ranges.contains(r) {
				in = true
				break
			}
		}
		if in {
			for _, r := range orbit {
				out = out.union(runeRanges{{r, r}})
			}
		}
	}
	return out
}

// foldRanges folds case the way the active mode allows. ASCII mode pairs only
// ASCII letters.
func (p *regexParser) foldRanges(ranges runeRanges) runeRanges {
	if !p.fold {
		return ranges
	}
	if p.unicode {
		return ranges.fold()
	}
	out := ranges
	for _, r := range ranges {
		for c := r[0]; c <= r[1]; c++ {
			switch {
			case c >= 'a' && c <= 'z':
				out = out.union(runeRanges{{c - 32, c - 32}})
			case c >= 'A' && c <= 'Z':
				out = out.union(runeRanges{{c + 32, c + 32}})
			}
		}
	}
	return out
}

type regexParser struct {
	chars     []rune
	pos       int
	fold      bool
	multiline bool
	dotall    bool
	unicode   bool
	verbose   bool
	depth     int
	sentinels map[rune]uint32
	names     map[string]bool
	nextMark  rune
}

func (p *regexParser) peek() rune {
	if p.pos < len(p.chars) {
		return p.chars[p.pos]
	}
	return -1
}

func (p *regexParser) peekAt(offset int) rune {
	if p.pos+offset < len(p.chars) {
		return p.chars[p.pos+offset]
	}
	return -1
}

// peekSpace is the rune after the current one, past ignored space.
func (p *regexParser) peekSpace() rune {
	saved := p.pos
	p.pos++
	p.skip()
	next := p.peek()
	p.pos = saved
	return next
}

func (p *regexParser) skip() {
	if !p.verbose {
		return
	}
	for p.pos < len(p.chars) {
		switch {
		case unicode.IsSpace(p.chars[p.pos]):
			p.pos++
		case p.chars[p.pos] == '#':
			for p.pos < len(p.chars) && p.chars[p.pos] != '\n' {
				p.pos++
			}
		default:
			return
		}
	}
}

func (p *regexParser) mark(bits uint32) *syntax.Regexp {
	mark := p.nextMark
	p.nextMark++
	p.sentinels[mark] = bits
	return &syntax.Regexp{Op: syntax.OpCharClass, Rune: []rune{mark, mark}}
}

func wordAssertion(p *regexParser, unicodeWord bool, kind string) (*syntax.Regexp, error) {
	table := map[string][2]uint32{
		"":           {uint32(syntax.EmptyWordBoundary), emptyAsciiBoundary},
		"!":          {uint32(syntax.EmptyNoWordBoundary), emptyAsciiNoBound},
		"start":      {emptyWordStart, emptyAsciiStart},
		"end":        {emptyWordEnd, emptyAsciiEnd},
		"start-half": {emptyWordStartHalf, emptyAsciiStartH},
		"end-half":   {emptyWordEndHalf, emptyAsciiEndH},
	}
	pair, ok := table[kind]
	if !ok {
		return nil, invalidRegex()
	}
	if !unicodeWord {
		return p.mark(pair[1]), nil
	}
	switch kind {
	case "":
		return &syntax.Regexp{Op: syntax.OpWordBoundary}, nil
	case "!":
		return &syntax.Regexp{Op: syntax.OpNoWordBoundary}, nil
	}
	return p.mark(pair[0]), nil
}

func (p *regexParser) class() *syntax.Regexp {
	ranges := p.classRanges()
	return &syntax.Regexp{Op: syntax.OpCharClass, Rune: ranges.toRunes()}
}

func (p *regexParser) classRanges() runeRanges {
	if p.peek() != '[' {
		fail()
	}
	p.pos++
	if p.depth++; p.depth > 200 {
		fail()
	}
	defer func() { p.depth-- }()
	negated := false
	if p.peek() == '^' {
		negated = true
		p.pos++
	}
	set := p.classUnion(true)
	for {
		p.skip()
		if !p.isOpAt() {
			break
		}
		op := string(p.chars[p.pos : p.pos+2])
		p.pos += 2
		right := p.classUnion(false)
		switch op {
		case "&&":
			set = set.intersect(right)
		case "--":
			set = set.difference(right)
		case "~~":
			set = set.symmetric(right)
		}
	}
	p.skip()
	if p.peek() != ']' {
		fail()
	}
	p.pos++
	if !p.unicode {
		if negated {
			fail()
		}
		for _, r := range set {
			if r[1] > 0x7F {
				fail()
			}
		}
	}
	if negated {
		set = set.complement()
	}
	return set
}

func (p *regexParser) isOpAt() bool {
	if p.pos+1 >= len(p.chars) {
		return false
	}
	pair := string(p.chars[p.pos : p.pos+2])
	return pair == "&&" || pair == "--" || pair == "~~"
}

// classUnion parses items until the next set operator or "]", without consuming
// the terminator.
func (p *regexParser) classUnion(first bool) runeRanges {
	var set runeRanges
	any := false
	// Each "-" at the start of a class is a literal.
	for p.skip(); first && p.peek() == '-'; p.skip() {
		p.pos++
		set = set.union(runeRanges{{'-', '-'}})
		any = true
	}
	for {
		p.skip()
		c := p.peek()
		if c < 0 {
			fail()
		}
		if c == ']' {
			if first && !any {
				p.pos++
				set = set.union(runeRanges{{']', ']'}})
				any = true
				continue
			}
			return set
		}
		if p.isOpAt() {
			return set
		}
		// A "-" after a bracketed class is a literal. Ranges join only
		// literals and escapes.
		bracketed := c == '['
		atom, single, ok := p.classAtom()
		if !ok {
			fail()
		}
		p.skip()
		if !bracketed && p.peek() == '-' {
			if next := p.peekSpace(); next != ']' && next != '-' && next >= 0 {
				p.pos++
				p.skip()
				// The end is one literal, so "[" is a literal there.
				var end runeRanges
				endSingle := true
				if r := p.peek(); r == '\\' {
					p.pos++
					var okEnd bool
					end, endSingle, okEnd = p.classEscape()
					endSingle = endSingle && okEnd
				} else {
					p.pos++
					end = runeRanges{{r, r}}
				}
				if !single || !endSingle || end[0][0] < atom[0][0] {
					fail()
				}
				rng := runeRanges{{atom[0][0], end[0][0]}}
				set = set.union(p.foldRanges(rng))
				any = true
				continue
			}
		}
		set = set.union(p.foldRanges(atom))
		any = true
	}
}

// classAtom reads one literal, class or escape inside a class. single reports
// a literal rune, which can be a range bound.
func (p *regexParser) classAtom() (ranges runeRanges, single bool, ok bool) {
	p.skip()
	c := p.peek()
	if c < 0 {
		return nil, false, false
	}
	switch c {
	case '[':
		if p.peekAt(1) == ':' {
			if ranges, ok, found := p.posixClass(); found {
				return ranges, false, ok
			}
		}
		return p.classRanges(), false, true
	case '\\':
		p.pos++
		return p.classEscape()
	}
	p.pos++
	return runeRanges{{c, c}}, true, true
}

// posixClass reads [:name:] after "[". found is false for an unknown name or a
// missing ":]", which Rust reads as literals.
func (p *regexParser) posixClass() (ranges runeRanges, ok, found bool) {
	at := p.pos + 2
	negated := false
	if at < len(p.chars) && p.chars[at] == '^' {
		negated = true
		at++
	}
	wordStart := at
	for at < len(p.chars) && p.chars[at] >= 'a' && p.chars[at] <= 'z' {
		at++
	}
	if at+1 >= len(p.chars) || p.chars[at] != ':' || p.chars[at+1] != ']' {
		return nil, false, false
	}
	body, known := posixSets[string(p.chars[wordStart:at])]
	if !known {
		return nil, false, false
	}
	p.pos = at + 2
	ranges = runeRanges{}
	for _, r := range body {
		ranges = ranges.union(runeRanges{{r[0], r[1]}})
	}
	if negated {
		ranges = ranges.complement()
	}
	return ranges, true, true
}

var posixSets = map[string]runeRanges{
	"alnum":  {{'0', '9'}, {'A', 'Z'}, {'a', 'z'}},
	"alpha":  {{'A', 'Z'}, {'a', 'z'}},
	"ascii":  {{0, 0x7F}},
	"blank":  {{'\t', '\t'}, {' ', ' '}},
	"cntrl":  {{0, 0x1F}, {0x7F, 0x7F}},
	"digit":  {{'0', '9'}},
	"graph":  {{0x21, 0x7E}},
	"lower":  {{'a', 'z'}},
	"print":  {{0x20, 0x7E}},
	"punct":  {{0x21, 0x2F}, {0x3A, 0x40}, {0x5B, 0x60}, {0x7B, 0x7E}},
	"space":  {{'\t', '\r'}, {' ', ' '}},
	"upper":  {{'A', 'Z'}},
	"word":   {{'0', '9'}, {'A', 'Z'}, {'_', '_'}, {'a', 'z'}},
	"xdigit": {{'0', '9'}, {'A', 'F'}, {'a', 'f'}},
}

// classEscape handles an escape inside a class. The backslash was consumed.
func (p *regexParser) classEscape() (runeRanges, bool, bool) {
	c := p.peek()
	if c < 0 {
		return nil, false, false
	}
	p.pos++
	switch c {
	case 'd', 'D', 's', 'S', 'w', 'W':
		return p.perlClass(c), false, true
	case 'p', 'P':
		ranges, ok := p.unicodeClass(c == 'P')
		return ranges, false, ok
	case 'a', 'f', 't', 'n', 'r', 'v', 'x', 'u', 'U':
		r, ok := p.escapeRune(c)
		if !ok {
			return nil, false, false
		}
		return runeRanges{{r, r}}, true, true
	}
	if unicode.IsLetter(c) || unicode.IsDigit(c) {
		return nil, false, false
	}
	return runeRanges{{c, c}}, true, true
}

func (p *regexParser) perlClass(c rune) runeRanges {
	var base runeRanges
	switch unicode.ToLower(c) {
	case 'd':
		if p.unicode {
			base = unicodeDigits()
		} else {
			base = asciiDigits
		}
	case 's':
		if p.unicode {
			base = unicodeSpace()
		} else {
			base = asciiSpace
		}
	case 'w':
		if p.unicode {
			base = unicodeWord()
		} else {
			base = asciiWord
		}
	}
	if unicode.IsUpper(c) {
		if !p.unicode {
			fail()
		}
		return base.complement()
	}
	return base
}

func (p *regexParser) escapeRune(c rune) (rune, bool) {
	switch c {
	case 'a':
		return 0x07, true
	case 'f':
		return 0x0C, true
	case 't':
		return '\t', true
	case 'n':
		return '\n', true
	case 'r':
		return '\r', true
	case 'v':
		return 0x0B, true
	case 'x', 'u', 'U':
		return p.hexEscape(c)
	}
	return 0, false
}

func (p *regexParser) hexEscape(kind rune) (rune, bool) {
	digits := map[rune]int{'x': 2, 'u': 4, 'U': 8}[kind]
	valid := func(value int64) (rune, bool) {
		if value > unicode.MaxRune || value >= 0xD800 && value <= 0xDFFF {
			return 0, false
		}
		return rune(value), true
	}
	if p.peek() == '{' {
		p.pos++
		start := p.pos
		for p.pos < len(p.chars) && p.chars[p.pos] != '}' {
			p.pos++
		}
		if p.pos >= len(p.chars) {
			return 0, false
		}
		text := string(p.chars[start:p.pos])
		p.pos++
		if text == "" || len(text) > 6 {
			return 0, false
		}
		value, err := strconv.ParseInt(text, 16, 32)
		if err != nil {
			return 0, false
		}
		return valid(value)
	}
	if p.pos+digits > len(p.chars) {
		return 0, false
	}
	text := string(p.chars[p.pos : p.pos+digits])
	p.pos += digits
	value, err := strconv.ParseInt(text, 16, 32)
	if err != nil {
		return 0, false
	}
	return valid(value)
}

func normalizeName(name string) string {
	return strings.Map(func(r rune) rune {
		if r == '_' || r == '-' || r == ' ' {
			return -1
		}
		return unicode.ToLower(r)
	}, name)
}

var categories, scripts, properties = func() (map[string]*unicode.RangeTable, map[string]*unicode.RangeTable, map[string]*unicode.RangeTable) {
	c, s, p := map[string]*unicode.RangeTable{}, map[string]*unicode.RangeTable{}, map[string]*unicode.RangeTable{}
	for name, table := range unicode.Categories {
		c[normalizeName(name)] = table
	}
	long := map[string]string{
		"letter": "l", "uppercaseletter": "lu", "lowercaseletter": "ll", "titlecaseletter": "lt",
		"modifierletter": "lm", "otherletter": "lo", "mark": "m", "nonspacingmark": "mn",
		"spacingmark": "mc", "enclosingmark": "me", "number": "n", "decimalnumber": "nd",
		"letternumber": "nl", "othernumber": "no", "punctuation": "p", "connectorpunctuation": "pc",
		"dashpunctuation": "pd", "openpunctuation": "ps", "closepunctuation": "pe",
		"initialpunctuation": "pi", "finalpunctuation": "pf", "otherpunctuation": "po",
		"symbol": "s", "mathsymbol": "sm", "currencysymbol": "sc", "modifiersymbol": "sk",
		"othersymbol": "so", "separator": "z", "spaceseparator": "zs", "lineseparator": "zl",
		"paragraphseparator": "zp", "other": "c", "control": "cc", "format": "cf",
		"surrogate": "cs", "privateuse": "co", "unassigned": "cn",
	}
	for long, short := range long {
		if t, ok := c[short]; ok {
			c[long] = t
		}
	}
	for name, table := range unicode.Scripts {
		s[normalizeName(name)] = table
	}
	for name, table := range unicode.Properties {
		p[normalizeName(name)] = table
	}
	return c, s, p
}()

func (p *regexParser) unicodeClass(negated bool) (runeRanges, bool) {
	if !p.unicode {
		return nil, false
	}
	name := ""
	if p.peek() == '{' {
		p.pos++
		start := p.pos
		for p.pos < len(p.chars) && p.chars[p.pos] != '}' {
			p.pos++
		}
		if p.pos >= len(p.chars) {
			return nil, false
		}
		name = string(p.chars[start:p.pos])
		p.pos++
	} else {
		if p.pos >= len(p.chars) {
			return nil, false
		}
		name = string(p.chars[p.pos])
		p.pos++
	}
	lower := strings.ToLower(name)
	scope := "any"
	for _, prefix := range []string{"gc=", "general_category=", "sc=", "script=", "scx=", "script_extensions="} {
		if rest, ok := strings.CutPrefix(lower, prefix); ok {
			scope = "gc"
			if strings.HasPrefix(prefix, "s") {
				scope = "sc"
			}
			lower = rest
		}
	}
	key := normalizeName(lower)
	var table *unicode.RangeTable
	switch key {
	case "any":
		return negateRanges(runeRanges{{0, unicode.MaxRune}}, negated), true
	case "ascii":
		return negateRanges(runeRanges{{0, 0x7F}}, negated), true
	case "assigned":
		return negateRanges(runeRanges{{0, unicode.MaxRune}}, negated), true
	case "alphabetic":
		return negateRanges(rangesOf(unicode.L, unicode.Nl, unicode.Other_Alphabetic), negated), true
	case "lowercase":
		return negateRanges(rangesOf(unicode.Ll, unicode.Other_Lowercase), negated), true
	case "uppercase":
		return negateRanges(rangesOf(unicode.Lu, unicode.Other_Uppercase), negated), true
	}
	switch scope {
	case "sc":
		table = scripts[key]
	case "gc":
		table = categories[key]
	default:
		if t, ok := categories[key]; ok {
			table = t
		} else if t, ok := scripts[key]; ok {
			table = t
		} else if t, ok := properties[key]; ok {
			table = t
		}
	}
	if table == nil {
		return nil, false
	}
	ranges := p.foldRanges(rangesOf(table))
	return negateRanges(ranges, negated), true
}

func negateRanges(ranges runeRanges, negated bool) runeRanges {
	if negated {
		return ranges.complement()
	}
	return ranges
}

func (p *regexParser) parse() *syntax.Regexp {
	tree := p.parseAlternate()
	if p.pos < len(p.chars) {
		fail()
	}
	return tree
}

func (p *regexParser) parseAlternate() *syntax.Regexp {
	branches := []*syntax.Regexp{p.parseConcat()}
	for p.peek() == '|' {
		p.pos++
		branches = append(branches, p.parseConcat())
	}
	if len(branches) == 1 {
		return branches[0]
	}
	return &syntax.Regexp{Op: syntax.OpAlternate, Sub: branches}
}

func (p *regexParser) parseConcat() *syntax.Regexp {
	var parts []*syntax.Regexp
	for {
		p.skip()
		c := p.peek()
		if c < 0 || c == '|' || c == ')' {
			break
		}
		if part := p.parseRepeat(); part != nil {
			parts = append(parts, part)
		}
	}
	switch len(parts) {
	case 0:
		return &syntax.Regexp{Op: syntax.OpEmptyMatch}
	case 1:
		return parts[0]
	}
	return &syntax.Regexp{Op: syntax.OpConcat, Sub: parts}
}

func (p *regexParser) parseRepeat() *syntax.Regexp {
	atom := p.parseAtom()
	if atom == nil {
		p.skip()
		switch p.peek() {
		case '*', '+', '?', '{':
			fail()
		}
		return nil
	}
	for {
		p.skip()
		var op syntax.Op
		switch p.peek() {
		case '*':
			op = syntax.OpStar
			p.pos++
		case '+':
			op = syntax.OpPlus
			p.pos++
		case '?':
			op = syntax.OpQuest
			p.pos++
		case '{':
			op = syntax.OpRepeat
		}
		if op == 0 {
			return atom
		}
		var next *syntax.Regexp
		if op == syntax.OpRepeat {
			lo, hi := p.parseRepeatCount()
			if p.isZeroWidth(atom) {
				if lo == 0 {
					atom = &syntax.Regexp{Op: syntax.OpEmptyMatch}
				}
				p.skip()
				if p.peek() == '?' {
					p.pos++
				}
				continue
			}
			next = &syntax.Regexp{Op: syntax.OpRepeat, Min: lo, Max: hi, Sub: []*syntax.Regexp{atom}}
		} else {
			if p.isZeroWidth(atom) {
				if op != syntax.OpPlus {
					atom = &syntax.Regexp{Op: syntax.OpEmptyMatch}
				}
				p.skip()
				if p.peek() == '?' {
					p.pos++
				}
				continue
			}
			next = &syntax.Regexp{Op: op, Sub: []*syntax.Regexp{atom}}
		}
		p.skip()
		if p.peek() == '?' {
			p.pos++ // laziness does not change whether a line matches
		}
		atom = next
	}
}

// isZeroWidth reports an assertion or an empty match, whose repetition is
// itself or empty.
func (p *regexParser) isZeroWidth(node *syntax.Regexp) bool {
	switch node.Op {
	case syntax.OpEmptyMatch, syntax.OpBeginText, syntax.OpEndText,
		syntax.OpBeginLine, syntax.OpEndLine, syntax.OpWordBoundary, syntax.OpNoWordBoundary:
		return true
	case syntax.OpCharClass:
		if len(node.Rune) == 2 && node.Rune[0] == node.Rune[1] {
			_, ok := p.sentinels[node.Rune[0]]
			return ok
		}
	}
	return false
}

func (p *regexParser) parseRepeatCount() (int, int) {
	p.pos++ // {
	// White space may surround each count.
	spaces := func() {
		for p.pos < len(p.chars) && unicode.IsSpace(p.chars[p.pos]) {
			p.pos++
			p.skip()
		}
	}
	readInt := func() (int, bool) {
		p.skip()
		spaces()
		var digits []rune
		for p.pos < len(p.chars) && p.chars[p.pos] >= '0' && p.chars[p.pos] <= '9' {
			digits = append(digits, p.chars[p.pos])
			p.pos++
			p.skip()
		}
		spaces()
		if len(digits) == 0 {
			return 0, false
		}
		value, err := strconv.Atoi(string(digits))
		if err != nil {
			fail()
		}
		return value, true
	}
	lo, ok := readInt()
	if !ok {
		fail()
	}
	hi := lo
	if p.peek() == ',' {
		p.pos++
		if v, ok := readInt(); ok {
			hi = v
		} else {
			hi = -1
		}
	}
	if p.peek() != '}' {
		fail()
	}
	p.pos++
	if hi >= 0 && hi < lo || lo > 100_000 || hi > 100_000 {
		fail()
	}
	return lo, hi
}

func (p *regexParser) parseAtom() *syntax.Regexp {
	p.skip()
	c := p.peek()
	switch c {
	case -1:
		fail()
	case '*', '+', '?', '{':
		fail()
	case '(':
		return p.parseGroup()
	case '[':
		return p.class()
	case '.':
		p.pos++
		if !p.unicode {
			fail()
		}
		if p.dotall {
			return &syntax.Regexp{Op: syntax.OpAnyChar}
		}
		return &syntax.Regexp{Op: syntax.OpAnyCharNotNL}
	case '^':
		p.pos++
		if p.multiline {
			return &syntax.Regexp{Op: syntax.OpBeginLine}
		}
		return &syntax.Regexp{Op: syntax.OpBeginText}
	case '$':
		p.pos++
		if p.multiline {
			return &syntax.Regexp{Op: syntax.OpEndLine}
		}
		return &syntax.Regexp{Op: syntax.OpEndText}
	case '\\':
		p.pos++
		return p.parseEscape()
	}
	p.pos++
	return p.literal(c)
}

// literal gives a literal rune, with case folding when the flag is set.
func (p *regexParser) literal(r rune) *syntax.Regexp {
	if p.fold {
		return &syntax.Regexp{Op: syntax.OpCharClass, Rune: p.foldRanges(runeRanges{{r, r}}).toRunes()}
	}
	return &syntax.Regexp{Op: syntax.OpLiteral, Rune: []rune{r}}
}

func (p *regexParser) parseEscape() *syntax.Regexp {
	c := p.peek()
	if c < 0 {
		fail()
	}
	p.pos++
	switch c {
	case 'b', 'B':
		if c == 'b' && p.peek() == '{' {
			save := p.pos
			p.pos++
			start := p.pos
			for p.pos < len(p.chars) && p.chars[p.pos] != '}' {
				p.pos++
			}
			if p.pos < len(p.chars) {
				name := string(p.chars[start:p.pos])
				switch name {
				case "start", "end", "start-half", "end-half":
					p.pos++
					node, err := wordAssertion(p, p.unicode, name)
					if err != nil {
						fail()
					}
					return node
				}
			}
			p.pos = save
		}
		kind := ""
		if c == 'B' {
			kind = "!"
		}
		node, _ := wordAssertion(p, p.unicode, kind)
		return node
	case '<', '>':
		kind := "start"
		if c == '>' {
			kind = "end"
		}
		node, _ := wordAssertion(p, p.unicode, kind)
		return node
	case 'A':
		return &syntax.Regexp{Op: syntax.OpBeginText}
	case 'z':
		return &syntax.Regexp{Op: syntax.OpEndText}
	case 'd', 'D', 's', 'S', 'w', 'W':
		return &syntax.Regexp{Op: syntax.OpCharClass, Rune: p.perlClass(c).toRunes()}
	case 'p', 'P':
		ranges, ok := p.unicodeClass(c == 'P')
		if !ok {
			fail()
		}
		return &syntax.Regexp{Op: syntax.OpCharClass, Rune: ranges.toRunes()}
	case 'a', 'f', 't', 'n', 'r', 'v', 'x', 'u', 'U':
		r, ok := p.escapeRune(c)
		if !ok {
			fail()
		}
		return p.literal(r)
	}
	if unicode.IsLetter(c) || unicode.IsDigit(c) {
		fail()
	}
	return p.literal(c)
}

func (p *regexParser) parseGroup() *syntax.Regexp {
	p.pos++ // (
	if p.depth++; p.depth > 200 {
		fail()
	}
	defer func() { p.depth-- }()
	type flags struct{ fold, multiline, dotall, unicode, verbose bool }
	saved := flags{p.fold, p.multiline, p.dotall, p.unicode, p.verbose}
	body := func() *syntax.Regexp {
		tree := p.parseAlternate()
		if p.peek() != ')' {
			fail()
		}
		p.pos++
		p.fold, p.multiline, p.dotall, p.unicode, p.verbose = saved.fold, saved.multiline, saved.dotall, saved.unicode, saved.verbose
		return tree
	}
	if p.peek() != '?' {
		return body()
	}
	p.pos++
	c := p.peek()
	if c == 'P' || c == '<' {
		close := '>'
		if c == 'P' {
			p.pos++
			if p.peek() != '<' {
				fail()
			}
		}
		p.pos++
		start := p.pos
		for p.pos < len(p.chars) && p.chars[p.pos] != close {
			r, first := p.chars[p.pos], p.pos == start
			if r != '_' && !unicode.IsLetter(r) && (first || r != '.' && r != '[' && r != ']' && !unicode.IsNumber(r)) {
				fail()
			}
			p.pos++
		}
		name := string(p.chars[start:p.pos])
		if p.pos >= len(p.chars) || name == "" || p.names[name] {
			fail()
		}
		p.names[name] = true
		p.pos++
		return body()
	}
	negate := false
	for {
		ch := p.peek()
		if ch < 0 {
			fail()
		}
		if ch == '-' {
			negate = true
			p.pos++
			continue
		}
		set := !negate
		switch ch {
		case 'i':
			p.fold = set
		case 'm':
			p.multiline = set
		case 's':
			p.dotall = set
		case 'x':
			p.verbose = set
		case 'u':
			p.unicode = set
		case 'U', 'R':
			// Greediness and CRLF mode do not change whether a line matches.
		case ':':
			p.pos++
			return body()
		case ')':
			p.pos++
			return nil
		default:
			fail()
		}
		p.pos++
	}
}

// compileSearchRegex gives a function that tells whether a text has a match.
func compileSearchRegex(pattern string, caseInsensitive bool) (func(string) bool, error) {
	chars := []rune(pattern)
	for _, r := range chars {
		if r >= firstSentinel && r < 0x110000 {
			return nil, invalidRegex()
		}
	}
	parser := &regexParser{
		chars: chars, fold: caseInsensitive, unicode: true,
		sentinels: map[rune]uint32{}, nextMark: firstSentinel, names: map[string]bool{},
	}
	var tree *syntax.Regexp
	func() {
		defer func() {
			if recover() != nil {
				tree = nil
			}
		}()
		tree = parser.parse()
	}()
	if tree == nil {
		return nil, invalidRegex()
	}
	tree = tree.Simplify()
	program, err := syntax.Compile(tree)
	if err != nil || len(program.Inst) > maxRegexInstructions {
		return nil, invalidRegex()
	}
	for i := range program.Inst {
		inst := &program.Inst[i]
		if inst.Op != syntax.InstRune && inst.Op != syntax.InstRune1 || len(inst.Rune) == 0 {
			continue
		}
		r := inst.Rune[0]
		if bits, ok := parser.sentinels[r]; ok && (len(inst.Rune) == 1 || len(inst.Rune) == 2 && inst.Rune[1] == r) {
			inst.Op = syntax.InstEmptyWidth
			inst.Arg = bits
			inst.Rune = nil
		}
	}
	// A matcher holds the scratch of one call. Calls can run beside each other.
	matchers := sync.Pool{New: func() any {
		return &regexMatcher{program: program, seen: make([]int, len(program.Inst))}
	}}
	return func(text string) bool {
		matcher := matchers.Get().(*regexMatcher)
		defer matchers.Put(matcher)
		return matcher.match(text)
	}, nil
}

type regexMatcher struct {
	program *syntax.Prog
	seen    []int
	step    int
}

// emptyOps gives the assertions that hold between the runes on two sides.
// -1 means the text edge.
func emptyOps(before, after rune) uint32 {
	var ops uint32
	if before < 0 {
		ops |= uint32(syntax.EmptyBeginText | syntax.EmptyBeginLine)
	}
	if before == '\n' {
		ops |= uint32(syntax.EmptyBeginLine)
	}
	if after < 0 {
		ops |= uint32(syntax.EmptyEndText | syntax.EmptyEndLine)
	}
	if after == '\n' {
		ops |= uint32(syntax.EmptyEndLine)
	}
	wordBefore, wordAfter := isWordRune(before), isWordRune(after)
	if wordBefore != wordAfter {
		ops |= uint32(syntax.EmptyWordBoundary)
	} else {
		ops |= uint32(syntax.EmptyNoWordBoundary)
	}
	if !wordBefore && wordAfter {
		ops |= emptyWordStart
	}
	if wordBefore && !wordAfter {
		ops |= emptyWordEnd
	}
	if !wordBefore {
		ops |= emptyWordStartHalf
	}
	if !wordAfter {
		ops |= emptyWordEndHalf
	}
	asciiBefore, asciiAfter := isASCIIWord(before), isASCIIWord(after)
	if asciiBefore != asciiAfter {
		ops |= emptyAsciiBoundary
	} else {
		ops |= emptyAsciiNoBound
	}
	if !asciiBefore && asciiAfter {
		ops |= emptyAsciiStart
	}
	if asciiBefore && !asciiAfter {
		ops |= emptyAsciiEnd
	}
	if !asciiBefore {
		ops |= emptyAsciiStartH
	}
	if !asciiAfter {
		ops |= emptyAsciiEndH
	}
	return ops
}

func (m *regexMatcher) match(text string) bool {
	var current, next []uint32
	at := 0
	before := rune(-1)
	for {
		after, width := rune(-1), 0
		if at < len(text) {
			after, width = utf8.DecodeRuneInString(text[at:])
		}
		if m.step >= int(^uint(0)>>1)-2 {
			clear(m.seen)
			m.step = 0
		}
		opsHere := emptyOps(before, after)
		m.step++
		matched := false
		current, matched = m.add(current, uint32(m.program.Start), opsHere)
		if matched {
			return true
		}
		if width == 0 {
			return false
		}
		following := rune(-1)
		if at+width < len(text) {
			following, _ = utf8.DecodeRuneInString(text[at+width:])
		}
		opsNext := emptyOps(after, following)
		m.step++
		next = next[:0]
		for _, pc := range current {
			if m.matchesRune(pc, after) {
				next, matched = m.add(next, m.program.Inst[pc].Out, opsNext)
				if matched {
					return true
				}
			}
		}
		current, next = next, current
		before, at = after, at+width
	}
}

func (m *regexMatcher) matchesRune(pc uint32, r rune) bool {
	inst := &m.program.Inst[pc]
	switch inst.Op {
	case syntax.InstRune1, syntax.InstRune:
		return inst.MatchRune(r)
	case syntax.InstRuneAny:
		return true
	case syntax.InstRuneAnyNotNL:
		return r != '\n'
	}
	return false
}

func (m *regexMatcher) add(list []uint32, pc uint32, ops uint32) ([]uint32, bool) {
	if m.seen[pc] == m.step {
		return list, false
	}
	m.seen[pc] = m.step
	inst := &m.program.Inst[pc]
	switch inst.Op {
	case syntax.InstMatch:
		return list, true
	case syntax.InstFail:
		return list, false
	case syntax.InstAlt, syntax.InstAltMatch:
		var matched bool
		list, matched = m.add(list, inst.Out, ops)
		if matched {
			return list, true
		}
		return m.add(list, inst.Arg, ops)
	case syntax.InstCapture, syntax.InstNop:
		return m.add(list, inst.Out, ops)
	case syntax.InstEmptyWidth:
		if inst.Arg&^ops == 0 {
			return m.add(list, inst.Out, ops)
		}
		return list, false
	}
	return append(list, pc), false
}
