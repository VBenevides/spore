package harness

import (
	"encoding/json/jsontext"
	"reflect"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

// resume opens a saved journal and reads the history and the latest page, as a
// resumed server does.
func resume(t *testing.T, state, id string) (*Session, *decodeCache, []models.Message, map[string]any) {
	t.Helper()
	session, err := OpenSessionActive(SessionPath(state, id))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Close(t, session) })
	decoded := session.cache.decoded
	_ = session.RequireCompleteCalls() // the check of an automatic resume
	history, err := session.History()
	if err != nil {
		t.Fatal(err)
	}
	reader := &HistoryReader{Loaded: session.loadedRecords}
	page, err := reader.Read(state, id, nil, 0, 0, true)
	if err != nil || reader.loads != 0 || session.cache.decoded != nil {
		t.Fatal(err, reader.loads, "the decoded messages stay")
	}
	return session, decoded, history, page
}

// storedMessages counts the records that hold a message.
func storedMessages(t *testing.T, path string) int {
	t.Helper()
	session, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, session)
	count := 0
	for _, record := range session.Records() {
		if matchesKind(recordKind(record), "message", "tool_outcome") {
			count++
		}
	}
	return count
}

// savedSession writes records to a session and closes it.
func savedSession(t *testing.T, records ...string) (state, path string) {
	t.Helper()
	session, state, path := loadedSession(t, records...)
	if err := session.Close(); err != nil {
		t.Fatal(err)
	}
	return state, path
}

// E1: two records with the same text keep their own values and positions.
func TestEqualRecordsAreDecodedSeparately(t *testing.T) {
	state, path := savedSession(t, said("user", "same"), said("user", "same"))
	want := storedMessages(t, path)
	_, decoded, history, _ := resume(t, state, "Loaded01")
	if len(history) != 2 || history[0].Text != "same" || history[1].Text != "same" || decoded.decodes != want {
		t.Fatal(history, decoded.decodes)
	}
}

// E2: message and tool_outcome records are each decoded once, also when a
// checkpoint and stubs read them again.
func TestResumeDecodesEachMessageOnce(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Once0002")
	want := storedMessages(t, path)
	_, decoded, _, _ := resume(t, state, "Once0002")
	if decoded.decodes != want {
		t.Fatal("decodes", decoded.decodes, "records", want)
	}
}

// E2: a small journal without stubs.
func TestSmallResumeDecodesEachMessageOnce(t *testing.T) {
	state, path := savedSession(t, said("user", "go"),
		`{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"c","name":"read","arguments":{}}]}}`,
		`{"type":"tool_outcome","id":"c","message":{"role":"tool","text":"data","tool_call_id":"c"}}`,
		said("assistant", "done"))
	want := storedMessages(t, path)
	_, decoded, history, _ := resume(t, state, "Loaded01")
	if len(history) != 4 || decoded.decodes != want {
		t.Fatal(history, decoded.decodes)
	}
}

// E3: a call that is pending after a stopped process stays pending.
func TestResumeKeepsAPendingCall(t *testing.T) {
	state, _ := savedSession(t, said("user", "go"),
		`{"type":"message","message":{"role":"assistant","text":"","tool_calls":[{"id":"c","name":"bash","arguments":{}}]}}`,
		`{"type":"tool_intent","id":"c","name":"bash"}`)
	session, _, history, _ := resume(t, state, "Loaded01")
	uncertain, err := InspectReconciliation(session.Records())
	if err != nil || len(uncertain) != 1 || uncertain[0].ToolID != "c" {
		t.Fatal(uncertain, err)
	}
	if last := history[len(history)-1]; last.Text != interruptedToolText {
		t.Fatal(last)
	}
}

// E4: images and provider data are equal to the direct decoder.
func TestResumeKeepsImagesAndProviderData(t *testing.T) {
	record := `{"type":"message","message":{"role":"user","text":"look","images":[{"media_type":"image/png","data":"aGk="}],"provider_data":{"k":[1,2]}}}`
	state, _ := savedSession(t, record, said("assistant", "seen"))
	_, _, history, _ := resume(t, state, "Loaded01")
	object, _ := parseObject(jsontext.Value(record))
	want, err := decodeModelMessage(object["message"])
	if err != nil || string(history[0].ProviderData) != string(want.ProviderData) || len(history[0].Images) != 1 {
		t.Fatal(history[0], want, err)
	}
}

// E5: a message that cannot be decoded gives the same error as before.
func TestResumeKeepsTheDecodeError(t *testing.T) {
	bad := `{"type":"message","message":{"role":"assistant","text":7}}`
	for _, padding := range []int{0, minJournalBytes} {
		state, path := savedSession(t, said("user", strings.Repeat("a", padding)), bad)
		_, wantErr := Restore([]jsontext.Value{jsontext.Value(said("user", "a")), jsontext.Value(bad)})
		session, err := OpenSessionActive(path)
		if err == nil {
			defer testutil.Close(t, session)
			_, err = session.History()
		}
		if wantErr == nil || errorText(err) != errorText(wantErr) {
			t.Fatal(padding, state, err, wantErr)
		}
	}
}

// E6: an archived message is read from the archive after the resume.
func TestArchivedMessageIsReadAfterAResume(t *testing.T) {
	state := t.TempDir()
	path := largeJournal(t, state, "Once0006")
	full, err := OpenSession(path)
	if err != nil {
		t.Fatal(err)
	}
	original := full.Records()
	testutil.Close(t, full)
	session, _, history, page := resume(t, state, "Once0006")
	archive := session.Archive()
	got, err := archive.Read(0, archive.Archived())
	if err != nil || !reflect.DeepEqual(got, original[:len(got)]) || len(history) == 0 || page == nil {
		t.Fatal("archived records differ", err)
	}
}

// Archived messages beyond the limit are not kept, and they read the same.
func TestKeptOriginalsStayWithinTheLimit(t *testing.T) {
	cache := &decodeCache{}
	big := &parsedEntry{present: true, message: models.UserMessage(strings.Repeat("a", originalsLimit/2))}
	for index := range 3 {
		cache.keepOriginal(index, big)
		cache.keepOriginal(index, big)
	}
	if len(cache.originals) != 1 || cache.held > originalsLimit {
		t.Fatal(len(cache.originals), cache.held)
	}
}

// A session switch or a turn leaves no decoded message behind.
func TestDecodedMessagesAreReleased(t *testing.T) {
	state, path := savedSession(t, said("user", "go"))
	session, err := OpenSessionActive(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, session)
	if session.cache.decoded == nil {
		t.Fatal("a resume keeps no decoded message", state)
	}
	session.releaseDecoded()
	if session.cache.decoded != nil {
		t.Fatal("kept")
	}
	full, _ := newSyncSession(t)
	if full.cache.decoded != nil {
		t.Fatal("a new session caches")
	}
}
