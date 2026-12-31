package harness

import (
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func branchSourceFixture(t *testing.T, state string) (*Session, []byte) {
	t.Helper()
	if err := os.Chmod(state, 0o700); err != nil {
		t.Fatal(err)
	}
	workspace := filepath.Join(state, "work")
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(state, "source.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	records := []jsontext.Value{
		jsonTextValue(map[string]any{"type": "session", "workspace": workspace, "page_context_version": 1}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "user", "text": "old"}}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": "old answer"}}),
		jsonTextValue(map[string]any{"type": "interaction_timing", "prompt_id": 2, "elapsed_ms": 1, "status": "completed"}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "user", "text": "new"}}),
		jsonTextValue(map[string]any{"type": "context_checkpoint", "through": 2, "active_from": 5, "summary": "Retain constraints"}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": "new answer"}}),
		jsonTextValue(map[string]any{"type": "interaction_timing", "prompt_id": 5, "elapsed_ms": 2, "status": "completed"}),
		jsonTextValue(map[string]any{"type": "page_favorite", "prompt_id": 2, "favorite": true}),
	}
	for _, record := range records {
		if err := session.Append(record); err != nil {
			t.Fatal(err)
		}
	}
	before, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return session, before
}

func TestBranchPreservesHistoryAndSource(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	session, before := branchSourceFixture(t, state)
	records := append([]jsontext.Value(nil), session.Records()...)
	expected, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	pages := IndexPages(records)
	count := uint64(len(records))
	if _, err := BranchCreate(state, "source", count); err == nil {
		t.Fatal("branched a live session")
	}
	testutil.Close(t, session)
	if _, err := BranchCreate(state, "source", count+1); err == nil {
		t.Fatal("branched with wrong count")
	}
	id, err := BranchCreate(state, "source", count)
	if err != nil {
		t.Fatal(err)
	}
	if id == "source" || id == "" {
		t.Fatalf("branch id = %q", id)
	}
	path := filepath.Join(SessionsDir(state), id+".jsonl")
	if _, err := os.Stat(filepath.Join(state, id+".jsonl")); !os.IsNotExist(err) {
		t.Fatal("branch was placed at the legacy root")
	}
	branch, err := OpenSessionComplete(path)
	if err != nil {
		t.Fatal(err)
	}
	history, err := branch.History()
	if err != nil || !reflect.DeepEqual(history, expected) {
		t.Fatalf("history differs: %v", err)
	}
	if branchPages := IndexPages(branch.Records()); !reflect.DeepEqual(branchPages, pages) {
		t.Fatal("pages differ")
	}
	for index := 1; index < len(records); index++ {
		if !jsonEqual(branch.Records()[index], records[index]) {
			t.Fatalf("record %d changed", index)
		}
	}
	lineage, _ := parseObject(branch.Records()[0])
	entries, _ := objectArray(lineage, "branch_lineage")
	first, _ := parseObject(entries[0])
	if first["session"] == nil || string(first["session"]) != `"source"` {
		t.Fatalf("lineage = %s", entries[0])
	}
	after, _ := os.ReadFile(filepath.Join(state, "source.jsonl"))
	if string(after) != string(before) {
		t.Fatal("source journal changed")
	}
	if err := branch.Append(pageUser("independent")); err != nil {
		t.Fatal(err)
	}
	updated, err := branch.History()
	if err != nil || !strings.Contains(updated[len(updated)-1].Text, "independent") {
		t.Fatalf("branch history = %+v err=%v", updated, err)
	}
	testutil.Close(t, branch)
	after, _ = os.ReadFile(filepath.Join(state, "source.jsonl"))
	if string(after) != string(before) {
		t.Fatal("source journal changed after branch append")
	}
}

func TestBranchPagesAndTree(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	session, _ := branchSourceFixture(t, state)
	records := append([]jsontext.Value(nil), session.Records()...)
	testutil.Close(t, session)
	fork, err := BranchCreatePage(state, "source", 1, uint64(len(records)), stringPtr("first"))
	if err != nil {
		t.Fatal(err)
	}
	if fork.Page != 1 || fork.PromptID != 2 || fork.Records != 4 || fork.Label == nil || *fork.Label != "first" {
		t.Fatalf("fork = %+v", fork)
	}
	branch, err := OpenSessionComplete(filepath.Join(SessionsDir(state), fork.Session+".jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	if branch.RecordCount() != 5 || recordKind(branch.Records()[4]) != "branch_ready" {
		t.Fatalf("branch records = %d", branch.RecordCount())
	}
	for index := 1; index < 4; index++ {
		if !jsonEqual(branch.Records()[index], records[index]) {
			t.Fatalf("prefix record %d changed", index)
		}
	}
	branchPages := IndexPages(branch.Records())
	if len(branchPages) != 1 || branchPages[0].PromptID != 2 || branchPages[0].Favorite {
		t.Fatalf("branch pages = %+v", branchPages)
	}
	history, err := branch.History()
	if err != nil || !strings.Contains(history[len(history)-1].Text, "old answer") {
		t.Fatalf("history=%+v err=%v", history, err)
	}
	testutil.Close(t, branch)
	if _, err := BranchCreatePage(state, "source", 3, uint64(len(records)), nil); err == nil {
		t.Fatal("stale page accepted")
	}
	if _, err := BranchCreatePage(state, "source", 0, uint64(len(records)), nil); err == nil {
		t.Fatal("zero page accepted")
	}
	if _, err := BranchCreatePage(state, "source", 1, uint64(len(records))+1, nil); err == nil {
		t.Fatal("stale record count accepted")
	}
	if _, err := BranchCreatePage(state, "source", 2, uint64(len(records)), stringPtr("bad/name")); err == nil {
		t.Fatal("bad label accepted")
	}

	tree, err := BranchTree(state, "source", records, false)
	if err != nil {
		t.Fatal(err)
	}
	treeObj, _ := parseObject(tree)
	if string(treeObj["current"]) != `"source"` || string(treeObj["root"]) != `"source"` {
		t.Fatalf("tree = %s", tree)
	}
	pageItems, _ := objectArray(treeObj, "pages")
	if len(pageItems) != 2 || string(pageItems[0]) == "" {
		t.Fatalf("pages = %s", pageItems)
	}
	firstPage, _ := parseObject(pageItems[0])
	if string(firstPage["page"]) != "1" || string(firstPage["prompt_id"]) != "2" || string(firstPage["favorite"]) != "true" {
		t.Fatalf("first page = %s", pageItems[0])
	}
	branchItems, _ := objectArray(treeObj, "branches")
	if len(branchItems) != 2 {
		t.Fatalf("branches = %s", treeObj["branches"])
	}
	var found bool
	for _, item := range branchItems {
		entry, _ := parseObject(item)
		if string(entry["session"]) == `"`+fork.Session+`"` {
			found = true
			if string(entry["label"]) != `"first"` || string(entry["pages"]) != "1" || string(entry["parent"]) != `"source"` || string(entry["status"]) != `"saved"` {
				t.Fatalf("branch entry = %s", item)
			}
			if _, ok := valueUint(entry["created"]); !ok {
				t.Fatalf("created = %s", entry["created"])
			}
		}
	}
	if !found {
		t.Fatal("fork branch missing from tree")
	}
	if strings.Contains(string(tree), state) {
		t.Fatal("tree leaked owner path")
	}
}

func TestBranchRejectsPartialAndUnresolvedSources(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	session, _ := branchSourceFixture(t, state)
	if err := session.Append(jsonTextValue(map[string]any{"type": "tool_intent", "id": "uncertain", "name": "write"})); err != nil {
		t.Fatal(err)
	}
	count := uint64(session.RecordCount())
	testutil.Close(t, session)
	if _, err := BranchCreate(state, "source", count); err == nil {
		t.Fatal("branched an unresolved source")
	}

	state2 := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state2, 0o700); err != nil {
		t.Fatal(err)
	}
	session2, _ := branchSourceFixture(t, state2)
	count2 := uint64(session2.RecordCount())
	must(t, session2.Close())
	id, err := BranchCreate(state2, "source", count2)
	if err != nil {
		t.Fatal(err)
	}
	branchPath := filepath.Join(SessionsDir(state2), id+".jsonl")
	bytes, err := os.ReadFile(branchPath)
	if err != nil {
		t.Fatal(err)
	}
	cut := strings.LastIndex(string(bytes[:len(bytes)-1]), "\n") + 1
	if err := os.WriteFile(branchPath, bytes[:cut], 0o600); err != nil {
		t.Fatal(err)
	}
	partial, err := OpenSessionComplete(branchPath)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := partial.History(); err == nil {
		t.Fatal("partial branch copy restored history")
	}
	must(t, partial.Close())

	sourcePath := filepath.Join(state2, "source.jsonl")
	source, err := OpenSessionComplete(sourcePath)
	if err != nil {
		t.Fatal(err)
	}
	must(t, source.Close())
	file, err := os.OpenFile(sourcePath, os.O_WRONLY|os.O_APPEND, 0)
	if err != nil {
		t.Fatal(err)
	}
	_, err = file.WriteString("partial")
	must(t, err)
	must(t, file.Close())
	before, _ := os.ReadFile(sourcePath)
	if _, err := BranchCreate(state2, "source", count2); err == nil {
		t.Fatal("branched an incomplete source")
	}
	after, _ := os.ReadFile(sourcePath)
	if string(after) != string(before) {
		t.Fatal("failed branch changed source")
	}
}

func TestDetachedPagesRejectedAndExcluded(t *testing.T) {
	state := filepath.Join(t.TempDir(), "state")
	if err := os.MkdirAll(state, 0o700); err != nil {
		t.Fatal(err)
	}
	workspace := filepath.Join(state, "work")
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(state, "source.jsonl")
	session, err := CreateNewSession(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, record := range []jsontext.Value{
		jsonTextValue(map[string]any{"type": "session", "workspace": workspace, "page_context_version": 1}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "user", "text": "old"}}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": "old answer"}}),
		jsonTextValue(map[string]any{"type": "interaction_timing", "prompt_id": 2, "elapsed_ms": 1, "status": "completed"}),
		jsonTextValue(map[string]any{"type": "btw_message", "prompt": "side question", "reply": "side answer"}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "user", "text": "new"}}),
		jsonTextValue(map[string]any{"type": "message", "message": map[string]any{"role": "assistant", "text": "new answer"}}),
		jsonTextValue(map[string]any{"type": "interaction_timing", "prompt_id": 6, "elapsed_ms": 2, "status": "completed"}),
	} {
		if err := session.Append(record); err != nil {
			t.Fatal(err)
		}
	}
	count := uint64(session.RecordCount())
	testutil.Close(t, session)
	fork, err := BranchCreatePage(state, "source", 1, count, nil)
	if err != nil {
		t.Fatal(err)
	}
	if fork.Records != 4 {
		t.Fatalf("fork records = %d", fork.Records)
	}
	branch, err := OpenSessionComplete(filepath.Join(SessionsDir(state), fork.Session+".jsonl"))
	if err != nil {
		t.Fatal(err)
	}
	for _, record := range branch.Records() {
		if recordKind(record) == "btw_message" {
			t.Fatal("btw record copied into branch")
		}
	}
	history, err := branch.History()
	if err != nil {
		t.Fatal(err)
	}
	for _, message := range history {
		if strings.Contains(message.Text, "side") {
			t.Fatal("detached side text entered branch history")
		}
	}
	testutil.Close(t, branch)
	if _, err := BranchCreatePage(state, "source", 2, count, nil); err == nil || !strings.Contains(err.Error(), "detached") {
		t.Fatalf("detached branch error = %v", err)
	}
}

func TestBranchHeaderScanLimits(t *testing.T) {
	root := t.TempDir()
	header := `{"version":1,"entry":{"type":"session"}}`
	path := filepath.Join(root, "head.jsonl")
	if err := os.WriteFile(path, []byte(header+"\n"+strings.Repeat("\xff", 1000)), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, _, err := readHeader(path); err != nil {
		t.Fatal(err)
	}
	atLimit := header + strings.Repeat(" ", int(maxScanBytes)-len(header)-1) + "\n"
	if err := os.WriteFile(path, []byte(atLimit), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, _, err := readHeader(path); err != nil {
		t.Fatalf("newline exactly at byte limit failed: %v", err)
	}
	if err := os.WriteFile(path, []byte(atLimit+"x"), 0o600); err != nil {
		t.Fatal(err)
	}
	// The newline is now one byte before the limit? Adding x only extends after newline, header still fits.
	for _, invalid := range []string{header, "", "{\"type\":\"session\"}\n", "not json\n"} {
		if err := os.WriteFile(path, []byte(invalid), 0o600); err != nil {
			t.Fatal(err)
		}
		if _, _, err := readHeader(path); err == nil {
			t.Fatalf("invalid header accepted: %q", invalid)
		}
	}
	over := header + strings.Repeat(" ", int(maxScanBytes)-len(header)) + "\n"
	if err := os.WriteFile(path, []byte(over), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, _, err := readHeader(path); err == nil {
		t.Fatal("header past byte limit accepted")
	}
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(header+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	// Chmod after writing to preserve 0644.
	if err := os.Chmod(path, 0o644); err != nil {
		t.Fatal(err)
	}
	if _, _, err := readHeader(path); err == nil {
		t.Fatal("public header accepted")
	}
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(root, "link.jsonl")
	if err := os.Symlink(path, link); err != nil {
		t.Fatal(err)
	}
	if _, _, err := readHeader(link); err == nil {
		t.Fatal("symlink header accepted")
	}
	if _, _, err := readHeader(path); err != nil {
		t.Fatalf("regular header failed: %v", err)
	}
}
