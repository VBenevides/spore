package tui

import (
	"fmt"
	"strings"
	"unicode"
	"unicode/utf8"
)

var busyCommands = []CommandKind{
	CommandKindSettings, CommandKindStorage, CommandKindModel, CommandKindUsage,
	CommandKindAccounts, CommandKindJobs, CommandKindServices, CommandKindAgents,
	CommandKindBranch, CommandKindRewind, CommandKindTree, CommandKindSendQueue,
	CommandKindSendSteer, CommandKindProfiling, CommandKindHelp, CommandKindHotkeys,
	CommandKindFs, CommandKindClear, CommandKindAttach, CommandKindSession,
	CommandKindGoal, CommandKindLogin, CommandKindApiProxy, CommandKindSandbox,
}

var deferredCommands = []CommandKind{
	CommandKindMode, CommandKindApprovalPolicy, CommandKindAdhd, CommandKindDelegate,
}

func commandAllowedWhileBusy(kind CommandKind) bool {
	for _, candidate := range busyCommands {
		if candidate == kind {
			return true
		}
	}
	for _, candidate := range deferredCommands {
		if candidate == kind {
			return true
		}
	}
	return false
}

// CommandSpecFor resolves an advertised command name or alias.
func CommandSpecFor(name string) *CommandSpec {
	for index := range CommandSpecs {
		spec := &CommandSpecs[index]
		if spec.Name == name {
			return spec
		}
		for _, alias := range spec.Aliases {
			if alias == name {
				return spec
			}
		}
	}
	return nil
}

func requiresSoloPrompt(kind CommandKind) bool {
	switch kind {
	case CommandKindNew, CommandKindResume, CommandKindModel, CommandKindThinking,
		CommandKindLogin, CommandKindSettings, CommandKindUsage, CommandKindCompact,
		CommandKindGoal, CommandKindDelegate, CommandKindMode, CommandKindApprovalPolicy,
		CommandKindAccounts, CommandKindJobs, CommandKindServices, CommandKindAgents,
		CommandKindBranch, CommandKindRewind, CommandKindTree, CommandKindAttach,
		CommandKindBtw, CommandKindRequest, CommandKindExec:
		return true
	}
	return false
}

var noArgDirectives = []string{
	"/clear", "/help", "/hotkeys", "/session", "/adhd", "/send-queue", "/send-steer",
}

func isNoArgDirective(word string) bool {
	for _, directive := range noArgDirectives {
		if directive == word {
			return true
		}
	}
	return false
}

func isSendModeCommand(name string) bool {
	return name == "/send-queue" || name == "/send-steer"
}

func hasSkillToken(text string) bool {
	for _, word := range strings.Fields(text) {
		if name, ok := strings.CutPrefix(word, "/skill:"); ok && name != "" {
			return true
		}
	}
	return false
}

func soloSkillName(text string) (string, bool) {
	words := strings.Fields(text)
	if len(words) != 1 {
		return "", false
	}
	name, ok := strings.CutPrefix(words[0], "/skill:")
	if !ok || !validSkillName(name) {
		return "", false
	}
	return name, true
}

func unescapeDoubleSlash(text string) string {
	index := strings.IndexByte(text, '/')
	if index < 0 {
		return text
	}
	return text[:index] + text[index+1:]
}

func collapsedCommandToken(word string) string {
	if strings.HasPrefix(word, "//") && CommandSpecFor(word[1:]) != nil {
		return word[1:]
	}
	return word
}

func collapsedLeadingCommand(text string) (string, bool) {
	trimmed := strings.TrimLeftFunc(text, unicode.IsSpace)
	if !strings.HasPrefix(trimmed, "//") {
		return "", false
	}
	rest := trimmed[1:]
	fields := strings.Fields(rest)
	if len(fields) == 0 || CommandSpecFor(fields[0]) == nil {
		return "", false
	}
	return unescapeDoubleSlash(text), true
}

func lastWhitespaceByte(text string) int {
	last := -1
	for index, character := range text {
		if unicode.IsSpace(character) {
			last = index
		}
	}
	return last
}

func trailingBtwQuestion(text string) (string, bool) {
	trimmed := strings.TrimRightFunc(text, unicode.IsSpace)
	boundary := lastWhitespaceByte(trimmed)
	if boundary < 0 {
		return "", false
	}
	head, tail := trimmed[:boundary], trimmed[boundary:]
	if collapsedCommandToken(strings.TrimSpace(tail)) != "/btw" {
		return "", false
	}
	question := strings.TrimSpace(head)
	if question == "" {
		return "", false
	}
	return "/btw " + question, true
}

type inputToken struct {
	Start, End int
	Word       string
}

func inputTokens(line string) []inputToken {
	var tokens []inputToken
	start := -1
	for index, character := range line {
		if unicode.IsSpace(character) {
			if start >= 0 {
				tokens = append(tokens, inputToken{start, index, line[start:index]})
				start = -1
			}
		} else if start < 0 {
			start = index
		}
	}
	if start >= 0 {
		tokens = append(tokens, inputToken{start, len(line), line[start:]})
	}
	return tokens
}

// InlineCommand finds an explicit double-slash command inside a draft and
// returns the command plus the draft with that token removed.
func InlineCommand(text string) (string, string, bool) {
	tokens := inputTokens(text)
	if len(tokens) == 0 || CommandSpecFor(tokens[0].Word) != nil {
		return "", "", false
	}
	for _, token := range tokens[1:] {
		if !strings.HasPrefix(token.Word, "/") {
			continue
		}
		command := token.Word[1:]
		if !strings.HasPrefix(command, "/") || CommandSpecFor(command) == nil || isSendModeCommand(command) {
			continue
		}
		before := text[:token.Start]
		after := strings.TrimLeft(text[token.End:], " \t")
		var draft string
		if after == "" {
			draft = strings.TrimRight(before, " \t")
		} else {
			draft = before + after
		}
		return command, draft, true
	}
	return "", "", false
}

func startsWithDetachedCommand(text string) bool {
	trimmed := strings.TrimLeftFunc(text, unicode.IsSpace)
	for _, name := range []string{"/btw", "/request", "/exec"} {
		if rest, ok := strings.CutPrefix(trimmed, name); ok {
			if rest == "" {
				return true
			}
			character, _ := utf8.DecodeRuneInString(rest)
			if unicode.IsSpace(character) {
				return true
			}
		}
	}
	return false
}

func filesystemDirective(line string, tokens []inputToken, index int) (string, int) {
	pathEnd := len(tokens)
	for offset := index + 1; offset < len(tokens); offset++ {
		if isNoArgDirective(tokens[offset].Word) {
			pathEnd = offset
			break
		}
	}
	end := len(line)
	if pathEnd < len(tokens) {
		end = tokens[pathEnd].Start
	}
	path := strings.TrimSpace(line[tokens[index].End:end])
	if path == "" {
		return "/fs", pathEnd
	}
	return "/fs " + path, pathEnd
}

func directivesFromTokens(line string, tokens []inputToken, leading bool) ([]string, bool) {
	var directives []string
	index := 0
	for index < len(tokens) {
		raw := tokens[index].Word
		word := collapsedCommandToken(raw)
		opensMessage := leading && index == 0
		if word == "/send-queue" || word == "/send-steer" {
			if !opensMessage && !strings.HasPrefix(raw, "//") {
				return nil, false
			}
			if index+1 < len(tokens) && tokens[index+1].Word == "always" {
				directives = append(directives, word+" always")
				index += 2
				continue
			}
			directives = append(directives, word)
			index++
			continue
		}
		if isNoArgDirective(word) {
			directives = append(directives, word)
			index++
			continue
		}
		if word != "/fs" {
			return nil, false
		}
		directive, next := filesystemDirective(line, tokens, index)
		directives = append(directives, directive)
		index = next
	}
	return directives, len(directives) > 0
}

func trailingLineDirectives(line string, leading bool) (string, []string, bool) {
	tokens := inputTokens(line)
	for start := 0; start < len(tokens); start++ {
		directives, ok := directivesFromTokens(line, tokens[start:], leading && start == 0)
		if !ok {
			continue
		}
		prompt := strings.TrimRightFunc(line[:tokens[start].Start], unicode.IsSpace)
		return prompt, directives, true
	}
	return "", nil, false
}

// ParsedInput is a prompt with its trailing slash directives removed.
type ParsedInput struct {
	Prompt     string
	Directives []string
}

func textLines(text string) []string {
	if text == "" {
		return nil
	}
	text = strings.ReplaceAll(text, "\r\n", "\n")
	lines := strings.Split(text, "\n")
	if strings.HasSuffix(text, "\n") {
		lines = lines[:len(lines)-1]
	}
	return lines
}

// ParseTrailingCommands separates whole-line or final-token directives from
// prompt text while preserving internal indentation and blank lines.
func ParseTrailingCommands(text string) ParsedInput {
	lines := textLines(text)
	for len(lines) > 0 && strings.TrimSpace(lines[len(lines)-1]) == "" {
		lines = lines[:len(lines)-1]
	}
	var lowerDirectives []string
	for len(lines) > 0 {
		trimmed := strings.TrimSpace(lines[len(lines)-1])
		if trimmed == "" {
			lines = lines[:len(lines)-1]
			continue
		}
		fields := strings.Fields(trimmed)
		first := ""
		if len(fields) > 0 {
			first = fields[0]
		}
		lineCommand := CommandSpecFor(first) != nil && (len(lines) == 1 || !isSendModeCommand(first))
		if !lineCommand {
			break
		}
		lowerDirectives = append(lowerDirectives, trimmed)
		lines = lines[:len(lines)-1]
	}
	var prefixDirectives []string
	if len(lines) > 0 {
		if prompt, directives, ok := trailingLineDirectives(lines[len(lines)-1], len(lines) == 1); ok {
			if strings.TrimSpace(prompt) == "" {
				lines = lines[:len(lines)-1]
			} else {
				lines[len(lines)-1] = prompt
			}
			prefixDirectives = directives
		}
	}
	directives := append(prefixDirectives, reverseStrings(lowerDirectives)...)
	first := len(lines)
	for index, line := range lines {
		if strings.TrimSpace(line) != "" {
			first = index
			break
		}
	}
	lines = lines[first:]
	prompt := strings.TrimRightFunc(strings.Join(lines, "\n"), unicode.IsSpace)
	return ParsedInput{Prompt: prompt, Directives: directives}
}

func reverseStrings(values []string) []string {
	out := make([]string, len(values))
	for i := range values {
		out[i] = values[len(values)-1-i]
	}
	return out
}

func quotePath(path string) string {
	if !strings.ContainsFunc(path, unicode.IsSpace) {
		return path
	}
	escaped := strings.ReplaceAll(path, "\\", "\\\\")
	escaped = strings.ReplaceAll(escaped, "\"", "\\\"")
	return "\"" + escaped + "\""
}

func FsDirective(path, usage string, state *ClientState, prompt *string, replacement **string) {
	if path == "" {
		state.CommandNote("Usage: " + usage)
		*replacement = nil
		return
	}
	quoted := quotePath(path)
	if strings.TrimSpace(*prompt) == "" {
		value := quoted
		*replacement = &value
	} else {
		*prompt += "\n" + quoted
	}
}

func CommandsIn(context CommandContext) []CommandSpec {
	var specs []CommandSpec
	for _, spec := range CommandSpecs {
		if spec.Context == context {
			specs = append(specs, spec)
		}
	}
	return specs
}

// HelpText renders the commands for a context from the same table as dispatch.
func CommandHelpText(context CommandContext) string {
	specs := CommandsIn(context)
	width := 0
	for _, spec := range specs {
		width = max(width, len(spec.Usage))
	}
	var rows []string
	for _, spec := range specs {
		aliases := ""
		if len(spec.Aliases) > 0 {
			aliases = " · aliases: " + strings.Join(spec.Aliases, " ")
		}
		rows = append(rows, fmt.Sprintf("  %-*s  %s%s", width, spec.Usage, spec.Description, aliases))
	}
	return "Commands:\n" + strings.Join(rows, "\n") + "\n\nPrompt syntax: /skill:NAME applies a skill."
}

func commandLike(token string) bool {
	name, ok := strings.CutPrefix(token, "/")
	if !ok || name == "" {
		return false
	}
	for _, character := range name {
		if (character < 'a' || character > 'z') && (character < 'A' || character > 'Z') &&
			(character < '0' || character > '9') && character != '_' && character != '-' {
			return false
		}
	}
	return true
}

func UnknownCommandError(command string, state *ClientState) string {
	commands := FilterSuggestions(command, CommandContextChat)
	name := strings.TrimLeft(command, "/")
	var skills []string
	for _, skill := range state.Skills {
		if strings.HasPrefix(skill.Name, name) {
			skills = append(skills, skill.Name)
			if len(skills) == 2 {
				break
			}
		}
	}
	hint := ""
	switch len(commands) {
	case 1:
		hint = " Did you mean " + commands[0] + "?"
	case 2:
		hint = " Did you mean " + commands[0] + " or " + commands[1] + "?"
	default:
		if len(commands) == 0 {
			switch len(skills) {
			case 1:
				hint = " Did you mean /skill:" + skills[0] + "?"
			case 2:
				hint = " Did you mean /skill:" + skills[0] + " or /skill:" + skills[1] + "?"
			}
		}
	}
	return fmt.Sprintf("Unknown command %s.%s Type /help to list commands. Use //%s to send it as text.", command, hint, name)
}

func bareSlashError() string {
	return "A bare / names no command. Type /help to list commands."
}

func UnknownSkillError(name string, state *ClientState) string {
	var suggestions []string
	for _, skill := range state.Skills {
		if strings.HasPrefix(skill.Name, name) {
			suggestions = append(suggestions, skill.Name)
			if len(suggestions) == 2 {
				break
			}
		}
	}
	hint := ""
	switch len(suggestions) {
	case 1:
		hint = " Did you mean /skill:" + suggestions[0] + "?"
	case 2:
		hint = " Did you mean /skill:" + suggestions[0] + " or /skill:" + suggestions[1] + "?"
	}
	return fmt.Sprintf("Unknown skill /skill:%s.%s Press Tab to accept a completion. Add text to send it as a prompt.", name, hint)
}

func FilterSuggestions(input string, context CommandContext) []string {
	prefix := strings.TrimSpace(input)
	var names []string
	for _, spec := range CommandSpecs {
		if spec.Context != context {
			continue
		}
		matched := strings.HasPrefix(spec.Name, prefix)
		if !matched {
			for _, alias := range spec.Aliases {
				if strings.HasPrefix(alias, prefix) {
					matched = true
					break
				}
			}
		}
		if matched {
			names = append(names, spec.Name)
		}
	}
	return names
}

func TabCompletion(input string) (string, bool) {
	matches := 0
	found := ""
	for _, name := range Commands {
		if strings.HasPrefix(name, input) {
			matches++
			found = name
		}
	}
	if matches != 1 {
		return "", false
	}
	return found + " ", true
}

func HotkeysText() string {
	rows := []string{"Keys:"}
	for _, spec := range Hotkeys {
		rows = append(rows, fmt.Sprintf("  %s · %s: %s", spec.Context, spec.Keys, spec.Action))
	}
	return strings.Join(rows, "\n")
}
