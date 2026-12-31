package protocol

import (
	"encoding/json/v2"
	"fmt"
	"strings"
	"testing"
)

func TestQuestionAuthorityAndSizeBounds(t *testing.T) {
	valid := map[string]any{"question_id": "q-one", "session": "session", "selections": []int{0}, "custom": nil, "cancel": false}
	check := func(params map[string]any, accepted bool) {
		t.Helper()
		encoded, err := json.Marshal(params)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := wireRequest("answer_question", string(encoded)); (err == nil) != accepted {
			t.Error(string(encoded), err)
		}
	}
	check(valid, true)
	for _, c := range []struct {
		key   string
		value any
	}{{"approve", true}, {"selections", []int{0, 0}}, {"selections", []int{8}}, {"custom", strings.Repeat("x", 2001)}, {"cancel", true}, {"session", "../other"}} {
		params := map[string]any{}
		for key, value := range valid {
			params[key] = value
		}
		params[c.key] = c.value
		check(params, false)
	}
	question := Question{ID: "q-one", SessionID: "session", Text: "Choose", Options: []string{"one"}}
	if err := question.Validate(); err != nil {
		t.Fatal(err)
	}
	for _, options := range [][]string{nil, {"one", "one"}, {"two\nlines"}, {strings.Repeat("x", 257)}, {""}} {
		question.Options = options
		if err := question.Validate(); err == nil {
			t.Error("accepted options", options)
		}
	}
}

func TestFavoriteAuthorityAndIdentityBounds(t *testing.T) {
	if _, err := wireRequest("set_favorite", `{"session":"valid-session","prompt_id":2,"favorite":true}`); err != nil {
		t.Fatal(err)
	}
	for _, session := range []string{"", "../other", strings.Repeat("x", 81), strings.Repeat("x", 500000)} {
		if _, err := wireRequest("set_favorite", fmt.Sprintf(`{"session":%q,"prompt_id":2,"favorite":true}`, session)); err == nil {
			t.Error("accepted session of length", len(session))
		}
	}
	for _, id := range []string{"0", "-1", "1.5", `"2"`, "null"} {
		if _, err := wireRequest("set_favorite", `{"session":"valid-session","prompt_id":`+id+`,"favorite":true}`); err == nil {
			t.Error("accepted prompt ID", id)
		}
	}
	for _, field := range []string{"archived", "elapsed_ms", "usage", "allow_once", "grant", "credential"} {
		if _, err := wireRequest("set_favorite", fmt.Sprintf(`{"session":"valid-session","prompt_id":2,"favorite":true,%q:true}`, field)); err == nil {
			t.Error("accepted field", field)
		}
	}
	for _, method := range []string{"archive_page", "set_duration", "set_page_metadata"} {
		if _, err := wireRequest(method, `{}`); err == nil {
			t.Error("accepted unknown method", method)
		}
	}
	for _, direction := range []int{-128, 0, 2, 127} {
		if _, err := wireRequest("read_favorite", fmt.Sprintf(`{"session":"valid-session","prompt_id":2,"direction":%d}`, direction)); err == nil {
			t.Error("accepted direction", direction)
		}
	}
}

func TestTaskBoardRetainsCompletedEvidence(t *testing.T) {
	board := TaskBoard{SessionID: "session"}
	apply := func(raw string) {
		t.Helper()
		var change TaskChange
		if err := json.Unmarshal([]byte(raw), &change); err != nil {
			t.Fatal(err)
		}
		var err error
		board, err = board.Apply(change)
		if err != nil {
			t.Fatal(err)
		}
	}
	apply(`{"op":"init","phases":[{"name":"First","tasks":["one","two"]},{"name":"Second","tasks":["three"]}]}`)
	apply(`{"op":"start","task":"three"}`)
	if board.Phases[0].Tasks[0].Status != TaskPending || board.Phases[1].Tasks[0].Status != TaskActive {
		t.Fatal(board)
	}
	apply(`{"op":"complete","task":"three","evidence":"Verified output"}`)
	if board.Phases[0].Tasks[0].Status != TaskActive || board.Phases[1].Tasks[0].Evidence == nil || *board.Phases[1].Tasks[0].Evidence != "Verified output" {
		t.Fatal(board)
	}
	apply(`{"op":"drop","task":"one","reason":"Superseded"}`)
	if board.Phases[0].Tasks[1].Status != TaskActive || board.Phases[0].Tasks[0].Status != TaskDropped {
		t.Error(board)
	}
	var many []string
	for i := range 129 {
		many = append(many, fmt.Sprint(i))
	}
	for _, tasks := range [][]string{{"duplicate", "duplicate"}, {""}, {strings.Repeat("x", 201)}, many} {
		_, err := (TaskBoard{SessionID: "session"}).Apply(TaskChange{Op: "init", Phases: []PlannedPhase{{Name: "phase", Tasks: tasks}}})
		if err == nil {
			t.Error("accepted invalid task plan", len(tasks))
		}
	}
	var update TaskUpdate
	if err := Decode([]byte(`{"session":"session","revision":0,"approve":true,"change":{"op":"init","phases":[]}}`), &update); err == nil {
		t.Error("accepted approval field")
	}
	var change TaskChange
	if err := json.Unmarshal([]byte(`{"op":"start","task":"one","grant":"session"}`), &change); err == nil {
		t.Error("accepted grant field")
	}
}

func TestAccountCommandsAndMetadataWireContract(t *testing.T) {
	for _, c := range []struct{ method, params string }{
		{"list_accounts", `{}`}, {"list_accounts", `{"provider":"openai-api"}`},
		{"select_account", `{"provider":"claude","account_id":"account-0000000000000001"}`},
		{"logout_account", `{"provider":"claude","account_id":"account-0000000000000001"}`},
	} {
		request, err := wireRequest(c.method, c.params)
		if err != nil || request.Command.Method() != c.method {
			t.Fatal(c, err)
		}
		encoded, err := Encode(request)
		if err != nil {
			t.Fatal(err)
		}
		var decoded struct {
			Params map[string]any `json:"params"`
		}
		if err := json.Unmarshal(encoded, &decoded); err != nil {
			t.Fatal(err)
		}
		var expected map[string]any
		if err := json.Unmarshal([]byte(c.params), &expected); err != nil {
			t.Fatal(err)
		}
		for key, value := range expected {
			if decoded.Params[key] != value {
				t.Error(key, decoded.Params[key], value)
			}
		}
	}
	for _, c := range []struct{ method, params string }{
		{"list_accounts", `{"provider":""}`}, {"list_accounts", `{"provider":"bad provider"}`},
		{"select_account", `{"provider":"claude","account_id":""}`}, {"logout_account", `{"provider":"claude","account_id":"bad id"}`},
		{"logout_account", `{"provider":"bad/provider","account_id":"account-1"}`},
	} {
		if _, err := wireRequest(c.method, c.params); err == nil {
			t.Error("accepted invalid account identity", c)
		}
	}
	wire := `{"sequence":7,"turn_id":null,"event":"accounts_state","data":{"accounts":[{"provider":"claude","account_id":"account-0000000000000001","label":"work","kind":"oauth","active":true,"status":"ok","remaining_percent":80,"cooldown_until":0,"expires_at":1700000000,"last_used_at":null}]}}`
	var event Event
	if err := Decode([]byte(wire), &event); err != nil {
		t.Fatal(err)
	}
	encoded, err := Encode(event)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{`"kind":"oauth"`, `"active":true`} {
		if !strings.Contains(string(encoded), want) {
			t.Error("missing", want)
		}
	}
	for _, secret := range []string{"access", "refresh", "key"} {
		if strings.Contains(string(encoded), secret) {
			t.Error("account event contains", secret)
		}
	}
	var again Event
	if err := Decode(encoded, &again); err != nil {
		t.Fatal(err)
	}
	if state, ok := again.Kind.(AccountsStateEvent); !ok || len(state.Accounts) != 1 {
		t.Fatal(again)
	}
}
