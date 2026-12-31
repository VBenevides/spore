package protocol

import (
	"bufio"
	"errors"
	"io"
	"strings"
	"testing"
)

func TestFrameLimit(t *testing.T) {
	read := func(size int) (int, error) {
		input := strings.Repeat("x", size-1) + "\n"
		frame, err := ReadFrame(bufio.NewReader(strings.NewReader(input)))
		return len(frame), err
	}
	if n, err := read(MaxFrameBytes); err != nil || n != MaxFrameBytes {
		t.Fatal(n, err)
	}
	if _, err := read(MaxFrameBytes + 1); !errors.Is(err, ErrFrameTooLarge) {
		t.Fatal(err)
	}
	for input, want := range map[string]error{"": io.EOF, "{}": ErrUnterminatedLine} {
		if _, err := ReadFrame(bufio.NewReader(strings.NewReader(input))); !errors.Is(err, want) {
			t.Errorf("%q: %v", input, err)
		}
	}
}

func TestRequestIDs(t *testing.T) {
	ids := NewRequestIDs(1)
	if err := ids.Reserve("a"); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"a", "b"} {
		if ids.Reserve(id) == nil {
			t.Error("accepted", id)
		}
	}
}

func TestTranscript(t *testing.T) {
	var transcript Transcript
	transcript.Delta("t", "aé")
	transcript.Discard("t", 1)
	if text, _ := transcript.Text("t"); text != "a" {
		t.Fatalf("discard = %q", text)
	}
	transcript.Finish("t", "final")
	transcript.Delta("t", "more")
	transcript.Discard("t", 9)
	if text, _ := transcript.Text("t"); text != "final" || !transcript.Finished("t") {
		t.Fatalf("finished = %q", text)
	}
}

func TestProviderAndExtensionCatalogs(t *testing.T) {
	if len(Providers) != 9 || !KnownProvider("opencode-go") || !KnownProvider("commandcode") || KnownProvider("opencode_go") || KnownProvider("command_code") {
		t.Error("provider names differ from the catalog contract")
	}
	var subscription, apiKey []string
	for _, provider := range Providers {
		if provider.Login.Subscription() {
			subscription = append(subscription, provider.Name)
		}
		if provider.Login.APIKey() {
			apiKey = append(apiKey, provider.Name)
		}
	}
	if got := strings.Join(subscription, " "); got != "codex claude commandcode-sub opencode-go" {
		t.Error(got)
	}
	if got := strings.Join(apiKey, " "); got != "openai openai-compatible anthropic commandcode opencode opencode-go" {
		t.Error(got)
	}
	var preferences ExtensionPreferences
	if err := Decode([]byte(`{}`), &preferences); err != nil || preferences != DefaultExtensionPreferences() {
		t.Fatal(preferences, err)
	}
	for _, name := range ExtensionNames {
		text := ExtensionDescription(name)
		if preferences.Enabled(name) == (name == "browser") || text == "" || len([]rune(text)) > 80 {
			t.Error(name, text)
		}
	}
	if preferences.Enabled("other") {
		t.Error("unknown extension enabled")
	}
	if err := preferences.UnmarshalJSON([]byte(`{"other":true}`)); err == nil {
		t.Error("unknown extension was accepted")
	}
}

func FuzzDecodeRequest(f *testing.F) {
	f.Add([]byte(`{"jsonrpc":"2.0","id":"1","method":"state"}`))
	f.Add([]byte(`{"jsonrpc":"2.0","id":"1","method":"apply_settings","params":{"revision":1,"changes":{"adhd":true}}}`))
	f.Fuzz(func(t *testing.T, frame []byte) {
		request, err := DecodeRequest(frame)
		if err != nil {
			return
		}
		data, err := Encode(request)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := DecodeRequest(data); err != nil {
			t.Fatalf("own output %s was rejected: %v", data, err)
		}
	})
}

func TestSnapshotFromJSON(t *testing.T) {
	typed := SnapshotFromJSON([]byte(`{"session":"s","page_count":2,"other":null}`))
	if typed.Session != "s" || typed.PageCount != 2 || string(typed.Extra["other"]) != "null" || len(typed.Extra) != 1 {
		t.Fatalf("typed = %+v", typed)
	}
	// A field of the wrong type keeps the whole object.
	raw := SnapshotFromJSON([]byte(`{"session":"s","page_count":"x"}`))
	if raw.Session != "" || len(raw.Extra) != 2 {
		t.Fatalf("raw = %+v", raw)
	}
}
