package models

import (
	"slices"
	"testing"
)

// Each call is named once, before the reply that holds its arguments ends.
func TestToolCallIsNamedBeforeItsArguments(t *testing.T) {
	provider := &HTTPProvider{kind: OpenAI}
	events := make(chan Event, 16)
	x := &exchange{parent: t.Context()}
	a := newAccumulator()
	var names []string
	for _, data := range []string{
		`{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"bash","arguments":""}}]}}]}`,
		`{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"com"}}]}}]}`,
		`{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"read","arguments":"{"}}]}}]}`,
	} {
		if err := provider.handleData(x, data, Request{}, a, events); err != nil {
			t.Fatal(err)
		}
		for len(events) > 0 {
			switch event := (<-events).(type) {
			case ToolCallNamedEvent:
				names = append(names, event.Name)
			case ToolCallReadyEvent:
				t.Fatal("ready before the arguments ended", event)
			}
		}
	}
	if !slices.Equal(names, []string{"bash", "read"}) {
		t.Fatal(names)
	}
}
