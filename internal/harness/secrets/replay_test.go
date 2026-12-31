package secrets

import (
	"encoding/json/jsontext"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func TestReplayKeepsProviderIdentifiers(t *testing.T) {
	const secret = "hunter-value"
	data := `{"provider":"codex","items":[` +
		`{"type":"function_call","call_id":"call_hunter-value","arguments":"hunter-value"},` +
		`{"type":"reasoning","encrypted_content":"x-hunter-value","summary":["hunter-value"]},` +
		`{"type":"tool_use","id":"toolu_hunter-value","input":{"id":"hunter-value"}}]}`
	request, err := snapshot(t, secret).Request(models.Request{Messages: []models.Message{{Role: "assistant", ProviderData: jsontext.Value(data)}}})
	if err != nil {
		t.Fatal(err)
	}
	got := string(request.Messages[0].ProviderData)
	for _, kept := range []string{"call_hunter-value", "x-hunter-value", "toolu_hunter-value"} {
		if !strings.Contains(got, kept) {
			t.Error("changed", kept, got)
		}
	}
	// The arguments, the summary and the tool input are masked.
	for _, kept := range []string{"call_", "x-", "toolu_"} {
		got = strings.ReplaceAll(got, kept+secret, "")
	}
	if strings.Contains(got, secret) {
		t.Error("not masked", got)
	}
}
