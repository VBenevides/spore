// The prompt, truncation and compaction rules of the reviewed Pi 1.10.0
// contract. See data/pi_contract.json and docs/native-backends.md for the
// provenance and the deviations.

package agent

import (
	"context"
	"crypto/sha256"
	_ "embed"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"maps"
	"slices"
	"strings"
	"unicode/utf16"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/models"
)

// The limits of the Pi contract.
const (
	PiReserveTokens    = 16_384
	PiKeepRecentTokens = 20_000
	PiSummaryTokens    = 16_384
	PiSplitSummaryMax  = 8_000
	PiMaxLines         = 2_000
	PiMaxBytes         = 50 * 1024
)

//go:embed data/pi_contract.json
var piContractData []byte

type piContract struct {
	SummaryPrompt string `json:"summary_prompt"`
	SummaryUpdate string `json:"summary_update"`
	SummarySystem string `json:"summary_system"`
	TurnSummary   string `json:"turn_summary"`
}

var pi = func() (contract piContract) {
	if err := json.Unmarshal(piContractData, &contract); err != nil {
		panic("embedded Pi contract: " + err.Error())
	}
	return contract
}()

const (
	piPreamble = "You are Spore, a coding assistant running inside the Spore agent harness. Help users inspect files, run commands, and modify code."
	piDocs     = "<docs>\nSpore documentation (read only when the user asks about Spore itself):\n- Use the installed spore --help or spore-server --help for CLI options.\n- If the user provides a Spore source checkout, use its README.md and docs/ directory.\n- Relevant source documents: docs/native-backends.md, docs/server.md, docs/tui.md, docs/prompt.md, docs/resources.md, docs/execution.md, and docs/authentication.md.\n- Resolve these paths under that checkout, not the current project.\n- Do not assume that source documentation or extra executables are installed.\n- If the relevant documentation is unavailable, ask the user for its location.\n</docs>"
	// Do not promise image attachments, which this port does not accept.
	piReadDescription = "Read the contents of a UTF-8 text file. Output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete."
	piBashDescription = "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last 2000 lines or 50KB (whichever is hit first). Full host captures are retained. Optionally provide a timeout in seconds; host timeout and execution policy still apply."
)

// PiAssets is the contract with the Spore identity and the prompt of the
// selected tools.
func PiAssets(cwd string, selected []string) jsontext.Value {
	var data map[string]any
	var guidance struct {
		Snippets   map[string]string   `json:"snippets"`
		Guidelines map[string][]string `json:"guidelines"`
	}
	for _, target := range []any{&data, &guidance} {
		if err := json.Unmarshal(piContractData, target); err != nil {
			panic("embedded Pi contract: " + err.Error())
		}
	}
	var snippets, rules []string
	has := func(names ...string) bool {
		return slices.ContainsFunc(selected, func(tool string) bool { return slices.Contains(names, tool) })
	}
	if has("bash") && !has("grep", "find", "ls") {
		rules = append(rules, "Use bash for file operations like ls, rg, find")
	}
	for _, tool := range selected {
		if snippet, ok := guidance.Snippets[tool]; ok {
			snippets = append(snippets, "- "+tool+": "+snippet)
		}
		for _, rule := range guidance.Guidelines[tool] {
			// The sandbox has no PI_* variables. Never offer access to host
			// credentials.
			if !strings.Contains(rule, "PI_*") && !slices.Contains(rules, rule) {
				rules = append(rules, rule)
			}
		}
	}
	rules = append(rules, "Be concise in your responses", "Show file paths clearly when working with files")
	listed := "(none)"
	if len(snippets) > 0 {
		listed = strings.Join(snippets, "\n")
	}
	sections := data["sections"].(map[string]any)
	sections["preamble"] = piPreamble
	sections["docs"] = piDocs
	sections["tools"] = "<tools>\n" + listed + "\n\nAdditional tools may be available.\n</tools>"
	sections["rules"] = "<rules>\n- " + strings.Join(rules, "\n- ") + "\n</rules>"
	sections["cwd"] = "<cwd>\n" + strings.ReplaceAll(cwd, `\`, "/") + "\n</cwd>"
	tools := data["tools"].([]any)
	tools[0].(map[string]any)["description"] = piReadDescription
	tools[1].(map[string]any)["description"] = piBashDescription
	var system []string
	for _, name := range []string{"preamble", "tools", "rules", "docs", "cwd"} {
		system = append(system, sections[name].(string))
	}
	data["system"] = strings.Join(system, "\n\n")
	data["selected_tools"] = append([]string{}, selected...)
	data["source_sha256"] = fmt.Sprintf("%x", sha256.Sum256(piContractData))
	return mustEncode(data)
}

// lines splits at each newline. A final newline adds no line.
func lines(text string) []string {
	if text == "" {
		return nil
	}
	return strings.Split(strings.TrimSuffix(text, "\n"), "\n")
}

// PiTruncate applies the line and byte limits. A head never holds a partial
// line, so it cannot grant the receipt of that line. A tail keeps the end of a
// line that is too long.
func PiTruncate(text string, tail bool) (string, bool) {
	all := lines(text)
	if len(all) <= PiMaxLines && len(text) <= PiMaxBytes {
		return text, false
	}
	if tail {
		slices.Reverse(all)
	}
	var output []string
	size := 0
	for _, line := range all {
		if len(output) == PiMaxLines {
			break
		}
		separator := min(len(output), 1)
		if size+separator+len(line) > PiMaxBytes {
			blank := !slices.ContainsFunc(output, func(l string) bool { return strings.TrimSpace(l) != "" })
			if tail && blank {
				start := max(len(line)-max(PiMaxBytes-size-separator, 0), 0)
				for start < len(line) && !utf8.RuneStart(line[start]) {
					start++
				}
				output = append(output, line[start:])
			}
			break
		}
		output = append(output, line)
		size += separator + len(line)
	}
	if tail {
		slices.Reverse(output)
	}
	return strings.Join(output, "\n"), true
}

// utf16Len is the length that Pi counts.
func utf16Len(text string) int {
	count := 0
	for _, r := range text {
		count += utf16.RuneLen(r)
	}
	return count
}

// EstimateTokens is the Pi estimate of one message. Each image counts as 4800
// characters.
func EstimateTokens(message models.Message) int {
	size := utf16Len(message.Text) + len(message.Images)*4800
	var data map[string]jsontext.Value
	var thinking string
	if json.Unmarshal(message.ProviderData, &data) == nil &&
		json.Unmarshal(data[models.SporeReasoningKey], &thinking) == nil {
		size += utf16Len(thinking)
	}
	for _, call := range message.ToolCalls {
		size += utf16Len(call.Name) + utf16Len(string(mustEncode(call.Arguments)))
	}
	return (size + 3) / 4
}

// ShouldCompact reports whether the messages leave less than the reserve.
func ShouldCompact(messages []models.Message, window, reserve int) bool {
	total := 0
	for _, message := range messages {
		total += EstimateTokens(message)
	}
	return total > max(window-reserve, 0)
}

// Compaction is a planned replacement of the messages before Cut.
type Compaction struct {
	Cut      int
	Requests []models.Request
	previous string
	split    bool
	files    string
}

// PiSummaryOutputLimit is the output limit of one summary request.
func PiSummaryOutputLimit(modelOutput, summaryTokens int, splitTurn bool) int {
	if splitTurn {
		summaryTokens = min(summaryTokens, PiSplitSummaryMax)
	}
	return max(min(modelOutput, summaryTokens), 1)
}

// WiderOutputCap doubles the cap, within the model output limit and the room
// that the prompt leaves in the window. It never makes the cap smaller.
func WiderOutputCap(request models.Request, model models.ModelInfo) uint {
	wider := request.MaxOutputTokens * 2
	if wider < request.MaxOutputTokens {
		wider = ^uint(0)
	}
	if model.OutputTokens != 0 {
		wider = min(wider, model.OutputTokens)
	}
	if model.ContextTokens == 0 {
		return wider
	}
	used := request.EstimatedTokens()
	room := uint(1)
	if model.ContextTokens > used {
		room = model.ContextTokens - used
	}
	return max(min(wider, room), request.MaxOutputTokens)
}

// SummaryRetry returns the one retry of an empty or truncated summary.
func SummaryRetry(provider models.Provider, request models.Request, reply models.Reply) (models.Provider, models.Request, bool) {
	cutOff := reply.Truncated || reply.StopReason == "length"
	if (strings.TrimSpace(reply.Text) != "" && !cutOff) || len(reply.ToolCalls) > 0 {
		return nil, request, false
	}
	if other := provider.WithoutReasoning(); other != nil {
		provider = other
	}
	if cutOff {
		request.MaxOutputTokens = WiderOutputCap(request, provider.Model())
	}
	return provider, request, true
}

func streamSummary(ctx context.Context, provider models.Provider, request models.Request, usage *[]models.Usage) (models.Reply, error) {
	events := make(chan models.Event, 128)
	drained := make(chan struct{})
	go func() {
		defer close(drained)
		for range events {
		}
	}()
	defer func() {
		close(events)
		<-drained
	}()
	reply, err := provider.Stream(ctx, request, events)
	if err == nil {
		*usage = append(*usage, reply.Usage)
	}
	return reply, err
}

// SummaryReply runs one summary request with its one retry. It adds the usage
// of each completed request to usage.
func SummaryReply(ctx context.Context, provider models.Provider, request models.Request, usage *[]models.Usage) (models.Reply, error) {
	reply, err := streamSummary(ctx, provider, request, usage)
	if err != nil {
		return reply, err
	}
	if retry, retried, ok := SummaryRetry(provider, request, reply); ok {
		if reply, err = streamSummary(ctx, retry, retried, usage); err != nil {
			return reply, err
		}
	}
	return reply, ValidateSummary(reply)
}

// ValidateSummary rejects a reply that cannot replace context.
func ValidateSummary(reply models.Reply) error {
	if reply.Truncated || reply.StopReason == "length" || len(reply.ToolCalls) > 0 || strings.TrimSpace(reply.Text) == "" {
		return &models.Error{Kind: models.Invalid, Message: "Spore compaction requires a complete nonempty text summary without tools."}
	}
	return nil
}

// PrepareCompaction cuts at a user or assistant message, so that no tool result
// loses its call. It keeps about keep tokens. It returns nil when there is
// nothing to replace.
func PrepareCompaction(messages []models.Message, keep, modelOutput, summaryTokens int) *Compaction {
	var points []int
	for i, message := range messages {
		if message.Role != "tool" {
			points = append(points, i)
		}
	}
	if len(points) == 0 {
		return nil
	}
	cut, tokens := points[0], 0
	for i := len(messages) - 1; i >= 0; i-- {
		count := EstimateTokens(messages[i])
		if count == 0 {
			continue
		}
		if tokens += count; tokens >= keep {
			if at, _ := slices.BinarySearch(points, i); at < len(points) {
				cut = points[at]
			} else {
				cut = points[len(points)-1]
			}
			break
		}
	}
	if cut == 0 {
		return nil
	}
	return buildCompaction(messages, cut, modelOutput, summaryTokens)
}

// PrepareManualCompaction keeps the latest interaction, also when it fits in
// the budget. It needs an older completed interaction.
func PrepareManualCompaction(messages []models.Message, modelOutput, summaryTokens int) *Compaction {
	cut := len(messages) - 1
	for cut >= 0 && messages[cut].Role != "user" {
		cut--
	}
	if cut <= 0 {
		return nil
	}
	for i, message := range messages[:cut] {
		if _, summary := summaryText(message.Text); message.Role != "user" && (i != 0 || !summary) {
			return buildCompaction(messages, cut, modelOutput, summaryTokens)
		}
	}
	return nil
}

// PrepareManualWithBudget uses the ordinary cut points for a view above the
// budget, and the forced manual cut for a view that fits.
func PrepareManualWithBudget(messages []models.Message, keep, modelOutput, summaryTokens int) *Compaction {
	if plan := PrepareCompaction(messages, keep, modelOutput, summaryTokens); plan != nil {
		return plan
	}
	return PrepareManualCompaction(messages, modelOutput, summaryTokens)
}

func buildCompaction(messages []models.Message, cut, modelOutput, summaryTokens int) *Compaction {
	turn := -1
	if messages[cut].Role == "assistant" {
		turn = cut - 1
		for turn >= 0 && messages[turn].Role != "user" {
			turn--
		}
	}
	plan := &Compaction{Cut: cut, split: turn >= 0}
	output := PiSummaryOutputLimit(modelOutput, summaryTokens, plan.split)
	historyEnd := cut
	if plan.split {
		historyEnd = turn
	}
	if len(messages) > 0 {
		plan.previous, _ = summaryText(messages[0].Text)
	}
	start := 0
	if plan.previous != "" {
		start = 1
	}
	if historyEnd > start {
		text := "<conversation>\n" + serialize(messages[start:historyEnd]) + "\n</conversation>\n\n"
		if plan.previous == "" {
			text += pi.SummaryPrompt
		} else {
			text += "<previous-summary>\n" + plan.previous + "\n</previous-summary>\n\nThe messages above are NEW conversation messages to incorporate into the existing summary provided in <previous-summary> tags.\n\n" + pi.SummaryUpdate
		}
		plan.Requests = append(plan.Requests, summaryRequest(text, output))
	}
	if plan.split {
		text := "# Conversation\n" + serialize(messages[turn:cut]) + "\n\n# Instructions\n" + pi.TurnSummary
		plan.Requests = append(plan.Requests, summaryRequest(text, output))
	}
	if len(plan.Requests) == 0 {
		return nil
	}
	plan.files = fileLists(messages[:cut], plan.previous)
	return plan
}

// Finish builds the new view from one summary for each request.
func (c *Compaction) Finish(messages []models.Message, summaries []string) []models.Message {
	summary := summaries[0]
	if c.split {
		history := c.previous
		if len(summaries) > 1 {
			history = summaries[0]
		} else if history == "" {
			history = "No prior history."
		}
		summary = history + "\n\n---\n\n**Turn Context (split turn):**\n\n" + summaries[len(summaries)-1]
	}
	view := []models.Message{models.UserMessage(summaryOpen + summary + c.files + summaryClose)}
	return append(view, messages[c.Cut:]...)
}

const (
	summaryOpen  = "The conversation history before this point was compacted into the following summary:\n\n<summary>\n"
	summaryClose = "\n</summary>"
)

func summaryText(text string) (string, bool) {
	rest, ok := strings.CutPrefix(text, summaryOpen)
	if !ok {
		return "", false
	}
	return strings.CutSuffix(rest, summaryClose)
}

func summaryRequest(text string, output int) models.Request {
	return models.Request{
		System:          pi.SummarySystem,
		Messages:        []models.Message{models.UserMessage(text)},
		Tools:           []models.ToolDefinition{},
		MaxOutputTokens: uint(output),
	}
}

// fileLists carries the file names also when a summary omits them.
func fileLists(messages []models.Message, previous string) string {
	read, modified := map[string]bool{}, map[string]bool{}
	for _, message := range messages {
		for _, call := range message.ToolCalls {
			var arguments map[string]jsontext.Value
			var path string
			if json.Unmarshal(call.Arguments, &arguments) != nil || arguments["path"].Kind() != '"' ||
				json.Unmarshal(arguments["path"], &path) != nil {
				continue
			}
			switch call.Name {
			case "read":
				read[path] = true
			case "write", "edit":
				modified[path] = true
			}
		}
	}
	carry := func(tag string, paths map[string]bool) {
		_, rest, ok := strings.Cut(previous, "<"+tag+">\n")
		if !ok {
			return
		}
		if listed, _, ok := strings.Cut(rest, "\n</"+tag+">"); ok {
			// A carriage return is part of the line end only before a newline.
			all := lines(listed)
			for i, line := range all {
				if i < len(all)-1 || strings.HasSuffix(listed, "\n") {
					line = strings.TrimSuffix(line, "\r")
				}
				paths[line] = true
			}
		}
	}
	carry("read-files", read)
	carry("modified-files", modified)
	for path := range modified {
		delete(read, path)
	}
	files := ""
	for _, list := range []struct {
		tag   string
		paths map[string]bool
	}{{"read-files", read}, {"modified-files", modified}} {
		if len(list.paths) > 0 {
			files += "\n\n<" + list.tag + ">\n" + strings.Join(slices.Sorted(maps.Keys(list.paths)), "\n") + "\n</" + list.tag + ">"
		}
	}
	return files
}

// serialize writes messages as the transcript that a summary request holds. It
// omits private reasoning.
func serialize(messages []models.Message) string {
	var parts []string
	for _, message := range messages {
		if text := message.Text; text != "" {
			role := "User"
			switch message.Role {
			case "assistant":
				role = "Assistant"
			case "tool":
				role = "Tool result"
			}
			if total := utf16Len(text); message.Role == "tool" && total > 2000 {
				count := 0
				end := strings.IndexFunc(text, func(r rune) bool {
					count += utf16.RuneLen(r)
					return count > 2000
				})
				text = fmt.Sprintf("%s\n\n[... %d more characters truncated]", text[:end], total-2000)
			}
			parts = append(parts, "["+role+"]: "+text)
		}
		if len(message.ToolCalls) == 0 {
			continue
		}
		calls := make([]string, len(message.ToolCalls))
		for i, call := range message.ToolCalls {
			var arguments map[string]jsontext.Value
			var list []string
			if json.Unmarshal(call.Arguments, &arguments) == nil {
				for _, name := range slices.Sorted(maps.Keys(arguments)) {
					list = append(list, name+"="+string(mustEncode(arguments[name])))
				}
			}
			calls[i] = call.Name + "(" + strings.Join(list, ", ") + ")"
		}
		parts = append(parts, "[Assistant tool calls]: "+strings.Join(calls, "; "))
	}
	return strings.Join(parts, "\n\n")
}
