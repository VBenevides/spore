package protocol

import (
	"encoding/json/v2"
	"os"
	"strings"
	"testing"
)

// The files in testdata hold one input line and then the Rust result.
// rustWording maps a Rust result to the Go error string, which differs from it
// on purpose.
var rustWording = strings.NewReplacer(
	`"Usage: /api-proxy`, `"usage: /api-proxy`,
	`"Use name=value`, `"use name=value`,
	`"Unknown API proxy setting"`, `"unknown API proxy setting"`,
	`"Invalid API proxy setting"`, `"invalid API proxy setting"`,
	`"Duplicate API proxy setting"`, `"duplicate API proxy setting"`)

func fixtures(t *testing.T, name string, run func(string) (string, error)) {
	data, err := os.ReadFile("testdata/" + name)
	if err != nil {
		t.Fatal(err)
	}
	lines := strings.Split(strings.TrimSuffix(string(data), "\n"), "\n")
	for i := 0; i+1 < len(lines); i += 2 {
		input, want := lines[i], rustWording.Replace(lines[i+1])
		got, err := run(input)
		if err != nil {
			got = "ERR"
			// Rust reports its own JSON errors with other words.
			if strings.HasPrefix(want, "ERR invalid protocol request") {
				got = "ERR " + err.Error()
			}
		}
		if got != want {
			t.Errorf("input %s\n got %s\nwant %s\nerr %v", input, got, want, err)
		}
	}
}

func TestRequestsMatchRust(t *testing.T) {
	fixtures(t, "requests.txt", func(input string) (string, error) {
		request, err := DecodeRequest([]byte(input))
		if err != nil {
			return "", err
		}
		data, err := Encode(request)
		return string(data), err
	})
}

func TestEventsMatchRust(t *testing.T) {
	fixtures(t, "events.txt", func(input string) (string, error) {
		var event Event
		if err := json.Unmarshal([]byte(input), &event); err != nil {
			return "", err
		}
		data, err := Notification(event)
		return string(data), err
	})
}

func TestEveryCommandHasAFixture(t *testing.T) {
	data, err := os.ReadFile("testdata/requests.txt")
	if err != nil {
		t.Fatal(err)
	}
	for method := range commands {
		if !strings.Contains(string(data), `"method":"`+method+`"`) {
			t.Error("no fixture for", method)
		}
	}
	data_, err := os.ReadFile("testdata/events.txt")
	if err != nil {
		t.Fatal(err)
	}
	for name := range events {
		if !strings.Contains(string(data_), `"event":"`+name+`"`) {
			t.Error("no fixture for", name)
		}
	}
}

func TestEncodeReplacesInvalidUTF8(t *testing.T) {
	got, err := Notification(Event{Kind: NoticeEvent{Message: "a\xffb"}})
	if err != nil || !strings.Contains(string(got), "a\ufffdb") {
		t.Fatal(string(got), err)
	}
}
