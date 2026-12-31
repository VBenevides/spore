package server

import (
	"bufio"
	"io"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// untilFinished returns the events up to and including turn_finished.
func untilFinished(t *testing.T, output *bufio.Reader, count int) []map[string]any {
	t.Helper()
	var events []map[string]any
	for count > 0 {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params == nil {
			continue
		}
		events = append(events, params)
		if params["event"] == "turn_finished" {
			count--
		}
	}
	return events
}

func pageStates(events []map[string]any) []map[string]any {
	var pages []map[string]any
	for _, event := range events {
		if event["event"] == "page_state" {
			pages = append(pages, event["data"].(map[string]any))
		}
	}
	return pages
}

// wantPage checks the last page state of one turn.
func wantPage(t *testing.T, events []map[string]any, detached bool, index, total float64) {
	t.Helper()
	pages := pageStates(events)
	if len(pages) == 0 {
		t.Fatal("no page state", events)
	}
	data := pages[len(pages)-1]
	page := data["page"].(map[string]any)
	if page["detached"] != detached || page["index"] != index || data["total"] != total {
		t.Fatal(page["detached"], page["index"], data["total"], "want", detached, index, total)
	}
}

func btwTurn(t *testing.T, input io.Writer, output *bufio.Reader, id string, command protocol.BtwCommand) (map[string]any, []map[string]any) {
	t.Helper()
	accepted := result(t, call(t, input, output, id, command))
	return accepted, untilFinished(t, output, 1)
}

func TestSidePagesStayOutOfTheMainSession(t *testing.T) {
	server, input, output := sideServer(t, `[{"reply":{"text":"first answer"}},{"reply":{"text":"second answer"}}]`)
	main, state := server.app.SessionID(), server.app.Config().StateDir
	result(t, call(t, input, output, "normal", protocol.PromptCommand{Text: "normal question"}))
	wantPage(t, untilFinished(t, output, 1), false, 0, 1)

	mainState := func(id string) {
		t.Helper()
		got := result(t, call(t, input, output, id, protocol.StateCommand{}))
		page := got["page"].(map[string]any)
		if got["active_turn"] != nil || page["detached"] != false || page["index"] != 0.0 || got["page_count"] != 1.0 {
			t.Fatal(got["active_turn"], page, got["page_count"])
		}
	}
	first, events := btwTurn(t, input, output, "side", protocol.BtwCommand{Text: "side question"})
	side, _ := first["session"].(string)
	wantPage(t, events, true, 1, 2)
	mainState("state-btw")
	again, events := btwTurn(t, input, output, "continue", protocol.BtwCommand{Text: "continue side", Session: &side})
	if again["session"] != side || len(pageStates(events)) != 1 {
		t.Fatal(again, pageStates(events))
	}
	wantPage(t, events, true, 1, 2)
	mainState("state-continued")
	result(t, call(t, input, output, "follow", protocol.PromptCommand{Text: "follow up"}))
	wantPage(t, untilFinished(t, output, 1), false, 1, 2)

	records, err := harness.ReadLiveRecords(state, main)
	if err != nil || strings.Contains(joined(records), "btw_") || strings.Contains(joined(records), "side question") {
		t.Fatal(joined(records), err)
	}
	records, err = harness.ReadLiveRecords(state, side)
	if err != nil || strings.Count(joined(records), `"btw_message"`) != 2 ||
		!strings.Contains(joined(records), "normal question") || !strings.Contains(joined(records), "first answer") {
		t.Fatal("the side session starts from the current context", joined(records), err)
	}
	pages := harness.IndexPages(records)
	if len(pages) != 2 || pages[0].Detached || !pages[1].Detached || pages[1].Index != 1 {
		t.Fatal(pages)
	}
}

func TestBtwRefusesOtherSessions(t *testing.T) {
	server, input, output := sideServer(t, `[{"reply":{"text":"unused"}}]`)
	main, missing := server.app.SessionID(), "missing-side"
	for id, tc := range map[string]struct{ session, message string }{
		"main":    {main, "main session"},
		"missing": {missing, "could not be resumed"},
	} {
		got := call(t, input, output, id, protocol.BtwCommand{Text: "continue", Session: &tc.session})
		if !strings.Contains(errorText(got), tc.message) {
			t.Fatal(id, got)
		}
	}
	state := result(t, call(t, input, output, "state", protocol.StateCommand{}))
	if state["page_count"] != 0.0 || state["page"] != nil {
		t.Fatal(state["page_count"], state["page"])
	}
	journals, err := filepath.Glob(filepath.Join(server.app.Config().StateDir, "sessions", "*.jsonl"))
	if err != nil || slices.ContainsFunc(journals, func(path string) bool { return filepath.Base(path) != main+".jsonl" }) {
		t.Fatal("a refused question opened a side session", journals, err)
	}
}

func TestSideQuestionRunsBesideTheTurn(t *testing.T) {
	server, input, output := sideServer(t, `[{"reply":{"text":"answer"},"delay_ms":2000}]`)
	main, state := server.app.SessionID(), server.app.Config().StateDir
	result(t, call(t, input, output, "normal", protocol.PromptCommand{Text: "normal question"}))
	side := result(t, call(t, input, output, "side", protocol.BtwCommand{Text: "side question"}))
	if side["detached"] != true || side["deferred"] != nil {
		t.Fatal(side)
	}
	events := untilFinished(t, output, 2)
	detached := 0
	for _, data := range pageStates(events) {
		if data["page"].(map[string]any)["detached"] == true {
			detached++
		}
	}
	if detached != 1 {
		t.Fatal(detached, pageStates(events))
	}
	records, err := harness.ReadLiveRecords(state, main)
	if err != nil || strings.Contains(joined(records), "btw_") {
		t.Fatal(joined(records), err)
	}
	records, err = harness.ReadLiveRecords(state, side["session"].(string))
	if err != nil || strings.Contains(joined(records), "normal question") || !strings.Contains(joined(records), `"btw_message"`) {
		t.Fatal("the side session never sees the main prompt", joined(records), err)
	}
}

func TestDetachedPageIsReadableBeforeTheFirstDelta(t *testing.T) {
	_, input, output := sideServer(t, `[{"reply":{"text":"streaming answer"},"delay_ms":1500,"deltas":["streaming ","answer"]}]`)
	side := result(t, call(t, input, output, "btw", protocol.BtwCommand{Text: "a slow question"}))["session"].(string)
	var index uint
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] == "text_delta" {
			t.Fatal("the delta came before the page")
		}
		if params["event"] == "page_state" {
			index = uint(params["data"].(map[string]any)["page"].(map[string]any)["index"].(float64))
			break
		}
	}
	sendTestRequest(t, input, protocol.Request{JSONRPC: "2.0", ID: "page",
		Command: protocol.ReadInteractionCommand{Session: &side, Index: &index, Tail: true}})
	for {
		frame := readTestFrame(t, output)
		if params, _ := frame["params"].(map[string]any); params["event"] == "turn_finished" {
			t.Fatal("the turn ended before the page reply")
		}
		if frame["id"] == "page" {
			if page, _ := result(t, frame)["text"].(string); !strings.Contains(page, "a slow question") {
				t.Fatal(frame)
			}
			break
		}
	}
	text := ""
	for {
		params, _ := readTestFrame(t, output)["params"].(map[string]any)
		if params["event"] == "text_delta" {
			text += params["data"].(map[string]any)["text"].(string)
		}
		if params["event"] == "turn_finished" {
			break
		}
	}
	if text != "streaming answer" {
		t.Fatal(text)
	}
}

func TestRequestLeavesTheTranscriptUnchanged(t *testing.T) {
	server, input, output := sideServer(t, `[{"reply":{"text":"normal answer"}},{"reply":{"text":"# Bug report: Crash on resume\n\nBody\n"}}]`)
	main, state := server.app.SessionID(), server.app.Config().StateDir
	result(t, call(t, input, output, "normal", protocol.PromptCommand{Text: "normal question"}))
	untilFinished(t, output, 1)
	before := result(t, call(t, input, output, "before", protocol.StateCommand{}))
	result(t, call(t, input, output, "request", protocol.RequestCommand{Text: "Fix the crash when resuming a session"}))
	events := untilFinished(t, output, 1)
	notice := ""
	for _, event := range events {
		if event["event"] == "notice" {
			notice, _ = event["data"].(map[string]any)["message"].(string)
		}
	}
	finished := events[len(events)-1]["data"].(map[string]any)
	if !strings.HasSuffix(notice, "_BUG_crash-on-resume.md") || finished["text"] != notice || finished["prompt_id"] != nil {
		t.Fatal(notice, finished)
	}
	after := result(t, call(t, input, output, "after", protocol.StateCommand{}))
	if after["history_entries"] != before["history_entries"] || after["page_count"] != before["page_count"] || after["active_turn"] != nil {
		t.Fatal(after["history_entries"], after["page_count"], after["active_turn"])
	}
	records, err := harness.ReadLiveRecords(state, main)
	text := joined(records)
	if err != nil || strings.Contains(text, "Crash on resume") || strings.Contains(text, "Fix the crash") ||
		!strings.Contains(text, `"source":"request"`) {
		t.Fatal(text, err)
	}
}
