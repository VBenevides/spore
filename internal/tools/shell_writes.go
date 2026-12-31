// Conservative, lexical detection of obvious shell writes.
//
// This is advisory metadata for diagnostics and diff reporting. It is not a
// shell parser, not an authorization boundary, and not a complete detector.
// Nothing here executes a command or reads the filesystem.
package tools

import (
	"slices"
	"strings"
	"unicode/utf8"
)

const (
	maxScanBytes  = 65_536
	maxTokens     = 4_096
	maxWritePaths = 64
	maxPathBytes  = 512
)

// WriteKind names one kind of write that the scanner recognizes.
type WriteKind int

const (
	WriteRedirect WriteKind = iota
	WriteAppend
	WriteTee
	WriteInPlaceEdit
	WriteCopy
	WriteMove
	WriteRemove
	WriteDirectory
	WriteTouch
	WritePackageInstall
)

var writeKindNames = map[WriteKind]string{
	WriteRedirect:       "redirect",
	WriteAppend:         "append",
	WriteTee:            "tee",
	WriteInPlaceEdit:    "in_place_edit",
	WriteCopy:           "copy",
	WriteMove:           "move",
	WriteRemove:         "remove",
	WriteDirectory:      "directory",
	WriteTouch:          "touch",
	WritePackageInstall: "package_install",
}

func (k WriteKind) String() string { return writeKindNames[k] }

// ShellWrites is the bounded result of a lexical scan.
type ShellWrites struct {
	Detected  bool
	Kinds     []WriteKind
	Paths     []string
	Opaque    bool
	Truncated bool
}

func (w ShellWrites) kindsAsStrings() []string {
	out := make([]string, 0, len(w.Kinds))
	for _, kind := range w.Kinds {
		out = append(out, kind.String())
	}
	return out
}

// ToJSON gives the compact diagnostic form.
func (w ShellWrites) ToJSON() string {
	paths := w.Paths
	if paths == nil {
		paths = []string{}
	}
	return marshalJSON(map[string]any{
		"detected":  w.Detected,
		"kinds":     w.kindsAsStrings(),
		"paths":     paths,
		"opaque":    w.Opaque,
		"truncated": w.Truncated,
	})
}

// DetectShellWrites scans one command string.
func DetectShellWrites(command string) ShellWrites {
	var report detection
	scanEnd := len(command)
	if len(command) > maxScanBytes {
		report.truncated = true
		scanEnd = floorCharBoundary(command, maxScanBytes)
	}
	lexer := newLexer(command[:scanEnd])
	var words []word
	inCase := false
	inTest := false
	for {
		current, ok := lexer.nextToken()
		if !ok {
			break
		}
		switch current.kind {
		case tokenWord:
			pushWord(current.word, &words, &inCase, &inTest, &report)
		case tokenRedirect:
			target, has := lexer.nextToken()
			if inTest {
				if has {
					lexer.unread(target)
				}
				continue
			}
			if !has {
				target = token{}
			}
			handleRedirect(&report, current.append, target, has, lexer)
		case tokenInput, tokenHereString:
			if target, has := lexer.nextToken(); has {
				lexer.unread(target)
			}
		case tokenHeredoc:
			if target, has := lexer.nextToken(); has {
				lexer.unread(target)
			}
		case tokenProcessSubstitution, tokenArithmetic:
			report.opaque = true
		case tokenSeparator, tokenPipe, tokenAndOr, tokenOpen, tokenClose:
			finishWords(&words, &report)
			inTest = false
		}
	}
	finishWords(&words, &report)
	if len(lexer.pendingHeredocs) > 0 {
		report.opaque = true
	}
	report.opaque = report.opaque || lexer.opaque
	report.truncated = report.truncated || lexer.truncated
	return report.finish()
}

func pushWord(w word, words *[]word, inCase, inTest *bool, report *detection) {
	if *inCase {
		*inCase = w.text != "esac"
		return
	}
	if w.text == "case" && allLeading(*words) {
		*inCase = true
		report.opaque = true
		*words = (*words)[:0]
		return
	}
	if len(*words) <= 2 && (w.text == "[" || w.text == "[[" || w.text == "test") {
		*inTest = true
	}
	*words = append(*words, w)
}

func allLeading(words []word) bool {
	for _, w := range words {
		if !leadingWord(w.text) {
			return false
		}
	}
	return true
}

func handleRedirect(report *detection, appendMode bool, target token, has bool, lexer *lexer) {
	kind := WriteRedirect
	if appendMode {
		kind = WriteAppend
	}
	if !has || target.kind != tokenWord {
		if has {
			lexer.unread(target)
		}
		report.addKind(kind)
		return
	}
	w := target.word
	if strings.HasPrefix(w.text, "&") || w.text == "-" {
		return
	}
	if isDeviceSink(w.text) {
		return
	}
	report.addKind(kind)
	addPath(report, w)
}

func finishWords(words *[]word, report *detection) {
	if len(*words) == 0 {
		return
	}
	analyzeWords(*words, report)
	*words = (*words)[:0]
}

func analyzeWords(words []word, report *detection) {
	index := commandIndex(words)
	if index < 0 {
		return
	}
	command := basenameWord(words[index].text)
	args := words[index+1:]
	switch command {
	case "tee":
		teeWrite(report, args)
	case "sed":
		inPlace, files := sedFiles(args)
		inPlaceWrite(report, inPlace, files)
	case "perl":
		inPlace, files := perlFiles(args)
		inPlaceWrite(report, inPlace, files)
	case "cp":
		fileOperation(report, WriteCopy, args, []string{"-t", "--target-directory"})
	case "mv":
		fileOperation(report, WriteMove, args, []string{"-t", "--target-directory"})
	case "rm":
		fileOperation(report, WriteRemove, args, nil)
	case "mkdir":
		fileOperation(report, WriteDirectory, args, []string{"-m", "--mode", "-Z", "--context"})
	case "touch":
		fileOperation(report, WriteTouch, args, []string{"-d", "--date", "-r", "--reference", "-t", "--time"})
	case "find":
		findExec(report, args)
	default:
		if isPackageInstall(command, args) {
			report.addKind(WritePackageInstall)
		}
	}
}

func teeWrite(report *detection, args []word) {
	operands := operandWords(args, nil)
	if len(operands) == 0 {
		return
	}
	report.addKind(WriteTee)
	for _, w := range args {
		if w.text == "-a" || w.text == "--append" {
			report.addKind(WriteAppend)
		}
	}
	for _, w := range operands {
		addPath(report, w)
	}
}

func inPlaceWrite(report *detection, inPlace bool, files []word) {
	if !inPlace {
		return
	}
	report.addKind(WriteInPlaceEdit)
	for _, w := range files {
		addPath(report, w)
	}
}

func fileOperation(report *detection, kind WriteKind, args []word, valueOptions []string) {
	operands := operandWords(args, valueOptions)
	if len(operands) == 0 {
		return
	}
	report.addKind(kind)
	for _, w := range operands {
		addPath(report, w)
	}
}

func findExec(report *detection, args []word) {
	for index, w := range args {
		if w.text != "-exec" && w.text != "-execdir" && w.text != "-ok" && w.text != "-okdir" {
			continue
		}
		if index+1 >= len(args) {
			continue
		}
		next := args[index+1]
		command := basenameWord(next.text)
		rest := args[index+2:]
		var kind WriteKind
		found := true
		switch command {
		case "rm":
			kind = WriteRemove
		case "mv":
			kind = WriteMove
		case "cp":
			kind = WriteCopy
		case "tee":
			kind = WriteTee
		case "mkdir":
			kind = WriteDirectory
		case "touch":
			kind = WriteTouch
		case "sed":
			if nextHasInPlace(rest) {
				kind = WriteInPlaceEdit
			} else {
				found = false
			}
		case "perl":
			if nextHasInPlace(rest) {
				kind = WriteInPlaceEdit
			} else {
				found = false
			}
		default:
			found = false
		}
		if found {
			report.addKind(kind)
		}
	}
}

func nextHasInPlace(args []word) bool {
	for _, w := range args {
		if w.text == ";" || w.text == "+" {
			break
		}
		if w.text == "-i" || strings.HasPrefix(w.text, "-i.") ||
			strings.HasPrefix(w.text, "--in-place") ||
			(strings.HasPrefix(w.text, "-") && !strings.HasPrefix(w.text, "--") &&
				strings.Contains(w.text[1:], "i")) {
			return true
		}
	}
	return false
}

func operandWords(args []word, valueOptions []string) []word {
	var result []word
	index := 0
	endOptions := false
	for index < len(args) {
		text := args[index].text
		if !endOptions && text == "--" {
			endOptions = true
			index++
			continue
		}
		if !endOptions && strings.HasPrefix(text, "-") && text != "-" {
			if slices.Contains(valueOptions, text) {
				index += 2
			} else {
				index++
			}
			continue
		}
		result = append(result, args[index])
		index++
	}
	return result
}

type optionEffect struct {
	inPlace bool
	script  bool
	width   int
}

func editorFiles(args []word, classify func(string) optionEffect) (bool, []word) {
	inPlace := false
	scriptFromOption := false
	bareScript := false
	var files []word
	index := 0
	endOptions := false
	for index < len(args) {
		text := args[index].text
		if !endOptions && text == "--" {
			endOptions = true
			index++
			continue
		}
		if !endOptions && strings.HasPrefix(text, "-") && text != "-" {
			effect := classify(text)
			inPlace = inPlace || effect.inPlace
			scriptFromOption = scriptFromOption || effect.script
			index += effect.width
			continue
		}
		if !scriptFromOption && !bareScript {
			bareScript = true
		} else {
			files = append(files, args[index])
		}
		index++
	}
	return inPlace, files
}

func sedOption(text string) optionEffect {
	switch {
	case text == "--in-place":
		return optionEffect{true, false, 1}
	case text == "-e" || text == "--expression" || text == "-f" || text == "--file":
		return optionEffect{false, true, 2}
	case strings.HasPrefix(text, "--in-place="):
		return optionEffect{true, false, 1}
	case strings.HasPrefix(text, "--expression=") || strings.HasPrefix(text, "--file="):
		return optionEffect{false, true, 1}
	case strings.HasPrefix(text, "-i") && !strings.HasPrefix(text, "--"):
		return optionEffect{true, false, 1}
	}
	return optionEffect{false, false, 1}
}

func perlOption(text string) optionEffect {
	if text == "--in-place" || strings.HasPrefix(text, "--in-place=") {
		return optionEffect{true, false, 1}
	}
	if strings.HasPrefix(text, "--") {
		return optionEffect{false, false, 1}
	}
	inPlace := strings.Contains(text[1:], "i")
	switch text {
	case "-e", "-E":
		return optionEffect{inPlace, true, 2}
	case "-I", "-M", "-m":
		return optionEffect{inPlace, false, 2}
	}
	return optionEffect{inPlace, false, 1}
}

func sedFiles(args []word) (bool, []word)  { return editorFiles(args, sedOption) }
func perlFiles(args []word) (bool, []word) { return editorFiles(args, perlOption) }

func isPackageInstall(command string, args []word) bool {
	for _, w := range args {
		if w.text == "--dry-run" || w.text == "--simulate" || w.text == "--no-install" {
			return false
		}
	}
	words := make([]string, 0, len(args))
	for _, w := range args {
		words = append(words, w.text)
	}
	first := ""
	if len(words) > 0 {
		first = words[0]
	}
	switch command {
	case "npm", "pnpm", "yarn", "bun":
		return first == "install" || first == "i" || first == "ci" || first == "add"
	case "cargo", "pip", "pip3", "go", "gem", "brew":
		return first == "install"
	case "apt", "apt-get", "dnf", "yum", "zypper":
		return first == "install"
	case "pacman":
		for _, w := range words {
			if strings.HasPrefix(w, "-S") || w == "--sync" {
				return true
			}
		}
		return false
	case "composer":
		return first == "install" || first == "require"
	case "python", "python3":
		return first == "-m" && len(words) > 1 && words[1] == "pip" && len(words) > 2 && words[2] == "install"
	}
	if pythonVersionName(command) {
		return first == "-m" && len(words) > 1 && words[1] == "pip" && len(words) > 2 && words[2] == "install"
	}
	return false
}

func pythonVersionName(name string) bool {
	rest, ok := strings.CutPrefix(name, "python3.")
	if !ok || rest == "" {
		return false
	}
	for _, r := range rest {
		if (r < '0' || r > '9') && r != '.' {
			return false
		}
	}
	return true
}

func commandIndex(words []word) int {
	index := 0
	for index < len(words) {
		text := words[index].text
		if text == "" || isAssignment(text) || leadingWord(text) {
			index++
			continue
		}
		if isWrapper(text) {
			index = skipWrapper(words, index)
			continue
		}
		return index
	}
	return -1
}

func leadingWord(text string) bool {
	switch text {
	case "if", "then", "else", "elif", "fi", "do", "done", "while", "until",
		"for", "in", "esac", "!", "{", "}", "[", "[[", "function", "case", "select":
		return true
	}
	return isAssignment(text)
}

func isWrapper(text string) bool {
	switch text {
	case "sudo", "doas", "env", "command", "builtin", "exec", "nohup", "time",
		"nice", "stdbuf", "timeout", "xargs":
		return true
	}
	return false
}

func skipEnv(words []word, next int) int {
	for next < len(words) {
		text := words[next].text
		if text == "--" {
			return next + 1
		}
		switch {
		case text == "-u" || text == "--unset":
			next += 2
		case strings.HasPrefix(text, "-") && text != "-":
			next++
		case isAssignment(text):
			next++
		default:
			return next
		}
	}
	return next
}

func skipWrapper(words []word, index int) int {
	wrapper := words[index].text
	next := index + 1
	switch wrapper {
	case "timeout":
		if next < len(words) && !strings.HasPrefix(words[next].text, "-") {
			next++
		}
		next = skipOptions(words, next, []string{"-s", "--signal", "-k", "--kill-after"})
	case "nice":
		next = skipOptions(words, next, []string{"-n", "--adjustment"})
	case "stdbuf":
		next = skipOptions(words, next, []string{"-i", "-o", "-e", "--input", "--output", "--error"})
	case "xargs":
		next = skipOptions(words, next, []string{
			"-a", "--arg-file", "-d", "--delimiter", "-E", "-e", "-I", "-i", "-L", "-l",
			"-n", "-P", "-s",
		})
	case "sudo", "doas":
		next = skipOptions(words, next, []string{
			"-u", "--user", "-g", "--group", "-h", "--host", "-p", "--prompt", "-C",
			"--close-from", "-T", "--command-timeout", "-U", "--other-user", "-r",
			"--role", "-D", "--chdir", "-R", "--chroot",
		})
	case "env":
		next = skipEnv(words, next)
	case "command", "builtin", "exec", "nohup", "time":
		next = skipOptions(words, next, []string{"-a", "-n"})
	}
	return min(next, len(words))
}

func skipOptions(words []word, index int, valueOptions []string) int {
	for index < len(words) {
		text := words[index].text
		if text == "--" {
			return index + 1
		}
		if strings.HasPrefix(text, "-") && text != "-" {
			if slices.Contains(valueOptions, text) {
				index += 2
			} else {
				index++
			}
			continue
		}
		break
	}
	return min(index, len(words))
}

func isAssignment(text string) bool {
	name, _, found := strings.Cut(text, "=")
	if !found || name == "" {
		return false
	}
	for index, b := range []byte(name) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && b != '_' && (index <= 0 || b < '0' || b > '9') {
			return false
		}
	}
	return true
}

func basenameWord(command string) string {
	if index := strings.LastIndexByte(command, '/'); index >= 0 {
		return command[index+1:]
	}
	return command
}

func addPath(report *detection, w word) {
	if len(report.paths) >= maxWritePaths {
		report.truncated = true
		return
	}
	if !pathLike(w) {
		if strings.ContainsAny(w.text, "$`*?[]") {
			report.opaque = true
		}
		return
	}
	if isDeviceSink(w.text) {
		return
	}
	if report.seenPaths == nil {
		report.seenPaths = map[string]bool{}
	}
	if report.seenPaths[w.text] {
		return
	}
	report.seenPaths[w.text] = true
	report.paths = append(report.paths, w.text)
}

func pathLike(w word) bool {
	text := w.text
	if text == "" || len(text) > maxPathBytes || strings.HasPrefix(text, "-") || strings.HasPrefix(text, "&") {
		return false
	}
	for _, r := range text {
		if r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' {
			continue
		}
		if strings.ContainsRune("-_.:/~+@,=", r) || (w.quoted && r == ' ') {
			continue
		}
		return false
	}
	return true
}

func isDeviceSink(text string) bool {
	switch text {
	case "/dev/null", "/dev/stdout", "/dev/stderr", "/dev/tty", "-", "/dev/fd/1", "/dev/fd/2":
		return true
	}
	return false
}

func floorCharBoundary(text string, index int) int {
	index = min(index, len(text))
	for index > 0 && index < len(text) && !utf8.RuneStart(text[index]) {
		index--
	}
	return index
}

type detection struct {
	kinds     [10]bool
	paths     []string
	seenPaths map[string]bool
	opaque    bool
	truncated bool
}

func (d *detection) addKind(kind WriteKind) {
	d.kinds[kind] = true
}

func (d *detection) finish() ShellWrites {
	var kinds []WriteKind
	for kind := WriteKind(0); kind <= WritePackageInstall; kind++ {
		if d.kinds[kind] {
			kinds = append(kinds, kind)
		}
	}
	return ShellWrites{
		Detected:  len(kinds) > 0,
		Kinds:     kinds,
		Paths:     append([]string{}, d.paths...),
		Opaque:    d.opaque,
		Truncated: d.truncated,
	}
}

type word struct {
	text   string
	quoted bool
}

type tokenKind int

const (
	tokenWord tokenKind = iota
	tokenSeparator
	tokenPipe
	tokenAndOr
	tokenRedirect
	tokenInput
	tokenHereString
	tokenHeredoc
	tokenProcessSubstitution
	tokenArithmetic
	tokenOpen
	tokenClose
)

type token struct {
	kind   tokenKind
	append bool
	word   word
}

type pendingHeredoc struct {
	delimiter string
	hasDelim  bool
	stripTabs bool
}

type lexer struct {
	input           string
	bytes           []byte
	index           int
	opaque          bool
	truncated       bool
	tokens          int
	hasPending      bool
	pending         token
	pendingHeredocs []pendingHeredoc
}

func newLexer(input string) *lexer {
	return &lexer{input: input, bytes: []byte(input)}
}

func (l *lexer) unread(t token) {
	l.hasPending = true
	l.pending = t
}

func (l *lexer) nextToken() (token, bool) {
	if l.hasPending {
		l.hasPending = false
		return l.pending, true
	}
	if l.tokens >= maxTokens {
		l.truncated = true
		return token{}, false
	}
	for {
		if l.index >= len(l.bytes) {
			return token{}, false
		}
		b := l.bytes[l.index]
		if t, ok := l.step(b); ok {
			return t, true
		}
	}
}

func (l *lexer) step(b byte) (token, bool) {
	switch b {
	case ' ', '\t', '\r':
		l.index++
	case '#':
		l.skipComment()
	case '\n':
		l.index++
		l.skipHeredocBodies()
		return l.emit(token{kind: tokenSeparator}), true
	case ';':
		l.index++
		return l.emit(token{kind: tokenSeparator}), true
	case '|':
		return l.pipeToken(), true
	case '&':
		return l.ampersandToken(), true
	case '>':
		return l.outputToken()
	case '<':
		return l.inputToken()
	case '(':
		return l.openToken()
	case ')':
		l.index++
		return l.emit(token{kind: tokenClose}), true
	case '`':
		l.index++
		l.skipBacktick()
		l.opaque = true
	default:
		return l.readWordToken()
	}
	return token{}, false
}

func (l *lexer) emit(t token) token {
	l.tokens++
	return t
}

func (l *lexer) peekAt(offset int) (byte, bool) {
	if l.index+offset < len(l.bytes) {
		return l.bytes[l.index+offset], true
	}
	return 0, false
}

func (l *lexer) pipeToken() token {
	if b, ok := l.peekAt(1); ok && b == '|' {
		l.index += 2
		return l.emit(token{kind: tokenAndOr})
	}
	l.index++
	return l.emit(token{kind: tokenPipe})
}

func (l *lexer) ampersandToken() token {
	b, ok := l.peekAt(1)
	switch {
	case ok && b == '&':
		l.index += 2
		return l.emit(token{kind: tokenAndOr})
	case ok && b == '>':
		l.index += 2
		appendMode := false
		if c, ok := l.peekAt(0); ok && c == '>' {
			appendMode = true
			l.index++
		}
		return l.emit(token{kind: tokenRedirect, append: appendMode})
	}
	l.index++
	return l.emit(token{kind: tokenSeparator})
}

func (l *lexer) outputToken() (token, bool) {
	l.index++
	if b, ok := l.peekAt(0); ok && b == '(' {
		l.index++
		l.skipBalanced('(', ')')
		l.opaque = true
		return token{}, false
	}
	if b, ok := l.peekAt(0); ok && b == '&' {
		next, hasNext := l.peekAt(1)
		if !hasNext || next == '-' || (next >= '0' && next <= '9') {
			l.index++
			if hasNext {
				l.index++
				for {
					digit, more := l.peekAt(0)
					if !more || digit < '0' || digit > '9' {
						break
					}
					l.index++
				}
			}
			return token{}, false
		}
	}
	appendMode := false
	if b, ok := l.peekAt(0); ok && (b == '>' || b == '|') {
		appendMode = b == '>'
		l.index++
	}
	return l.emit(token{kind: tokenRedirect, append: appendMode}), true
}

func (l *lexer) inputToken() (token, bool) {
	b1, ok1 := l.peekAt(1)
	b2, ok2 := l.peekAt(2)
	if ok1 && b1 == '<' && ok2 && b2 == '<' {
		l.index += 3
		return l.emit(token{kind: tokenHereString}), true
	}
	if ok1 && b1 == '<' {
		l.index += 2
		stripTabs := false
		if b, ok := l.peekAt(0); ok && b == '-' {
			stripTabs = true
			l.index++
		}
		l.pendingHeredocs = append(l.pendingHeredocs, pendingHeredoc{stripTabs: stripTabs})
		return l.emit(token{kind: tokenHeredoc}), true
	}
	if ok1 && b1 == '>' {
		l.index += 2
		return l.emit(token{kind: tokenRedirect}), true
	}
	if ok1 && b1 == '(' {
		l.index += 2
		l.skipBalanced('(', ')')
		l.opaque = true
		return token{}, false
	}
	l.index++
	return l.emit(token{kind: tokenInput}), true
}

func (l *lexer) openToken() (token, bool) {
	if b, ok := l.peekAt(1); ok && b == '(' {
		l.index += 2
		l.skipArithmetic()
		l.opaque = true
		return token{}, false
	}
	l.index++
	return l.emit(token{kind: tokenOpen}), true
}

func (l *lexer) readWordToken() (token, bool) {
	w, ok := l.readWord()
	l.tokens++
	if !ok {
		return token{}, false
	}
	if len(l.pendingHeredocs) > 0 {
		last := &l.pendingHeredocs[len(l.pendingHeredocs)-1]
		if !last.hasDelim {
			last.delimiter = w.text
			last.hasDelim = true
		}
	}
	return token{kind: tokenWord, word: w}, true
}

func (l *lexer) readWord() (word, bool) {
	var text strings.Builder
	quoted := false
	for l.index < len(l.bytes) {
		b := l.bytes[l.index]
		switch b {
		case ' ', '\t', '\r', '\n', ';', '|', '&', '(', ')', '<', '>':
			goto done
		case '\'':
			quoted = true
			l.index++
			l.readSingleQuoted(&text)
		case '"':
			quoted = true
			l.index++
			l.readDoubleQuoted(&text)
		case '\\':
			l.index++
			l.pushEscaped(&text)
		case '`':
			l.index++
			l.skipBacktick()
			l.opaque = true
		case '$':
			l.readDollar(&text)
		case '#':
			if text.Len() == 0 {
				l.skipComment()
				goto done
			}
			fallthrough
		default:
			if ch, ok := l.nextChar(); ok {
				text.WriteRune(ch)
			} else {
				goto done
			}
		}
	}
done:
	if text.Len() == 0 && !quoted {
		return word{}, false
	}
	return word{text: text.String(), quoted: quoted}, true
}

func (l *lexer) pushEscaped(text *strings.Builder) {
	if ch, ok := l.nextChar(); ok && ch != '\n' {
		text.WriteRune(ch)
	}
}

func (l *lexer) readSingleQuoted(text *strings.Builder) {
	for {
		ch, ok := l.nextChar()
		if !ok {
			break
		}
		if ch == '\'' {
			return
		}
		text.WriteRune(ch)
	}
	l.opaque = true
}

func (l *lexer) readDoubleQuoted(text *strings.Builder) {
	for {
		ch, ok := l.nextChar()
		if !ok {
			break
		}
		switch ch {
		case '"':
			return
		case '\\':
			l.pushEscaped(text)
		case '`':
			l.skipBacktick()
			l.opaque = true
		case '$':
			l.readDollar(text)
		default:
			text.WriteRune(ch)
		}
	}
	l.opaque = true
}

func (l *lexer) readDollar(text *strings.Builder) {
	b, ok := l.peekAt(1)
	if ok {
		switch b {
		case '(':
			l.index += 2
			l.skipBalanced('(', ')')
			l.opaque = true
			return
		case '{':
			l.index += 2
			l.skipBalanced('{', '}')
			l.opaque = true
			return
		case '\'':
			l.index += 2
			l.readAnsiQuoted(text)
			return
		case '"':
			l.index += 2
			l.readDoubleQuoted(text)
			return
		}
	}
	text.WriteByte('$')
	l.index++
	l.opaque = true
}

func (l *lexer) readAnsiQuoted(text *strings.Builder) {
	for {
		ch, ok := l.nextChar()
		if !ok {
			break
		}
		switch ch {
		case '\'':
			return
		case '\\':
			if escaped, ok := l.nextChar(); ok {
				text.WriteRune(escaped)
			}
		default:
			text.WriteRune(ch)
		}
	}
	l.opaque = true
}

func (l *lexer) skipComment() {
	for l.index < len(l.bytes) && l.bytes[l.index] != '\n' {
		l.index++
	}
}

func (l *lexer) skipBacktick() {
	for l.index < len(l.bytes) {
		switch l.bytes[l.index] {
		case '\\':
			l.index += 2
		case '`':
			l.index++
			return
		default:
			l.index++
		}
	}
	l.opaque = true
}

func (l *lexer) skipBalanced(open, close byte) {
	depth := 1
	for l.index < len(l.bytes) {
		b := l.bytes[l.index]
		switch b {
		case '\'':
			l.index++
			l.skipSingleRaw()
		case '"':
			l.index++
			l.skipDoubleRaw()
		case '\\':
			l.index = min(l.index+2, len(l.bytes))
		case open:
			depth++
			l.index++
		case close:
			depth--
			l.index++
			if depth == 0 {
				return
			}
		default:
			l.index++
		}
	}
	l.opaque = true
	l.truncated = true
}

func (l *lexer) skipArithmetic() {
	for l.index < len(l.bytes) {
		if l.bytes[l.index] == ')' {
			if b, ok := l.peekAt(1); ok && b == ')' {
				l.index += 2
				return
			}
		}
		l.index++
	}
	l.opaque = true
	l.truncated = true
}

func (l *lexer) skipSingleRaw() {
	for l.index < len(l.bytes) {
		b := l.bytes[l.index]
		l.index++
		if b == '\'' {
			return
		}
	}
	l.opaque = true
}

func (l *lexer) skipDoubleRaw() {
	for l.index < len(l.bytes) {
		switch l.bytes[l.index] {
		case '\\':
			l.index += 2
		case '"':
			l.index++
			return
		default:
			l.index++
		}
	}
	l.opaque = true
}

func (l *lexer) skipHeredocBodies() {
	pending := l.pendingHeredocs
	l.pendingHeredocs = nil
	for _, heredoc := range pending {
		if !heredoc.hasDelim {
			l.giveUp()
			l.index = len(l.bytes)
			return
		}
		if !l.skipHeredocBody(heredoc.delimiter, heredoc.stripTabs) {
			l.giveUp()
			return
		}
	}
}

func (l *lexer) giveUp() {
	l.opaque = true
	l.truncated = true
}

func (l *lexer) skipHeredocBody(delimiter string, stripTabs bool) bool {
	for l.index < len(l.bytes) {
		start := l.index
		end := len(l.bytes)
		if offset := strings.IndexByte(l.input[start:], '\n'); offset >= 0 {
			end = start + offset
		}
		line := l.input[start:end]
		if stripTabs {
			line = strings.TrimLeft(line, "\t")
		}
		if end < len(l.bytes) {
			l.index = end + 1
		} else {
			l.index = end
		}
		if strings.TrimRight(line, "\r") == delimiter {
			return true
		}
	}
	return false
}

func (l *lexer) nextChar() (rune, bool) {
	if l.index >= len(l.bytes) {
		return 0, false
	}
	r, size := utf8.DecodeRune(l.bytes[l.index:])
	l.index += size
	return r, true
}
