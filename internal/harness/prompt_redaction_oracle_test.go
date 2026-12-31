package harness

import (
	"encoding/json/v2"
	"fmt"
	"math/rand/v2"
	"strings"
	"testing"
)

func TestPromptRedactionGeneratedCasesMatchRust(t *testing.T) {
	oracle := startHarnessOracle(t)
	random := rand.New(rand.NewPCG(10, 782))
	names := []string{"api_key", "API_TOKEN", "secret", "password", "authorization", "client-secret", "unrelated", "OPENAI_API_KEY"}
	values := []string{"test-value", "abc def", "é🙂control\x01", "sk-abcdefghijklmno", "ghp_123456789abcdefghijklmnopqr", "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.signature", ""}
	for index := 0; index < 1024; index++ {
		name, value := names[random.IntN(len(names))], values[random.IntN(len(values))]
		var text string
		switch random.IntN(7) {
		case 0:
			text = fmt.Sprintf("%s=%s", name, value)
		case 1:
			text = fmt.Sprintf("%s: '%s'\n", name, value)
		case 2:
			text = fmt.Sprintf("  \"%s\": \"%s\",\n", name, value)
		case 3:
			text = "Bearer " + value + " trailing\n"
		case 4:
			text = "prefix " + value + " suffix\n"
		case 5:
			text = "-----BEGIN PRIVATE KEY-----\n" + value + "\n-----END PRIVATE KEY-----\nend"
		case 6:
			text = "## Heading\n" + name + " = " + value + "\r\nnext"
		}
		text = strings.Repeat(text, random.IntN(3)+1)
		var want string
		if err := json.Unmarshal(oracle.exchange(t, map[string]any{"op": "redact", "text": text}), &want); err != nil {
			t.Fatal(err)
		}
		if got := RedactPrompt(text); got != want {
			t.Fatalf("case %d Go %q Rust %q", index, got, want)
		}
	}
}
