package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
)

func TestDeferredComputerUseIncludesPublicProgressGuidance(t *testing.T) {
	tool, _, _ := fakeDesktop(t)
	configured, err := ConfigureToolDiscovery([]agent.Tool{tool}, []string{"computer_use"}, nil)
	must(t, err)
	result, err := configured[1].Execute(t.Context(), jsontext.Value(`{"type":"Tool","load":"computer_use"}`), nil)
	must(t, err)
	var definition models.ToolDefinition
	must(t, json.Unmarshal([]byte(result), &definition))
	for _, want := range []string{
		"Before each action, give a brief public action summary",
		"report the relevant result",
		"state the next step or that the task is complete",
		"If no image is available, say so",
		"Window-title metadata alone does not prove",
	} {
		if !strings.Contains(definition.Description, want) {
			t.Errorf("loaded tool lacks guidance %q", want)
		}
	}
}
