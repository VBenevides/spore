package secrets_test

import (
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/harness/secrets"
	"github.com/VBenevides/spore/internal/models"
)

// A secret that is found after its message was encoded leaves the next request.
func TestNewSecretLeavesAKeptMessage(t *testing.T) {
	const secret = "sk-late-4815162342-abcdefgh"
	provider, err := models.NewHTTPProvider(models.Compatible, "m", models.NewSecret("k"), "http://127.0.0.1:1/v1/chat/completions", "")
	if err != nil {
		t.Fatal(err)
	}
	filter := secrets.NewFilter(t.TempDir(), t.TempDir())
	body := func() string {
		t.Helper()
		request, err := filter.Refreshed().Request(models.Request{MaxOutputTokens: 1,
			Messages: []models.Message{models.UserMessage("the key is " + secret), models.AssistantText("noted")}})
		if err != nil {
			t.Fatal(err)
		}
		data, err := provider.Payload(request)
		if err != nil {
			t.Fatal(err)
		}
		return string(data)
	}
	if !strings.Contains(body(), secret) {
		t.Fatal("the first request must hold the value")
	}
	t.Setenv("LATE_API_KEY", secret)
	if after := body(); strings.Contains(after, secret) {
		t.Fatal("the request holds the secret", after)
	}
}
