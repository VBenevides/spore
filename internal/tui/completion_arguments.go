package tui

import (
	"encoding/json/jsontext"
	"strings"
	"unicode"

	"github.com/VBenevides/spore/internal/protocol"
)

var builtinGoals = []string{
	"solve",
	"quality",
	"security-analysis",
	"performance-analysis",
	"architecture-analysis",
	"full-analysis",
	"document",
}

func argumentContext(query string) (CommandKind, []string, string, bool) {
	words := strings.Fields(query)
	if len(words) == 0 {
		return 0, nil, "", false
	}
	first := words[0]
	command := first
	if strings.HasPrefix(first, "//") {
		command = "/" + first[2:]
	}
	spec := CommandSpecFor(command)
	if spec == nil {
		return 0, nil, "", false
	}
	words = words[1:]
	leaf := ""
	if len(query) > 0 {
		last, _ := lastRune(query)
		if unicode.IsSpace(last) {
			leaf = ""
		} else {
			if len(words) == 0 {
				return 0, nil, "", false
			}
			leaf = words[len(words)-1]
			words = words[:len(words)-1]
		}
	} else {
		return 0, nil, "", false
	}
	return spec.Kind, words, leaf, true
}

func lastRune(text string) (rune, bool) {
	var last rune
	found := false
	for _, character := range text {
		last = character
		found = true
	}
	return last, found
}

func limitedArgumentSlot(kind CommandKind, words []string) bool {
	switch kind {
	case CommandKindGoal:
		return len(words) == 0 || len(words) == 1 && (words[0] == "select" || words[0] == "update" || words[0] == "delete")
	case CommandKindApiProxy:
		return len(words) == 0 || len(words) > 0 && words[0] == "set"
	case CommandKindMode, CommandKindApprovalPolicy, CommandKindDelegate, CommandKindAdhd,
		CommandKindStorage, CommandKindSession, CommandKindThinking, CommandKindSendQueue,
		CommandKindSendSteer:
		return len(words) == 0
	}
	return false
}

func argumentToken(chars []rune, cursor int) *completionToken {
	prefix := chars[:cursor]
	start := 0
	for index := len(prefix) - 2; index >= 0; index-- {
		if prefix[index] == '/' && index+1 < len(prefix) && prefix[index+1] == '/' &&
			(index == 0 || unicode.IsSpace(prefix[index-1])) {
			start = index
			break
		}
	}
	query := strings.TrimLeftFunc(string(prefix[start:]), unicode.IsSpace)
	kind, words, leaf, ok := argumentContext(query)
	if !ok || !limitedArgumentSlot(kind, words) {
		return nil
	}
	legacy := cursor - len([]rune(leaf))
	if legacy < 0 {
		legacy = 0
	}
	return &completionToken{Start: legacy, Trigger: TriggerArgument, Query: query}
}

func validGoalName(name string) bool {
	if name == "" || len(name) > 64 {
		return false
	}
	for index := 0; index < len(name); index++ {
		character := name[index]
		if (character < 'a' || character > 'z') && (character < 'A' || character > 'Z') &&
			(character < '0' || character > '9') && character != '-' && character != '_' {
			return false
		}
	}
	return true
}

func goalArgumentNames(action string, goals []jsontext.Value, values *[]string) {
	selectAction := action == "select"
	if selectAction && len(goals) == 0 {
		*values = append(*values, builtinGoals...)
	}
	for _, goal := range goals {
		object, ok := snapshotObject(goal)
		if !ok {
			continue
		}
		builtin, _ := snapshotBool(object["builtin"])
		if !selectAction && builtin {
			continue
		}
		name, ok := snapshotString(object["name"])
		if ok && validGoalName(name) {
			*values = append(*values, name)
		}
	}
}

func effortArgumentNames(efforts []jsontext.Value, values *[]string) {
	if efforts == nil {
		return
	}
	for _, effort := range efforts {
		if name, ok := snapshotString(effort); ok {
			*values = append(*values, name)
		}
	}
	for _, value := range *values {
		if value == "none" {
			*values = append(*values, "off")
			return
		}
	}
}

func apiProxyArgumentValues(words []string, leaf string, values *[]string) {
	if strings.HasPrefix(leaf, "reasoning_level=") || strings.HasPrefix(leaf, "reasoning-level=") {
		key := "reasoning_level"
		if before, _, ok := strings.Cut(leaf, "="); ok {
			key = before
		}
		for _, value := range protocol.ReasoningChoices {
			*values = append(*values, key+"="+value)
		}
		return
	}
	if strings.HasPrefix(leaf, "compatibility=") {
		for _, value := range protocol.CompatibilityChoices {
			*values = append(*values, "compatibility="+value)
		}
		return
	}
	for _, fullKey := range protocol.ProxyKeys {
		key := strings.TrimPrefix(fullKey, "api_proxy.") + "="
		used := false
		for _, word := range words[1:] {
			if strings.HasPrefix(word, key) {
				used = true
				break
			}
		}
		if !used {
			*values = append(*values, key)
		}
	}
}

func argumentItems(query string, goals, efforts []jsontext.Value) []CompletionItem {
	kind, words, leaf, ok := argumentContext(query)
	if !ok {
		return nil
	}
	var staticValues []string
	switch {
	case kind == CommandKindGoal && len(words) == 0:
		staticValues = []string{"set", "select", "save", "update", "delete", "list", "status", "pause", "resume", "clear"}
	case kind == CommandKindMode && len(words) == 0:
		staticValues = []string{"plan", "exec"}
	case kind == CommandKindApprovalPolicy && len(words) == 0:
		staticValues = []string{"status", "off", "lax", "strict", "profile"}
	case (kind == CommandKindDelegate || kind == CommandKindAdhd) && len(words) == 0:
		staticValues = []string{"on", "off", "status"}
	case kind == CommandKindStorage && len(words) == 0:
		staticValues = []string{"clean"}
	case kind == CommandKindSession && len(words) == 0:
		staticValues = []string{"delete", "trash"}
	case (kind == CommandKindSendQueue || kind == CommandKindSendSteer) && len(words) == 0:
		staticValues = []string{"always"}
	case kind == CommandKindThinking && len(words) == 0:
		staticValues = []string{"default"}
	case kind == CommandKindApiProxy && len(words) == 0:
		staticValues = []string{"configure", "set", "status", "log", "enable", "disable"}
	}
	values := append([]string(nil), staticValues...)
	switch {
	case kind == CommandKindGoal && len(words) == 1 &&
		(words[0] == "select" || words[0] == "update" || words[0] == "delete"):
		goalArgumentNames(words[0], goals, &values)
	case kind == CommandKindThinking && len(words) == 0:
		effortArgumentNames(efforts, &values)
	case kind == CommandKindApiProxy && len(words) > 0 && words[0] == "set":
		apiProxyArgumentValues(words, leaf, &values)
	}
	lower := strings.ToLower(leaf)
	items := make([]CompletionItem, 0, len(values))
	for _, value := range values {
		if !strings.HasPrefix(strings.ToLower(value), lower) {
			continue
		}
		items = append(items, CompletionItem{
			Label:  value,
			Insert: value,
			Kind:   CompletionKindArgument,
		})
	}
	return items
}
