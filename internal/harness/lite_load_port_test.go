package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"reflect"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

func addRecord(t *testing.T, session *Session, record any) int {
	t.Helper()
	must(t, session.Append(mustJSON(record)))
	return session.RecordCount()
}

func addMessage(t *testing.T, session *Session, message models.Message) int {
	t.Helper()
	return addRecord(t, session, map[string]any{"type": "message", "message": message})
}

func addTiming(t *testing.T, session *Session, prompt int) {
	t.Helper()
	addRecord(t, session, map[string]any{"type": "interaction_timing", "prompt_id": prompt, "elapsed_ms": 7, "status": "completed"})
}

// pagedJournal has timing, usage, and reasoning records before a checkpoint.
func pagedJournal(t *testing.T, state, id string) string {
	t.Helper()
	session, path := newTestSession(t, state, id, "/work")
	defer testutil.Close(t, session)
	users := []models.Message{}
	for index := range 40 {
		user := models.UserMessage(fmt.Sprintf("question %d", index))
		users = append(users, user)
		prompt := addMessage(t, session, user)
		call := fmt.Sprintf("call%d", index)
		request := models.AssistantText("thinking")
		request.ToolCalls = []models.ToolCall{{ID: call, Name: "bash", Arguments: jsontext.Value(`{"command":"true"}`)}}
		addMessage(t, session, request)
		addRecord(t, session, map[string]any{"type": "tool_intent", "id": call, "name": "bash"})
		addRecord(t, session, map[string]any{"type": "tool_outcome", "id": call, "message": models.ToolMessage(call, strings.Repeat("o", 40_000), false)})
		addRecord(t, session, map[string]any{"type": "reasoning", "purpose": "summary", "text": strings.Repeat("r", 10_000)})
		addMessage(t, session, models.AssistantText("answer"))
		addRecord(t, session, map[string]any{"type": "usage", "usage": models.Usage{InputTokens: 10, OutputTokens: 5, CacheReadTokens: 2, CacheWriteTokens: 1}})
		addTiming(t, session, prompt)
	}
	addMessage(t, session, models.AssistantText("pre-boundary note"))
	history, err := session.History()
	must(t, err)
	next := append([]models.Message{models.AssistantText("Summary")}, users...)
	next = append(next, history[len(history)-1])
	transition, err := agent.CheckpointTransition(session.Records(), history, next)
	if err != nil || transition == nil {
		t.Fatal("no checkpoint", err)
	}
	addRecord(t, session, map[string]any{"type": "context_checkpoint", "through": transition.Through, "active_from": transition.ActiveFrom, "summary": transition.Summary, "preserved_users": transition.PreservedUsers})
	addMessage(t, session, models.UserMessage("live question"))
	addMessage(t, session, models.AssistantText("live answer"))
	return path
}

func TestStubbedLoadGivesTheDerivedAnswersOfAFullLoad(t *testing.T) {
	state := t.TempDir()
	path := pagedJournal(t, state, "Derived1")
	lite := openStubbed(t, path)
	records, archive := slices.Clone(lite.Records()), lite.Archive()
	end, err := ArchivedEndWithArchive(records, archive)
	must(t, err)
	indexed := IndexPagesWithArchive(records, archive)
	must(t, ValidateMetadataWithArchive(records, archive))

	// A live reader sees the same stubs and a working reader.
	liveRecords, liveArchive, err := ReadLiveLite(state, "Derived1")
	must(t, err)
	if liveArchive == nil || !slices.ContainsFunc(liveRecords[:liveArchive.Archived()], recordIsStub) {
		t.Fatal("no live stubs")
	}
	originals, err := liveArchive.Read(0, liveArchive.Archived())
	must(t, err)

	// A projection record keeps the cached history of the archive valid.
	before, err := lite.History()
	must(t, err)
	addRecord(t, lite, map[string]any{"type": "pi_session", "identity": map[string]any{"model": "fixture"},
		"history_count": 0, "history_sha256": "00", "data": map[string]any{"entries": []any{}}})
	after, err := lite.History()
	must(t, err)
	must(t, lite.Close())

	full := openFull(t, path)
	all := full.Records()[:len(records)]
	want, err := full.History()
	must(t, err)
	wantEnd, err := ArchivedEnd(all)
	must(t, err)
	if !reflect.DeepEqual(before, after) || !reflect.DeepEqual(after, want) || end != wantEnd ||
		!reflect.DeepEqual(indexed, IndexPages(all)) || !reflect.DeepEqual(PageBounds(records), PageBounds(all)) ||
		!reflect.DeepEqual(records[end:], all[end:]) || !reflect.DeepEqual(liveRecords[liveArchive.Archived():], all[liveArchive.Archived():]) ||
		!reflect.DeepEqual(originals, all[:liveArchive.Archived()]) || len(indexed) < 40 {
		t.Fatal("derived answers differ", end, wantEnd, len(indexed))
	}
	for _, page := range indexed {
		elapsed, found, err := ElapsedMS(records, page.PromptID)
		must(t, err)
		fullElapsed, fullFound, err := ElapsedMS(all, page.PromptID)
		must(t, err)
		tokens, err := TurnTokens(records, page.PromptID)
		must(t, err)
		fullTokens, err := TurnTokens(all, page.PromptID)
		must(t, err)
		if elapsed != fullElapsed || found != fullFound || !reflect.DeepEqual(tokens, fullTokens) {
			t.Fatal("page", page.PromptID)
		}
	}
}

func fullLoad(t *testing.T, session *Session) {
	t.Helper()
	if session.Archive() != nil || slices.ContainsFunc(session.Records(), recordIsStub) {
		t.Fatal("expected a full load")
	}
}

func TestLiteLoadUsesTheFullPathWhenItMust(t *testing.T) {
	state := t.TempDir()
	open := func(path string) *Session {
		t.Helper()
		session, err := OpenSessionActive(path)
		must(t, err)
		t.Cleanup(func() { testutil.Close(t, session) })
		return session
	}
	// A small journal.
	fullLoad(t, open(cleanupJournal(t, state, "Small001", 4, 64)))

	// A large journal without a checkpoint.
	session, path := newTestSession(t, state, "Plain001", "/work")
	for index := range 30 {
		addMessage(t, session, models.UserMessage(fmt.Sprintf("%d %s", index, strings.Repeat("x", 60*1024))))
	}
	must(t, session.Close())
	fullLoad(t, open(path))

	// An invalid checkpoint leaves the original records as the context.
	path = largeJournal(t, state, "Reset001")
	lines := strings.Split(strings.TrimSuffix(string(readFile(t, path)), "\n"), "\n")
	for index := len(lines) - 1; index >= 0; index-- {
		if !strings.Contains(lines[index], `"type":"context_checkpoint"`) {
			continue
		}
		var line, entry map[string]any
		must(t, json.Unmarshal([]byte(lines[index]), &line))
		entry = line["entry"].(map[string]any)
		entry["through"], entry["active_from"] = 99_999, 100_000
		lines[index] = string(mustJSON(line))
		break
	}
	must(t, os.WriteFile(path, []byte(strings.Join(lines, "\n")+"\n"), 0o600))
	full := openFull(t, path)
	want, err := full.History()
	must(t, err)
	must(t, full.Close())
	lite := open(path)
	fullLoad(t, lite)
	got, err := lite.History()
	must(t, err)
	if !reflect.DeepEqual(got, want) {
		t.Fatal("history changed")
	}
}

type slimJournal struct {
	state, id, path string
	first, second   int
	history         []models.Message
}

func slimAgent(t *testing.T) *agent.Agent {
	t.Helper()
	backend, err := sandbox.SelectBackend("none")
	must(t, err)
	environment, err := backend.Create(t.Context(), sandbox.Profile{Workspace: t.TempDir(), AllowUnsandboxed: true})
	must(t, err)
	live, err := agent.New(models.NewScripted(nil), nil, environment, policy.NewToolPolicy(policy.ModeExec))
	must(t, err)
	return live
}

func slimComposition() agent.Composition { return agent.Composition{Preset: agent.SourceSlim} }

func slimIdentity(t *testing.T) jsontext.Value {
	return mustJSON(map[string]any{"implementation": "rust-pi-v1", "composition": slimComposition().Resolved(models.Version),
		"system": "fixture", "tools": []any{}, "model": "fixture"})
}

// digestOf is the history digest that a projection of this history stores.
func digestOf(t *testing.T, live *agent.Agent, history []models.Message) string {
	t.Helper()
	record, err := live.SlimCheckpointRecord(slimIdentity(t), nil, history, nil)
	must(t, err)
	var value struct {
		Digest string `json:"history_sha256"`
	}
	must(t, json.Unmarshal(record, &value))
	return value.Digest
}

func newSlimJournal(t *testing.T, id string, filler int) slimJournal {
	t.Helper()
	live := slimAgent(t)
	root := t.TempDir()
	workspace, state := filepath.Join(root, "work"), filepath.Join(root, "state")
	must(t, os.MkdirAll(workspace, 0o700))
	must(t, os.MkdirAll(SessionsDir(state), 0o700))
	fixture := slimJournal{state: state, id: id, path: filepath.Join(SessionsDir(state), id+".jsonl")}
	session, err := CreateNewSession(fixture.path)
	must(t, err)
	defer testutil.Close(t, session)
	var backend map[string]any
	must(t, json.Unmarshal(slimComposition().Resolved(models.Version), &backend))
	backend["implementation"] = "rust-pi-v1"
	addRecord(t, session, map[string]any{"type": "session", "workspace": workspace, "page_context_version": 1, "agent_backend": backend})
	for index := range 30 {
		prompt := addMessage(t, session, models.UserMessage(fmt.Sprintf("question %d", index)))
		if index == 4 {
			call := models.AssistantText("checking the workspace")
			call.ToolCalls = []models.ToolCall{{ID: "call4", Name: "bash", Arguments: jsontext.Value(`{"command":"echo fixture"}`)}}
			addMessage(t, session, call)
			addRecord(t, session, map[string]any{"type": "tool_intent", "id": "call4", "name": "bash"})
			addRecord(t, session, map[string]any{"type": "tool_outcome", "id": "call4", "message": models.ToolMessage("call4", "result "+strings.Repeat("o", filler), false)})
			addMessage(t, session, models.AssistantText("answer 4"))
		} else {
			addMessage(t, session, models.AssistantText(fmt.Sprintf("answer %d %s", index, strings.Repeat("a", filler))))
		}
		addTiming(t, session, prompt)
		if index == 11 || index == 23 {
			history, err := session.History()
			must(t, err)
			record, err := live.SlimCheckpointRecord(slimIdentity(t), session.Records(), history,
				[]models.Message{models.AssistantText(fmt.Sprintf("summary %d", index))})
			must(t, err)
			if index == 11 {
				fixture.first = session.RecordCount()
			} else {
				fixture.second = session.RecordCount()
			}
			must(t, session.Append(record))
		}
	}
	prompt := addMessage(t, session, models.UserMessage("live question"))
	addMessage(t, session, models.AssistantText("live answer"))
	addTiming(t, session, prompt)
	fixture.history, err = session.History()
	must(t, err)
	return fixture
}

func (f slimJournal) records(t *testing.T) []jsontext.Value {
	t.Helper()
	records, err := ReadLiveRecords(f.state, f.id)
	must(t, err)
	return records
}

func jsonAt(record jsontext.Value, path ...string) jsontext.Value {
	for _, name := range path {
		var members map[string]jsontext.Value
		if json.Unmarshal(record, &members) != nil {
			return nil
		}
		record = members[name]
	}
	return record
}

func TestSlimJournalLoadsItsPrefixAsStubs(t *testing.T) {
	f := newSlimJournal(t, "Slim0001", 40*1024)
	full := f.records(t)
	// Only the latest projection keeps a full snapshot.
	older := full[f.first]
	if jsonAt(older, "data", "entries") != nil || string(jsonAt(older, "data", "header", "type")) != `"session"` ||
		jsonAt(full[f.second], "data", "entries").Kind() != '[' {
		t.Fatal("snapshots", string(older))
	}
	lite := openStubbed(t, f.path)
	archive := lite.Archive()
	if archive.Archived() != f.second {
		t.Fatal(archive.Archived(), f.second)
	}
	for index, record := range full[:f.second] {
		kind := recordKind(record)
		if (kind == "message" || kind == "tool_outcome" || kind == "pi_session") && !recordIsStub(lite.Records()[index]) {
			t.Fatal("not stubbed", index, kind)
		}
	}
	if string(jsonAt(lite.Records()[f.first], "data", "header", "type")) != `"session"` {
		t.Fatal("the header is gone")
	}
	originals, err := archive.Read(0, f.second)
	must(t, err)
	restored, err := lite.FullRecords()
	must(t, err)
	history, err := lite.History()
	must(t, err)
	if !reflect.DeepEqual(originals, full[:f.second]) || !reflect.DeepEqual(lite.Records()[f.second:], full[f.second:]) ||
		!reflect.DeepEqual(restored, full) || !reflect.DeepEqual(history, f.history) ||
		!reflect.DeepEqual(IndexPagesWithArchive(lite.Records(), archive), IndexPages(full)) {
		t.Fatal("the stubbed load differs")
	}
	must(t, lite.Close())
	records, live, err := ReadLiveLite(f.state, f.id)
	must(t, err)
	if live == nil || live.Archived() != f.second || len(records) != len(full) || slices.ContainsFunc(records[f.second:], recordIsStub) {
		t.Fatal("live lite read")
	}
}

func idlePrune(t *testing.T, path string, limit int) (int, uint64) {
	t.Helper()
	journal, err := OpenIdleJournal(path)
	must(t, err)
	// Pruning can replace journal.file. Close its current handle on return.
	defer func() { must(t, journal.file.Close()) }()
	pruned, saved, err := journal.PruneArchivedTools(limit)
	must(t, err)
	return pruned, saved
}

func TestSlimArchivePruningUpdatesProjectionHashes(t *testing.T) {
	f := newSlimJournal(t, "Slim0005", 40*1024)
	before := f.records(t)
	tool := slices.IndexFunc(before, func(r jsontext.Value) bool { return recordKind(r) == "tool_outcome" })
	size := len(readFile(t, f.path))
	if pruned, saved := idlePrune(t, f.path, 1024); pruned != 1 || saved == 0 || len(readFile(t, f.path)) >= size {
		t.Fatal(pruned, saved)
	}
	after := f.records(t)
	text := jsonAt(after[tool], "message", "text")
	if len(after) != len(before) || len(text) >= len(jsonAt(before[tool], "message", "text")) || !strings.Contains(string(text), "archived tool output pruned") {
		t.Fatal(len(text))
	}
	lite := openStubbed(t, f.path)
	history, err := lite.History()
	must(t, err)
	var latest struct {
		Count  int    `json:"history_count"`
		Digest string `json:"history_sha256"`
	}
	must(t, json.Unmarshal(after[f.second], &latest))
	if latest.Count > len(history) || latest.Digest != digestOf(t, slimAgent(t), history[:latest.Count]) ||
		jsonAt(after[f.second], "data", "entries").Kind() != '[' ||
		history[len(history)-2].Text != "live question" || history[len(history)-1].Text != "live answer" ||
		!reflect.DeepEqual(lite.Records()[f.second:], after[f.second:]) {
		t.Fatal("projection after pruning", latest.Count, len(history))
	}
	archived, err := lite.Archive().Read(tool, tool+1)
	must(t, err)
	if !reflect.DeepEqual(archived[0], after[tool]) {
		t.Fatal("archived output differs")
	}
	must(t, lite.Close())
	once := string(readFile(t, f.path))
	if pruned, saved := idlePrune(t, f.path, 1024); pruned != 0 || saved != 0 || string(readFile(t, f.path)) != once {
		t.Fatal("second pass", pruned, saved)
	}
}

func rewriteJournal(t *testing.T, path string, records []jsontext.Value) {
	t.Helper()
	var text strings.Builder
	for index, entry := range records {
		var parent any
		if index > 0 {
			parent = index
		}
		text.Write(mustJSON(map[string]any{"version": 1, "id": index + 1, "parent": parent, "entry": entry}))
		text.WriteByte('\n')
	}
	must(t, os.WriteFile(path, []byte(text.String()), 0o600))
}

func TestCleanupCompactsOldProjectionSnapshots(t *testing.T) {
	f := newSlimJournal(t, "Slim0007", 40*1024)
	records := f.records(t)
	// An older journal stored the payload of every projection.
	history, err := Restore(records[:f.first])
	must(t, err)
	var first map[string]any
	must(t, json.Unmarshal(records[f.first], &first))
	first["history_count"], first["history_sha256"] = len(history), digestOf(t, slimAgent(t), history)
	first["data"].(map[string]any)["entries"] = []any{map[string]any{"type": "compaction", "messages": []models.Message{models.AssistantText("first summary")}}}
	records[f.first] = mustJSON(first)
	rewriteJournal(t, f.path, records)
	size := len(readFile(t, f.path))
	history = historyOf(t, f.path)
	if pruned, saved := idlePrune(t, f.path, 0); pruned != 0 || saved == 0 || len(readFile(t, f.path)) >= size {
		t.Fatal(pruned, saved)
	}
	after := f.records(t)
	if len(after) != len(records) || jsonAt(after[f.first], "data", "entries") != nil || jsonAt(after[f.second], "data", "entries").Kind() != '[' {
		t.Fatal("snapshots after cleanup")
	}
	lite := openStubbed(t, f.path)
	got, err := lite.History()
	must(t, err)
	must(t, lite.Close())
	once := string(readFile(t, f.path))
	if pruned, saved := idlePrune(t, f.path, 0); !reflect.DeepEqual(got, history) || pruned != 0 || saved != 0 || string(readFile(t, f.path)) != once {
		t.Fatal("second pass", pruned, saved)
	}
}

func historyOf(t *testing.T, path string) []models.Message {
	t.Helper()
	session, err := OpenSessionActive(path)
	must(t, err)
	defer testutil.Close(t, session)
	history, err := session.History()
	must(t, err)
	return history
}

func TestSlimJournalFallsBackToTheFullLoad(t *testing.T) {
	f := newSlimJournal(t, "Slim0002", 40*1024)
	records := f.records(t)
	for name, mutate := range map[string]func(map[string]any){
		"identity": func(r map[string]any) {
			r["identity"].(map[string]any)["composition"].(map[string]any)["preset"] = "spore-regular"
		},
		"count": func(r map[string]any) { r["history_count"] = r["history_count"].(float64) + 1 },
		"hash":  func(r map[string]any) { r["history_sha256"] = strings.Repeat("0", 64) },
	} {
		var record map[string]any
		must(t, json.Unmarshal(records[f.second], &record))
		mutate(record)
		broken := slices.Clone(records)
		broken[f.second] = mustJSON(record)
		path := filepath.Join(t.TempDir(), "broken.jsonl")
		rewriteJournal(t, path, broken)
		session, err := OpenSessionActive(path)
		must(t, err)
		history, err := session.History()
		must(t, err)
		if session.Archive() != nil || slices.ContainsFunc(session.Records(), recordIsStub) || !reflect.DeepEqual(history, f.history) {
			t.Fatal(name)
		}
		must(t, session.Close())
	}

	small := newSlimJournal(t, "Slim0003", 64)
	session, err := OpenSessionActive(small.path)
	must(t, err)
	fullLoad(t, session)
	must(t, session.Close())
	must(t, os.Chmod(small.path, 0o644))
	_, lite := OpenSessionActive(small.path)
	_, full := OpenSession(small.path)
	if lite == nil || full == nil || lite.Error() != full.Error() || !strings.Contains(lite.Error(), "owner-only") {
		t.Fatal(lite, full)
	}
}

func TestBranchFromAStubbedSlimLoadMatchesTheSource(t *testing.T) {
	f := newSlimJournal(t, "Slim0004", 40*1024)
	before := f.records(t)
	script := filepath.Join(t.TempDir(), "script.json")
	must(t, os.WriteFile(script, []byte("[]"), 0o600))
	config := DefaultConfig()
	config.Workspace, config.StateDir, config.Backend = filepath.Join(filepath.Dir(f.state), "work"), f.state, "none"
	config.DelegationEnabled, config.Script, config.AgentBackend = false, &script, slimComposition()
	app, err := OpenApplication(config, "", &f.id)
	must(t, err)
	defer testutil.Close(t, app)
	if app.session.Archive() == nil {
		t.Fatal("the application dropped the archive")
	}
	label := "after archive"
	fork, err := app.BranchSession(1, &label)
	must(t, err)
	end := PageBounds(before)[0].end
	if fork.Label == nil || *fork.Label != label || fork.Page != 1 || fork.Records != end {
		t.Fatalf("%+v %d", fork, end)
	}
	branch, err := ReadLiveRecords(f.state, fork.Session)
	must(t, err)
	if len(branch) != end+1 || !reflect.DeepEqual(branch[1:end], before[1:end]) || recordKind(branch[end]) != "branch_ready" ||
		!reflect.DeepEqual(f.records(t), before) {
		t.Fatal("branch differs", len(branch), end)
	}
}
