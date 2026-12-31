// Bounded output reduction and private raw captures for foreground shell calls.
package tools

import (
	"crypto/rand"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	maxReductionInputBytes = 1_048_576
	maxVisibleBytes        = 32 * 1024
	maxTestVisibleBytes    = 8 * 1024
	maxTestVisibleLines    = 120
	markerReserve          = 512
	maxVisibleLines        = 400
	maxProtectedLines      = 100
	minSavings             = 256
)

type family int

const (
	familyCargo family = iota
	familyNpm
	familyPnpm
	familyYarn
	familyBun
	familyMocha
	familyPytest
	familyGoTest
	familyMake
	familyGitStatus
	familyGitDiff
	familyGitLog
	familyRg
	familyGrep
	familyLs
	familyFind
	familyDocker
	familyPodman
)

type mode int

const (
	modeTest mode = iota
	modeBuild
	modeInstall
	modeStatus
	modeDiff
	modeLog
	modeSearch
	modeList
)

type profile struct {
	family family
	mode   mode
}

func newProfile(f family, m mode) profile { return profile{f, m} }

// classify recognizes one simple invocation, optionally after a safe cd.
func classify(command string) (profile, bool) {
	if command == "" || command != strings.TrimSpace(command) ||
		strings.ContainsAny(command, "\n\r\t") {
		return profile{}, false
	}
	command, ok := withoutCdPrefix(command)
	if !ok {
		return profile{}, false
	}
	tokens := strings.Split(command, " ")
	if len(tokens) == 0 {
		return profile{}, false
	}
	name, args := tokens[0], tokens[1:]
	hasMocha := isMocha(name, args)
	if !safeArgument(name) {
		return profile{}, false
	}
	for _, token := range args {
		if !safeToken(token, hasMocha) {
			return profile{}, false
		}
	}
	if hasMocha {
		return newProfile(familyMocha, modeTest), true
	}
	return classifyProgram(name, args)
}

func withoutCdPrefix(command string) (string, bool) {
	directory, invocation, found := strings.Cut(command, " && ")
	if !found {
		return command, true
	}
	dir, ok := strings.CutPrefix(directory, "cd ")
	if !ok {
		return "", false
	}
	if !safeArgument(dir) || strings.HasPrefix(dir, "-") {
		return "", false
	}
	return invocation, true
}

func isMocha(name string, args []string) bool {
	if name == "mocha" || name == "./node_modules/.bin/mocha" || name == "node_modules/.bin/mocha" {
		return true
	}
	if name != "npx" || len(args) == 0 {
		return false
	}
	return args[0] == "mocha" || len(args) > 1 && args[0] == "--no-install" && args[1] == "mocha"
}

func safeToken(token string, mocha bool) bool {
	if safeArgument(token) {
		return true
	}
	if !mocha || token == "" {
		return false
	}
	for _, b := range []byte(token) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune("-_.:/=+,@*?[]", rune(b)) {
			return false
		}
	}
	return true
}

func classifyProgram(name string, args []string) (profile, bool) {
	switch name {
	case "cargo":
		return cargoProfile(args)
	case "npm":
		return nodeProfile(familyNpm, args, false)
	case "pnpm":
		return nodeProfile(familyPnpm, args, false)
	case "yarn":
		return nodeProfile(familyYarn, args, true)
	case "bun":
		return nodeProfile(familyBun, args, false)
	case "pytest":
		return newProfile(familyPytest, modeTest), true
	case "python", "python3":
		return pythonPytest(args)
	case "go":
		if len(args) > 0 && args[0] == "test" {
			return newProfile(familyGoTest, modeTest), true
		}
		return profile{}, false
	case "make", "gmake":
		return newProfile(familyMake, modeBuild), true
	case "git":
		if len(args) == 0 {
			return profile{}, false
		}
		switch args[0] {
		case "status":
			return newProfile(familyGitStatus, modeStatus), true
		case "diff":
			return newProfile(familyGitDiff, modeDiff), true
		case "log":
			return newProfile(familyGitLog, modeLog), true
		}
		return profile{}, false
	case "rg":
		return newProfile(familyRg, modeSearch), true
	case "grep":
		return newProfile(familyGrep, modeSearch), true
	case "ls":
		return newProfile(familyLs, modeList), true
	case "find":
		return newProfile(familyFind, modeList), true
	case "docker":
		return containerProfile(familyDocker, args)
	case "podman":
		return containerProfile(familyPodman, args)
	}
	if pythonVersionName(name) {
		return pythonPytest(args)
	}
	return profile{}, false
}

type searchTokenKind int

const (
	searchWord searchTokenKind = iota
	searchAnd
	searchPipe
)

type searchToken struct {
	kind searchTokenKind
	word string
}

func searchTokens(command string) ([]searchToken, bool) {
	var tokens []searchToken
	var word strings.Builder
	inWord := false
	push := func(r rune) { word.WriteRune(r); inWord = true }
	endWord := func() {
		if inWord {
			tokens = append(tokens, searchToken{kind: searchWord, word: word.String()})
			word.Reset()
			inWord = false
		}
	}
	operator := func(kind searchTokenKind) {
		endWord()
		tokens = append(tokens, searchToken{kind: kind})
	}
	chars := []rune(command)
	quote := rune(0)
	for i := 0; i < len(chars); i++ {
		character := chars[i]
		next := func() (rune, bool) {
			if i+1 < len(chars) {
				i++
				return chars[i], true
			}
			return 0, false
		}
		if quote != 0 {
			switch character {
			case '\n', '\r', 0, '`', '$':
				return nil, false
			case '\\':
				c, ok := next()
				if !ok || c == '\n' || c == '\r' || c == 0 {
					return nil, false
				}
				push(c)
			case quote:
				quote = 0
			default:
				push(character)
			}
			continue
		}
		switch character {
		case '\'', '"':
			quote = character
			inWord = true
		case '\\':
			c, ok := next()
			if !ok || c == '\n' || c == '\r' || c == 0 {
				return nil, false
			}
			push(c)
		case ' ':
			endWord()
		case '&':
			if i+1 < len(chars) && chars[i+1] == '&' {
				i++
				operator(searchAnd)
			} else {
				return nil, false
			}
		case '|':
			if i+1 < len(chars) && chars[i+1] == '|' {
				return nil, false
			}
			operator(searchPipe)
		case '\n', '\r', '\t', 0, ';', '`', '$', '>', '<', '(', ')', '{', '}', '#':
			return nil, false
		default:
			if unicode.IsControl(character) {
				return nil, false
			}
			push(character)
		}
	}
	if quote != 0 {
		return nil, false
	}
	endWord()
	if len(tokens) == 0 {
		return nil, false
	}
	return tokens, true
}

func stripLeadingCd(tokens []searchToken) ([]searchToken, bool) {
	if len(tokens) == 0 || tokens[0].kind != searchWord {
		return tokens, true
	}
	if tokens[0].word != "cd" {
		return tokens, true
	}
	if len(tokens) < 2 || tokens[1].kind != searchWord {
		return nil, false
	}
	directory := tokens[1].word
	if len(tokens) < 3 || tokens[2].kind != searchAnd || directory == "" || strings.HasPrefix(directory, "-") {
		return nil, false
	}
	return tokens[3:], true
}

func searchWords(words []string) bool {
	if len(words) == 0 {
		return false
	}
	return (words[0] == "grep" || words[0] == "rg") && len(words) > 1
}

func limiterWords(words []string) bool {
	if len(words) == 0 {
		return false
	}
	if words[0] != "head" && words[0] != "tail" {
		return false
	}
	args := words[1:]
	index := 0
	for index < len(args) {
		word := args[index]
		if word == "-n" {
			index++
			if index >= len(args) {
				return false
			}
			count := args[index]
			if count == "" || !allDigits(count) {
				return false
			}
		} else {
			digits := strings.TrimPrefix(word, "-")
			digits = strings.TrimPrefix(digits, "n")
			if digits == "" || !allDigits(digits) {
				return false
			}
		}
		index++
	}
	return true
}

func allDigits(text string) bool {
	for _, b := range []byte(text) {
		if b < '0' || b > '9' {
			return false
		}
	}
	return true
}

// SearchOnly reports an unambiguous grep or rg invocation.
func SearchOnly(command string) bool {
	tokens, ok := searchTokens(command)
	if !ok {
		return false
	}
	rest, ok := stripLeadingCd(tokens)
	if !ok {
		return false
	}
	var words []string
	for _, token := range rest {
		if token.kind != searchWord {
			return false
		}
		words = append(words, token.word)
	}
	return searchWords(words)
}

// SearchPipelineOnly reports grep or rg with output limiters only.
func SearchPipelineOnly(command string) bool {
	tokens, ok := searchTokens(command)
	if !ok {
		return false
	}
	rest, ok := stripLeadingCd(tokens)
	if !ok || len(rest) == 0 {
		return false
	}
	if rest[len(rest)-1].kind == searchAnd {
		rest = rest[:len(rest)-1]
	}
	start := 0
	for index := 0; index <= len(rest); index++ {
		if index == len(rest) || rest[index].kind == searchAnd {
			if !limitedSearch(rest[start:index]) {
				return false
			}
			start = index + 1
		}
	}
	return true
}

func limitedSearch(pipeline []searchToken) bool {
	var stages [][]string
	start := 0
	for index := 0; index <= len(pipeline); index++ {
		if index == len(pipeline) || pipeline[index].kind == searchPipe {
			var stage []string
			for _, token := range pipeline[start:index] {
				if token.kind == searchWord {
					stage = append(stage, token.word)
				}
			}
			stages = append(stages, stage)
			start = index + 1
		}
	}
	if len(stages) == 0 || len(stages[0]) == 0 || !searchWords(stages[0]) {
		return false
	}
	for _, stage := range stages[1:] {
		if len(stage) == 0 || !limiterWords(stage) {
			return false
		}
	}
	return true
}

func cargoProfile(args []string) (profile, bool) {
	index := 0
	if len(args) == 0 {
		return profile{}, false
	}
	if strings.HasPrefix(args[0], "+") {
		index = 1
	}
	if index >= len(args) {
		return profile{}, false
	}
	switch args[index] {
	case "test":
		return newProfile(familyCargo, modeTest), true
	case "build", "check", "clippy":
		return newProfile(familyCargo, modeBuild), true
	}
	return profile{}, false
}

func nodeProfile(f family, args []string, bareInstall bool) (profile, bool) {
	if len(args) == 0 {
		if bareInstall {
			return newProfile(f, modeInstall), true
		}
		return profile{}, false
	}
	switch args[0] {
	case "test":
		return newProfile(f, modeTest), true
	case "run", "run-script":
		if len(args) < 2 {
			return profile{}, false
		}
		switch args[1] {
		case "test":
			return newProfile(f, modeTest), true
		case "build":
			return newProfile(f, modeBuild), true
		}
	case "build":
		if f != familyNpm {
			return newProfile(f, modeBuild), true
		}
	case "install", "i", "ci", "add":
		return newProfile(f, modeInstall), true
	}
	return profile{}, false
}

func pythonPytest(args []string) (profile, bool) {
	if len(args) >= 2 && args[0] == "-m" && args[1] == "pytest" {
		return newProfile(familyPytest, modeTest), true
	}
	return profile{}, false
}

func containerProfile(f family, args []string) (profile, bool) {
	if len(args) == 0 {
		return profile{}, false
	}
	switch args[0] {
	case "ps", "images":
		return newProfile(f, modeList), true
	case "logs":
		return newProfile(f, modeLog), true
	}
	return profile{}, false
}

func safeArgument(token string) bool {
	if token == "" {
		return false
	}
	for _, b := range []byte(token) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune("-_.:/=+,@", rune(b)) {
			return false
		}
	}
	return true
}

type noiseKind int

const (
	noiseTestPass noiseKind = iota
	noiseProgress
	noiseBanner
	noiseInstall
	noiseHint
)

type reductionStats struct {
	testPasses int
	progress   int
	banners    int
	installs   int
	hints      int
	controls   bool
	removed    int
}

func (s *reductionStats) record(kind noiseKind) {
	s.removed++
	switch kind {
	case noiseTestPass:
		s.testPasses++
	case noiseProgress:
		s.progress++
	case noiseBanner:
		s.banners++
	case noiseInstall:
		s.installs++
	case noiseHint:
		s.hints++
	}
}

type lineBound struct {
	total, head, tail, omitted int
}

type byteBound struct {
	total, omitted int
}

// Capture is a private recovery capture and whether reduction changed output.
type Capture struct {
	Reference string
	Reduced   bool
}

// captureAndReduce keeps the original output and reduces the visible text for
// a recognized command when the caller opted in.
func captureAndReduce(p *profile, output *sandbox.Output, captureDirectory func() (string, string)) (Capture, error) {
	reference, err := captureOutput(output, captureDirectory)
	if err != nil {
		return Capture{}, err
	}
	if p == nil {
		return Capture{Reference: reference}, nil
	}
	if output.Truncated || len(output.Stdout)+len(output.Stderr) > maxReductionInputBytes {
		return Capture{Reference: reference}, nil
	}
	sanitized := sanitize(output.Stdout)
	controls := sanitized != output.Stdout
	stats := reductionStats{controls: controls}
	var reduced strings.Builder
	for _, line := range splitInclusive(sanitized, '\n') {
		if output.ExitCode == 0 && !protected(line) {
			if kind, found := noiseFor(*p, line); found {
				stats.record(kind)
				continue
			}
		}
		reduced.WriteString(line)
	}
	lineLimit, byteLimit := maxVisibleLines, maxVisibleBytes
	if p.mode == modeTest {
		lineLimit, byteLimit = maxTestVisibleLines, maxTestVisibleBytes
	}
	risky, line := limitLines(reduced.String(), lineLimit)
	risky, byt := limitBytesTo(risky, byteLimit-markerReserve)
	stderr, stderrBound := limitBytesTo(output.Stderr, 8*1024)
	if stats.removed == 0 && !controls && !line.present && !byt.present && !stderrBound.present {
		return Capture{Reference: reference}, nil
	}
	saved := max(len(output.Stdout)-len(risky), 0)
	if stats.removed > 0 && !controls && !line.present && !byt.present && !stderrBound.present && saved < minSavings {
		return Capture{Reference: reference}, nil
	}
	description := describe(*p, &stats, line, byt)
	if stderrBound.present {
		description += fmt.Sprintf("; stderr kept first and last bytes of %d bytes (%d omitted)", stderrBound.total, stderrBound.omitted)
	}
	output.Stdout = risky + "\n[Reduced " + description + ". Private raw capture: " + reference + ". Retained until host removal.]\n"
	output.Stderr = stderr
	return Capture{Reference: reference, Reduced: true}, nil
}

type optionalLineBound struct {
	present bool
	lineBound
}

type optionalByteBound struct {
	present bool
	byteBound
}

func asciiFields(text string) []string {
	var fields []string
	start := -1
	for index := 0; index < len(text); index++ {
		b := text[index]
		space := b == ' ' || b == '\t' || b == '\n' || b == '\r' || b == '\f' || b == '\v'
		if space {
			if start >= 0 {
				fields = append(fields, text[start:index])
				start = -1
			}
		} else if start < 0 {
			start = index
		}
	}
	if start >= 0 {
		fields = append(fields, text[start:])
	}
	return fields
}

func describe(p profile, stats *reductionStats, line optionalLineBound, byt optionalByteBound) string {
	var removed []string
	if stats.testPasses > 0 {
		removed = append(removed, fmt.Sprintf("%d successful test lines", stats.testPasses))
	}
	if stats.progress > 0 {
		removed = append(removed, fmt.Sprintf("%d %s progress lines", stats.progress, familyLabel(p.family)))
	}
	if stats.banners > 0 {
		removed = append(removed, fmt.Sprintf("%d package script banner lines", stats.banners))
	}
	if stats.installs > 0 {
		removed = append(removed, fmt.Sprintf("%d package install notice lines", stats.installs))
	}
	if stats.hints > 0 {
		removed = append(removed, fmt.Sprintf("%d git status hint lines", stats.hints))
	}
	if stats.controls {
		removed = append(removed, "terminal control sequences")
	}
	var bounded []string
	if line.present {
		bounded = append(bounded, fmt.Sprintf("kept first %d and last %d of %d lines", line.head, line.tail, line.total))
		if line.omitted > 0 {
			bounded = append(bounded, fmt.Sprintf("%d middle lines omitted", line.omitted))
		}
	}
	if byt.present {
		bounded = append(bounded, fmt.Sprintf("kept first and last bytes of %d bytes", byt.total))
		if byt.omitted > 0 {
			bounded = append(bounded, fmt.Sprintf("%d middle bytes omitted", byt.omitted))
		}
	}
	switch {
	case len(removed) == 0 && len(bounded) == 0:
		return "output bounds"
	case len(removed) == 0:
		return strings.Join(bounded, "; ")
	case len(bounded) == 0:
		return joinAnd(removed)
	default:
		return joinAnd(removed) + "; " + strings.Join(bounded, "; ")
	}
}

func joinAnd(parts []string) string {
	switch len(parts) {
	case 0:
		return ""
	case 1:
		return parts[0]
	default:
		last := parts[len(parts)-1]
		return strings.Join(parts[:len(parts)-1], ", ") + " and " + last
	}
}

func familyLabel(f family) string {
	switch f {
	case familyCargo:
		return "cargo"
	case familyNpm:
		return "npm"
	case familyPnpm:
		return "pnpm"
	case familyYarn:
		return "yarn"
	case familyBun:
		return "bun"
	case familyMocha:
		return "mocha"
	case familyPytest:
		return "pytest"
	case familyGoTest:
		return "go test"
	case familyMake:
		return "make"
	case familyGitStatus:
		return "git status"
	case familyGitDiff:
		return "git diff"
	case familyGitLog:
		return "git log"
	case familyRg:
		return "rg"
	case familyGrep:
		return "grep"
	case familyLs:
		return "ls"
	case familyFind:
		return "find"
	case familyDocker:
		return "docker"
	case familyPodman:
		return "podman"
	}
	return ""
}

func noiseFor(p profile, line string) (noiseKind, bool) {
	switch p.family {
	case familyCargo:
		if p.mode == modeTest && testPass(line) {
			return noiseTestPass, true
		}
		if cargoProgress(line) {
			return noiseProgress, true
		}
	case familyNpm, familyPnpm, familyYarn, familyBun:
		return nodeNoise(p.mode, line)
	case familyMocha:
		if nodeTestPass(line) {
			return noiseTestPass, true
		}
		if mochaDots(line) {
			return noiseProgress, true
		}
	case familyPytest:
		if pytestPass(line) {
			return noiseTestPass, true
		}
		if pytestProgress(line) {
			return noiseProgress, true
		}
	case familyGoTest:
		if goPass(line) {
			return noiseTestPass, true
		}
		if goRun(line) {
			return noiseProgress, true
		}
	case familyMake:
		if makeDirectory(line) || cmakeProgress(line) {
			return noiseProgress, true
		}
	case familyGitStatus:
		if gitStatusHint(line) {
			return noiseHint, true
		}
	}
	return 0, false
}

func cargoProgress(line string) bool {
	text := strings.TrimRight(line, "\r\n")
	indent := len(text) - len(strings.TrimLeft(text, " "))
	if indent < 2 || indent > 4 {
		return false
	}
	fields := asciiFields(text[indent:])
	if len(fields) == 0 {
		return false
	}
	switch fields[0] {
	case "Adding", "Blocking", "Checking", "Compiling", "Documenting", "Downloaded",
		"Downloading", "Fresh", "Locking", "Removing", "Updating", "Waiting":
		return true
	}
	return false
}

func testPass(line string) bool {
	text := strings.TrimRight(line, "\r\n")
	rest, ok := strings.CutPrefix(text, "test ")
	if !ok {
		return false
	}
	name, ok := strings.CutSuffix(rest, " ... ok")
	if !ok || name == "" {
		return false
	}
	for _, b := range []byte(name) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && b != '_' && b != ':' {
			return docTestName(name)
		}
	}
	return true
}

func docTestName(name string) bool {
	source, test, found := strings.Cut(name, " - ")
	if !found || source == "" {
		return false
	}
	for _, b := range []byte(source) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune("_./-", rune(b)) {
			return false
		}
	}
	test, ok := strings.CutSuffix(test, ")")
	if !ok {
		return false
	}
	index := strings.LastIndex(test, " (line ")
	if index < 0 {
		return false
	}
	namePart, linePart := test[:index], test[index+len(" (line "):]
	if namePart == "" || linePart == "" || !allDigits(linePart) {
		return false
	}
	for _, b := range []byte(namePart) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune("_:. ", rune(b)) {
			return false
		}
	}
	return true
}

func nodeNoise(m mode, line string) (noiseKind, bool) {
	if nodeScriptBanner(line) {
		return noiseBanner, true
	}
	switch {
	case m == modeTest && nodeTestPass(line):
		return noiseTestPass, true
	case m == modeTest && mochaDots(line):
		return noiseProgress, true
	case m == modeInstall && nodeInstallNotice(line):
		return noiseInstall, true
	}
	return 0, false
}

func nodeScriptBanner(line string) bool {
	text := strings.TrimRight(line, "\r\n")
	rest, ok := strings.CutPrefix(text, "> ")
	if !ok || rest == "" || rest != strings.TrimRightFunc(rest, unicode.IsSpace) {
		return false
	}
	for _, b := range []byte(rest) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune("-_.:/=+,@ ", rune(b)) {
			return false
		}
	}
	words := strings.Split(rest, " ")
	first := words[0]
	packageSpec := false
	if at := strings.LastIndexByte(first, '@'); at >= 0 {
		name, version := first[:at], first[at+1:]
		if name != "" && version != "" && version[0] >= '0' && version[0] <= '9' {
			packageSpec = true
		}
	}
	return packageSpec || len(words) == 1 && first != ""
}

func mochaDots(line string) bool {
	text := strings.TrimSpace(line)
	if text == "" {
		return false
	}
	for _, r := range text {
		if r != '.' && r != '․' && r != '·' && r != ',' && r != ' ' {
			return false
		}
	}
	return true
}

func nodeTestPass(line string) bool {
	text := strings.TrimLeftFunc(strings.TrimRight(line, "\r\n"), unicode.IsSpace)
	if rest, ok := strings.CutPrefix(text, "✓"); ok {
		return nodeTestPassRest(rest)
	}
	if rest, ok := strings.CutPrefix(text, "✔"); ok {
		return nodeTestPassRest(rest)
	}
	rest, ok := strings.CutPrefix(text, "ok ")
	if !ok {
		return false
	}
	number, description, found := strings.Cut(rest, " ")
	if !found {
		return allDigits(rest)
	}
	if !allDigits(number) || !strings.HasPrefix(description, "- ") {
		return false
	}
	for _, b := range []byte(description) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune(" -_.:/()", rune(b)) {
			return false
		}
	}
	return true
}

func nodeTestPassRest(rest string) bool {
	return rest != "" && !strings.Contains(rest, " tests)") &&
		!strings.Contains(rest, " test)") && !strings.Contains(rest, " files)")
}

func nodeInstallNotice(line string) bool {
	text := strings.TrimSpace(line)
	if text == "" {
		return false
	}
	return strings.HasPrefix(text, "added ") && strings.Contains(text, " package") && strings.Contains(text, " in ") ||
		strings.HasPrefix(text, "removed ") && strings.Contains(text, " package") ||
		strings.HasPrefix(text, "changed ") && strings.Contains(text, " package") ||
		strings.HasPrefix(text, "up to date") && strings.Contains(text, "audited") ||
		strings.HasPrefix(text, "found ") && strings.Contains(text, " vulnerabilities") ||
		strings.HasPrefix(text, "audited ") && strings.Contains(text, " package") ||
		strings.HasPrefix(text, "Packages: +") ||
		strings.HasPrefix(text, "Progress: resolved ") ||
		text == "Already up to date" ||
		strings.HasPrefix(text, "[1/4] Resolving packages") ||
		strings.HasPrefix(text, "[2/4] Fetching packages") ||
		strings.HasPrefix(text, "[3/4] Linking dependencies") ||
		strings.HasPrefix(text, "[4/4] Building fresh packages") ||
		strings.HasPrefix(text, "success Saved lockfile") ||
		strings.HasPrefix(text, "success Already up-to-date") ||
		strings.HasPrefix(text, "Resolved ") && strings.Contains(text, " packages") ||
		strings.HasPrefix(text, "Saved lockfile") ||
		strings.HasPrefix(text, "installed ") && strings.Contains(text, " packages")
}

func pytestProgress(line string) bool {
	text := strings.TrimSpace(line)
	body, suffix := text, ""
	if index := strings.LastIndexByte(text, '['); index >= 0 {
		body, suffix = text[:index], text[index:]
	}
	body = strings.TrimRightFunc(body, unicode.IsSpace)
	if body == "" {
		return false
	}
	for _, b := range []byte(body) {
		if !strings.ContainsRune(".sxX", rune(b)) {
			return false
		}
	}
	if suffix == "" {
		return true
	}
	if !strings.HasPrefix(suffix, "[") || !strings.HasSuffix(suffix, "]") {
		return false
	}
	inner := strings.TrimSpace(suffix[1 : len(suffix)-1])
	inner = strings.TrimSuffix(inner, "%")
	for _, b := range []byte(inner) {
		if (b < '0' || b > '9') && b != ' ' {
			return false
		}
	}
	return true
}

func pytestPass(line string) bool {
	text := strings.TrimRightFunc(strings.TrimRight(line, "\r\n"), unicode.IsSpace)
	if index := strings.LastIndexByte(text, '['); index >= 0 && strings.HasSuffix(text, "]") {
		text = strings.TrimRightFunc(text[:index], unicode.IsSpace)
	}
	index := strings.LastIndexByte(text, ' ')
	if index < 0 {
		return false
	}
	path, result := text[:index], text[index+1:]
	if result != "PASSED" || path == "" {
		return false
	}
	for _, b := range []byte(path) {
		letter := b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9'
		if !letter && !strings.ContainsRune("_:/.-[]", rune(b)) {
			return false
		}
	}
	return true
}

func goRun(line string) bool {
	text := strings.TrimLeftFunc(line, unicode.IsSpace)
	for _, prefix := range []string{"=== RUN", "=== PAUSE", "=== CONT", "=== NAME"} {
		if strings.HasPrefix(text, prefix) {
			return true
		}
	}
	return false
}

func goPass(line string) bool {
	return strings.HasPrefix(strings.TrimLeftFunc(line, unicode.IsSpace), "--- PASS: ")
}

func makeDirectory(line string) bool {
	text := strings.TrimLeftFunc(line, unicode.IsSpace)
	return (strings.HasPrefix(text, "make") || strings.HasPrefix(text, "gmake")) &&
		(strings.Contains(text, ": Entering directory ") || strings.Contains(text, ": Leaving directory "))
}

func cmakeProgress(line string) bool {
	text := strings.TrimLeftFunc(line, unicode.IsSpace)
	rest, ok := strings.CutPrefix(text, "[")
	if !ok {
		return false
	}
	percent, rest, ok := strings.Cut(rest, "%] ")
	if !ok {
		return false
	}
	percent = strings.TrimSpace(percent)
	if percent == "" || !allDigits(percent) {
		return false
	}
	return strings.HasPrefix(rest, "Building ") || strings.HasPrefix(rest, "Linking ")
}

func gitStatusHint(line string) bool {
	text := strings.TrimSpace(line)
	return strings.HasPrefix(text, "(use \"git ") && strings.HasSuffix(text, ")")
}

func protected(line string) bool {
	lower := asciiLower(line)
	for _, marker := range []string{"error", "warning", "fail", "panic", "fatal", "denied", "traceback"} {
		if strings.Contains(lower, marker) {
			return true
		}
	}
	return false
}

func limitLines(text string, limit int) (string, optionalLineBound) {
	lines := splitInclusive(text, '\n')
	if len(lines) <= limit {
		return text, optionalLineBound{}
	}
	head := limit / 2
	tail := limit - head
	middleEnd := len(lines) - tail
	var out strings.Builder
	for _, line := range lines[:head] {
		out.WriteString(line)
	}
	protectedKept, omitted := 0, 0
	for _, line := range lines[head:middleEnd] {
		if protected(line) && protectedKept < maxProtectedLines {
			out.WriteString(line)
			protectedKept++
		} else {
			omitted++
		}
	}
	fmt.Fprintf(&out, "\n[... %d lines omitted; errors and warnings kept where possible ...]\n", omitted)
	for _, line := range lines[middleEnd:] {
		out.WriteString(line)
	}
	return out.String(), optionalLineBound{true, lineBound{len(lines), head, tail, omitted}}
}

func limitBytesTo(text string, limit int) (string, optionalByteBound) {
	if len(text) <= limit {
		return text, optionalByteBound{}
	}
	head := limit/2 - 64
	for head > 0 && !utf8.RuneStart(text[head]) {
		head--
	}
	if index := strings.LastIndexByte(text[:head], '\n'); index >= 0 {
		head = index + 1
	}
	tail := len(text) - (limit/2 - 64)
	for tail < len(text) && !utf8.RuneStart(text[tail]) {
		tail++
	}
	if index := strings.IndexByte(text[tail:], '\n'); index >= 0 {
		tail += index + 1
	}
	omitted := len(text) - (head + len(text) - tail)
	if omitted < 0 {
		omitted = 0
	}
	var out strings.Builder
	out.Grow(limit)
	out.WriteString(text[:head])
	fmt.Fprintf(&out, "\n[... %d bytes omitted ...]\n", omitted)
	out.WriteString(text[tail:])
	return out.String(), optionalByteBound{true, byteBound{len(text), omitted}}
}

func sanitize(input string) string {
	needsWork := false
	for _, ch := range input {
		if ch != '\n' && (ch == 0x1b || unicode.IsControl(ch) || unsafeDisplayChar(ch)) {
			needsWork = true
			break
		}
	}
	if !needsWork {
		return input
	}
	var out strings.Builder
	out.Grow(len(input))
	runes := []rune(input)
	for i := 0; i < len(runes); i++ {
		ch := runes[i]
		switch {
		case ch == 0x1b:
			i = skipEscapeRunes(runes, i)
		case ch == 0x9b:
			i = skipCSIRunes(runes, i+1)
		case ch == 0x9d || ch == 0x90 || ch == 0x98 || ch == 0x9e || ch == 0x9f:
			i = skipStringRunes(runes, i+1)
		case ch == '\r':
			current := out.String()
			out.Reset()
			if index := strings.LastIndexByte(current, '\n'); index >= 0 {
				out.WriteString(current[:index+1])
			}
		case ch == '\t':
			out.WriteByte(' ')
		case ch == '\n':
			out.WriteByte('\n')
		case unicode.IsControl(ch) || unsafeDisplayChar(ch):
		default:
			out.WriteRune(ch)
		}
	}
	return out.String()
}

func unsafeDisplayChar(ch rune) bool {
	return ch == 0x200e || ch == 0x200f || ch >= 0x202a && ch <= 0x202e || ch >= 0x2066 && ch <= 0x2069
}

func skipEscapeRunes(runes []rune, index int) int {
	index++
	if index >= len(runes) {
		return index - 1
	}
	switch runes[index] {
	case '[':
		return skipCSIRunes(runes, index+1)
	case ']', 'P', 'X', '^', '_':
		return skipStringRunes(runes, index+1)
	case '(', ')', '*', '+', '-', '.', '/':
		return index + 1
	}
	return index
}

func skipCSIRunes(runes []rune, index int) int {
	for ; index < len(runes); index++ {
		ch := runes[index]
		if ch >= 0x40 && ch <= 0x7e {
			return index
		}
	}
	return len(runes) - 1
}

func skipStringRunes(runes []rune, index int) int {
	for ; index < len(runes); index++ {
		if runes[index] == 0x07 {
			return index
		}
		if runes[index] == 0x1b && index+1 < len(runes) && runes[index+1] == '\\' {
			return index + 1
		}
	}
	return len(runes) - 1
}

func splitInclusive(text string, separator byte) []string {
	if text == "" {
		return nil
	}
	var out []string
	for len(text) > 0 {
		index := strings.IndexByte(text, separator)
		if index < 0 {
			out = append(out, text)
			break
		}
		out = append(out, text[:index+1])
		text = text[index+1:]
	}
	return out
}

func captureOutput(output *sandbox.Output, captureDirectory func() (string, string)) (string, error) {
	host, visible := "", ""
	if captureDirectory != nil {
		host, visible = captureDirectory()
	}
	directory, err := captureName(host)
	if err != nil {
		return "", &sandbox.Error{Kind: sandbox.KindIO, Message: err.Error()}
	}
	keep := false
	defer func() {
		if !keep {
			cleanup.RemoveAll(directory)
		}
	}()
	path := filepath.Join(directory, "raw.json")
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return "", &sandbox.Error{Kind: sandbox.KindIO, Message: err.Error()}
	}
	data, err := json.Marshal(output, json.Deterministic(true))
	if err == nil {
		if _, err = file.Write(data); err == nil {
			err = file.Sync()
		}
	}
	if closeErr := file.Close(); err == nil {
		err = closeErr
	}
	if err == nil {
		var dir *os.File
		if dir, err = os.Open(directory); err == nil {
			err = dir.Sync()
			cleanup.Close(dir)
		}
	}
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return "", &sandbox.Error{Kind: sandbox.KindIO, Message: err.Error()}
		}
		return "", &sandbox.Error{Kind: sandbox.KindIO, Message: err.Error()}
	}
	reference := path
	if host != "" {
		reference = filepath.Join(visible, filepath.Base(directory), "raw.json")
	}
	keep = true
	return reference, nil
}

// captureName creates one private capture directory with a short random name,
// as the Rust build does.
func captureName(parent string) (string, error) {
	if parent == "" {
		parent = os.TempDir()
	}
	var err error
	for range 100 {
		path := filepath.Join(parent, "spore-reduced-"+rand.Text()[:6])
		if err = os.Mkdir(path, 0o700); err == nil {
			return path, nil
		}
		if !errors.Is(err, fs.ErrExist) {
			break
		}
	}
	return "", err
}
