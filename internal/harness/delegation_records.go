package harness

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"math"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxListSessions  = 128
	maxListAgents    = 1024
	maxRecordBytes   = 4 * 1024 * 1024
	maxJournalBytes  = 256 * 1024
	maxDetailMessage = 100
	maxMessageBytes  = 8 * 1024
	maxTranscript    = 128 * 1024
	maxToolBytes     = 256
	maxToolCalls     = 32
)

func invalidDelegation(message string) error { return errors.New(message) }

func knownStatus(status string) bool {
	return status == "running" || status == "completed" || status == "failed" || status == "cancelled"
}

func ownerOnly(info os.FileInfo) bool {
	stat, ok := info.Sys().(*syscall.Stat_t)
	return ok && info.Mode().Perm()&0o077 == 0 && int(stat.Uid) == os.Geteuid()
}

func privateDirectoryOK(path string) bool {
	info, err := os.Lstat(path)
	return err == nil && info.IsDir() && info.Mode()&os.ModeSymlink == 0 && ownerOnly(info)
}

func canonicalChild(path, directory string) bool {
	canonical, err := filepath.EvalSymlinks(path)
	if err != nil {
		return false
	}
	resolved, err := filepath.EvalSymlinks(directory)
	if err != nil {
		return false
	}
	return filepath.Base(path) != "." && canonical == filepath.Join(resolved, filepath.Base(path))
}

func privateFile(path string) (*os.File, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() || !ownerOnly(info) {
		cleanup.Close(file)
		return nil, invalidDelegation("delegation evidence must be a private regular file")
	}
	return file, nil
}

func readBounded(file *os.File, limit int64) ([]byte, error) {
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if info.Size() > limit {
		return nil, invalidDelegation("delegation evidence exceeds its size limit")
	}
	data, err := io.ReadAll(io.LimitReader(file, limit+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) > limit {
		return nil, invalidDelegation("delegation evidence exceeds its size limit")
	}
	return data, nil
}

func redactPaths(text string) string {
	delimiter := func(character rune) bool {
		return unicode.IsSpace(character) || strings.ContainsRune(")]}>\"'`,;|", character)
	}
	boundary := func(previous rune, present bool) bool {
		return !present || unicode.IsSpace(previous) || strings.ContainsRune("([{<\"'`=,;|", previous)
	}
	skip := func(chars []rune, index int) int {
		for index < len(chars) && !delimiter(chars[index]) {
			index++
		}
		return index
	}
	chars := []rune(text)
	var output strings.Builder
	for index := 0; index < len(chars); {
		character := chars[index]
		var previous rune
		present := index > 0
		if present {
			previous = chars[index-1]
		}
		start := boundary(previous, present)
		if start && character == '/' {
			output.WriteString("[path]")
			index = skip(chars, index+1)
			continue
		}
		if start && character == '~' && index+1 < len(chars) && chars[index+1] == '/' {
			output.WriteString("[path]")
			index = skip(chars, index+2)
			continue
		}
		if start && character < 128 && (character >= 'a' && character <= 'z' || character >= 'A' && character <= 'Z') &&
			index+1 < len(chars) && chars[index+1] == ':' &&
			index+2 < len(chars) && (chars[index+2] == '/' || chars[index+2] == '\\') {
			output.WriteString("[path]")
			index = skip(chars, index+3)
			continue
		}
		output.WriteRune(character)
		index++
	}
	return output.String()
}

func replaceControl(text string) string {
	return strings.Map(func(character rune) rune {
		if unicode.IsControl(character) {
			return ' '
		}
		return character
	}, text)
}

func displayText(text string, limit int) string {
	redacted := redactPaths(replaceControl(text))
	bounded, _ := takeRunes(strings.TrimSpace(redacted), limit)
	return bounded
}

func displayBytes(text string, limit int) string {
	shown := displayText(text, math.MaxInt)
	var out strings.Builder
	for _, character := range shown {
		if out.Len()+utf8.RuneLen(character) > limit {
			break
		}
		out.WriteRune(character)
	}
	return out.String()
}

func delegationSummary(session string, event *DelegationEvent) protocol.AgentSummary {
	output := strings.TrimSpace(redactPaths(replaceControl(event.Output)))
	bounded, cut := takeRunes(output, maxSummaryChars)
	var summaryError *string
	if event.Error != nil {
		if shown := displayText(*event.Error, maxSummaryChars); shown != "" {
			summaryError = &shown
		}
	}
	return protocol.AgentSummary{
		SessionID: session, ID: event.ID, Task: displayText(event.Task, maxDelegatedTask),
		Status: event.Status, StartedAt: event.Started, FinishedAt: event.Finished,
		Output: bounded, OutputTruncated: event.OutputTruncated || cut, Error: summaryError,
	}
}

func delegationAgentRecord(path, session string) *protocol.AgentSummary {
	if filepath.Ext(path) != ".json" {
		return nil
	}
	id := strings.TrimSuffix(filepath.Base(path), ".json")
	if !validComponent(id, 80) {
		return nil
	}
	file, err := privateFile(path)
	if err != nil {
		return nil
	}
	data, err := readBounded(file, maxRecordBytes)
	cleanup.Close(file)
	if err != nil {
		return nil
	}
	event, ok := decodeDelegationEvent(data)
	if !ok || event.ID != id || !validComponent(event.ID, 80) || !knownStatus(event.Status) {
		return nil
	}
	summary := delegationSummary(session, &event)
	return &summary
}

func delegationSessionAgents(directory, session string) []protocol.AgentSummary {
	entries, err := os.ReadDir(directory)
	if err != nil {
		return nil
	}
	if len(entries) > maxListAgents {
		entries = entries[:maxListAgents]
	}
	var out []protocol.AgentSummary
	for _, entry := range entries {
		if !entry.Type().IsRegular() {
			continue
		}
		if summary := delegationAgentRecord(filepath.Join(directory, entry.Name()), session); summary != nil {
			out = append(out, *summary)
		}
	}
	return out
}

func delegationSessionDirectories(root string) []string {
	if !privateDirectoryOK(root) {
		return nil
	}
	entries, err := os.ReadDir(root)
	if err != nil {
		return nil
	}
	type sessionEntry struct {
		name     string
		modified time.Time
	}
	var sessions []sessionEntry
	for _, entry := range entries {
		if len(sessions) >= maxListSessions*8 {
			break
		}
		if !entry.IsDir() || !validComponent(entry.Name(), 80) {
			continue
		}
		path := filepath.Join(root, entry.Name())
		if !privateDirectoryOK(path) {
			continue
		}
		modified := time.Unix(0, 0)
		if info, err := entry.Info(); err == nil {
			modified = info.ModTime()
		}
		sessions = append(sessions, sessionEntry{entry.Name(), modified})
	}
	sort.Slice(sessions, func(i, j int) bool {
		if !sessions[i].modified.Equal(sessions[j].modified) {
			return sessions[i].modified.After(sessions[j].modified)
		}
		return sessions[i].name < sessions[j].name
	})
	if len(sessions) > maxListSessions {
		sessions = sessions[:maxListSessions]
	}
	out := make([]string, len(sessions))
	for i, session := range sessions {
		out[i] = session.name
	}
	return out
}

// ListDelegation reads saved delegated-agent summaries without taking a writer
// lock. Individual invalid, public, symlinked, oversized or malformed records
// are skipped rather than hiding valid agents.
func ListDelegation(stateDir string, session *string) ([]protocol.AgentSummary, error) {
	if session != nil && !validComponent(*session, 80) {
		return nil, invalidDelegation("invalid delegation session identity")
	}
	root := filepath.Join(stateDir, "delegation")
	agents := []protocol.AgentSummary{}
	if session != nil {
		directory := filepath.Join(root, *session)
		if privateDirectoryOK(directory) {
			agents = delegationSessionAgents(directory, *session)
		}
	} else {
		for _, name := range delegationSessionDirectories(root) {
			agents = append(agents, delegationSessionAgents(filepath.Join(root, name), name)...)
		}
	}
	sort.SliceStable(agents, func(i, j int) bool {
		if agents[i].StartedAt != agents[j].StartedAt {
			return agents[i].StartedAt > agents[j].StartedAt
		}
		if agents[i].ID != agents[j].ID {
			return agents[i].ID < agents[j].ID
		}
		return agents[i].SessionID < agents[j].SessionID
	})
	if len(agents) > maxListAgents {
		agents = agents[:maxListAgents]
	}
	return agents, nil
}

func messageField(message map[string]any, name string) (string, bool) {
	value, ok := message[name].(string)
	return value, ok
}

func toolNames(message map[string]any) *string {
	raw, ok := message["tool_calls"].([]any)
	if !ok {
		return nil
	}
	var names []string
	for i, item := range raw {
		if i >= maxToolCalls {
			break
		}
		name := ""
		switch call := item.(type) {
		case map[string]any:
			if text, ok := call["name"].(string); ok {
				name = text
			}
		case string:
			name = call
		case nil:
		default:
			continue
		}
		if shown := displayBytes(name, maxToolBytes); shown != "" {
			names = append(names, shown)
		}
	}
	if len(names) == 0 {
		return nil
	}
	joined := displayBytes(strings.Join(names, ", "), maxToolBytes)
	return &joined
}

func journalMessage(entry map[string]any) *protocol.AgentMessage {
	kind, _ := entry["type"].(string)
	var message map[string]any
	switch kind {
	case "message":
		message, _ = entry["message"].(map[string]any)
		if message == nil {
			message = entry
		}
	case "tool_intent":
		name, _ := entry["name"].(string)
		tool := displayBytes(name, maxToolBytes)
		if tool == "" {
			return nil
		}
		return &protocol.AgentMessage{Role: "tool", Text: "", Tool: &tool}
	case "tool_outcome":
		message, _ = entry["message"].(map[string]any)
		if message == nil {
			message = entry
		}
		text, ok := message["text"].(string)
		if !ok {
			text, _ = entry["text"].(string)
		}
		result := &protocol.AgentMessage{Role: "tool", Text: displayBytes(text, maxMessageBytes)}
		if name, ok := entry["name"].(string); ok {
			if shown := displayBytes(name, maxToolBytes); shown != "" {
				result.Tool = &shown
			}
		}
		if isError, ok := message["is_error"].(bool); ok {
			result.IsError = isError
		} else if isError, ok := entry["is_error"].(bool); ok {
			result.IsError = isError
		}
		return result
	default:
		return nil
	}
	roleRaw, _ := messageField(message, "role")
	role := displayText(roleRaw, 64)
	if role == "" {
		return nil
	}
	text, _ := messageField(message, "text")
	isError, _ := message["is_error"].(bool)
	return &protocol.AgentMessage{
		Role: role, Text: displayBytes(text, maxMessageBytes),
		Tool: toolNames(message), IsError: isError,
	}
}

func journalMessages(file *os.File) ([]protocol.AgentMessage, error) {
	data, err := io.ReadAll(io.LimitReader(file, maxJournalBytes))
	if err != nil {
		return nil, err
	}
	messages := []protocol.AgentMessage{}
	total := 0
	for line := range bytes.Lines(data) {
		line = bytes.TrimFunc(line, func(r rune) bool { return r < 128 && unicode.IsSpace(r) })
		if len(line) == 0 {
			continue
		}
		var record map[string]jsontext.Value
		if json.Unmarshal(line, &record) != nil || record == nil {
			continue
		}
		var decoded map[string]any
		if json.Unmarshal(line, &decoded) != nil {
			continue
		}
		entry := decoded
		if inner, ok := decoded["entry"].(map[string]any); ok {
			entry = inner
		}
		message := journalMessage(entry)
		if message == nil {
			continue
		}
		if len(messages) >= maxDetailMessage {
			break
		}
		size := len(message.Text)
		if total+size > maxTranscript {
			break
		}
		total += size
		messages = append(messages, *message)
	}
	return messages, nil
}

// DelegationDetail reads one child's durable summary and activity transcript.
// A missing journal is an empty transcript; unsafe evidence fails closed.
func DelegationDetail(stateDir, session, id string) (protocol.AgentSummary, []protocol.AgentMessage, error) {
	if !validComponent(session, 80) || !validComponent(id, 80) {
		return protocol.AgentSummary{}, nil, invalidDelegation("invalid delegated agent identity")
	}
	root := filepath.Join(stateDir, "delegation")
	directory := filepath.Join(root, session)
	if !privateDirectoryOK(root) || !privateDirectoryOK(directory) {
		return protocol.AgentSummary{}, nil, invalidDelegation("delegation evidence must be stored in owner-only directories")
	}
	evidence := filepath.Join(directory, id+".json")
	if !canonicalChild(evidence, directory) {
		return protocol.AgentSummary{}, nil, invalidDelegation("delegation evidence must be a canonical private regular file")
	}
	file, err := privateFile(evidence)
	if err != nil {
		return protocol.AgentSummary{}, nil, err
	}
	data, err := readBounded(file, maxRecordBytes)
	cleanup.Close(file)
	if err != nil {
		return protocol.AgentSummary{}, nil, err
	}
	event, ok := decodeDelegationEvent(data)
	if !ok {
		return protocol.AgentSummary{}, nil, invalidDelegation("invalid delegation evidence; contents were not logged")
	}
	if event.ID != id || !knownStatus(event.Status) {
		return protocol.AgentSummary{}, nil, invalidDelegation("invalid delegation evidence identity or status")
	}
	journal := filepath.Join(directory, id+".jsonl")
	messages := []protocol.AgentMessage{}
	if _, err := os.Lstat(journal); err == nil {
		if !canonicalChild(journal, directory) {
			return protocol.AgentSummary{}, nil, invalidDelegation("delegation journal must be a canonical private regular file")
		}
		journalFile, err := privateFile(journal)
		if err != nil {
			return protocol.AgentSummary{}, nil, err
		}
		messages, err = journalMessages(journalFile)
		cleanup.Close(journalFile)
		if err != nil {
			return protocol.AgentSummary{}, nil, err
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return protocol.AgentSummary{}, nil, err
	}
	return delegationSummary(session, &event), messages, nil
}

type metadataStamp struct {
	ino                                    uint64
	length, mtime, mtimeNS, ctime, ctimeNS int64
	mode                                   uint32
}

type stampEntry struct {
	path  string
	stamp *metadataStamp
}

// DelegationStamp is a metadata-only change stamp for delegated-agent records.
// Computing it never opens a record file.
type DelegationStamp struct{ entries []stampEntry }

// Equal reports whether two stamps describe the same metadata.
func (s DelegationStamp) Equal(other DelegationStamp) bool {
	if len(s.entries) != len(other.entries) {
		return false
	}
	for i := range s.entries {
		a, b := s.entries[i], other.entries[i]
		if a.path != b.path || (a.stamp == nil) != (b.stamp == nil) {
			return false
		}
		if a.stamp != nil && *a.stamp != *b.stamp {
			return false
		}
	}
	return true
}

func metadataOf(info os.FileInfo) *metadataStamp {
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return nil
	}
	return &metadataStamp{
		ino: stat.Ino, length: stat.Size,
		mtime: stat.Mtim.Sec, mtimeNS: stat.Mtim.Nsec,
		ctime: stat.Ctim.Sec, ctimeNS: stat.Ctim.Nsec,
		mode: uint32(stat.Mode),
	}
}

func collectStamp(path, relative string, depth, maxDepth, limit int, entries *[]stampEntry) {
	var stamp *metadataStamp
	info, err := os.Lstat(path)
	if err == nil {
		stamp = metadataOf(info)
	}
	*entries = append(*entries, stampEntry{relative, stamp})
	if depth >= maxDepth || err != nil || !info.IsDir() {
		return
	}
	descriptor, err := os.Open(path)
	if err != nil {
		return
	}
	names, _ := descriptor.Readdirnames(-1)
	cleanup.Close(descriptor)
	slices.Sort(names)
	if len(names) > limit {
		names = names[:limit]
	}
	for _, name := range names {
		collectStamp(filepath.Join(path, name), filepath.Join(relative, name), depth+1, maxDepth, limit, entries)
	}
}

// DelegationListStamp computes a change stamp for the same root and session
// that ListDelegation reads.
func DelegationListStamp(stateDir string, session *string) (DelegationStamp, error) {
	if session != nil && !validComponent(*session, 80) {
		return DelegationStamp{}, invalidDelegation("invalid delegation session identity")
	}
	root := filepath.Join(stateDir, "delegation")
	var entries []stampEntry
	if session != nil {
		collectStamp(filepath.Join(root, *session), "", 0, 1, maxListAgents, &entries)
	} else {
		collectStamp(root, "", 0, 2, maxListSessions*8, &entries)
	}
	return DelegationStamp{entries}, nil
}
