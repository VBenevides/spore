package tui

import (
	"bytes"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	"encoding/json/jsontext"

	"github.com/VBenevides/spore/internal/protocol"
)

func TestToolCardShowsInputAndOutput(t *testing.T) {
	var view TranscriptView
	call := func(id, name, arguments, output string, failed bool) string {
		view.Apply("t", protocol.ToolStartedEvent{ID: id, Name: name, Arguments: jsontext.Value(arguments)})
		view.Apply("t", protocol.ToolFinishedEvent{ID: id, Output: output, IsError: failed})
		return view.Entries[len(view.Entries)-1].Text
	}
	for _, check := range []struct {
		name, arguments, output, want string
	}{
		{"browser_use", `{"action":"run","command":{"command":"navigate","url":"https://example.com"}}`, "ok",
			`browser_use · completed` + "\n" + `input: {"action":"run","command":{"command":"navigate","url":"https://example.com"}}` + "\noutput: ok"},
		// A call with only a command or a path shows it in the header.
		{"bash", `{"command":"ls -a"}`, "x", "bash $ ls -a · completed\noutput: x"},
		{"read", `{"path":"a.go","limit":5}`, "", `read a.go · completed` + "\n" + `input: {"path":"a.go","limit":5}` + "\n"},
		{"ask", `{}`, "0", "ask · completed\noutput: 0"},
	} {
		if got := call(check.name+check.output, check.name, check.arguments, check.output, false); got != check.want {
			t.Errorf("%s:\n%q\nwant\n%q", check.name, got, check.want)
		}
	}
	// Typed browser text stays off the screen.
	got := call("type", "browser_use", `{"action":"run","command":{"command":"type","selector":"#p","text":"hunter2"}}`, "ok", true)
	if strings.Contains(got, "hunter2") || !strings.Contains(got, `"[hidden]"`) || !strings.Contains(got, "#p") {
		t.Error(got)
	}
	got = call("script", "browser", `{"adapter":"a","commands":[{"command":"type","selector":"#p","text":"hunter2"}]}`, "ok", false)
	if strings.Contains(got, "hunter2") || !strings.Contains(got, `"[hidden]"`) {
		t.Error(got)
	}
	long := call("long", "search", `{"query":"`+strings.Repeat("é", 400)+`"}`, "found", false)
	input := strings.Split(long, "\n")[1]
	if want := 200 + len([]rune(protocol.InputLabel+"...")); len([]rune(input)) != want {
		t.Error(len([]rune(input)), input)
	}
}

func TestFoldedToolCardKeepsOutputBelowALongInput(t *testing.T) {
	section := Section{Kind: KindTool, Text: "TOOL search · completed\ninput: " + strings.Repeat("abc ", 200) +
		"\noutput: first\nsecond\nthird\nfourth\nfifth"}
	a, _ := testApp(t)
	a.state.View.Push("tool", section.Text)
	screen := a.text()
	for _, want := range []string{"input: abc", "output: first", "fourth", "more line"} {
		if !strings.Contains(screen, want) {
			t.Fatalf("missing %q\n%s", want, screen)
		}
	}
}

func TestFoldedToolCardShowsTheScreenshot(t *testing.T) {
	place := imagePlace{session: filepath.Join(t.TempDir(), "s1", "images")}
	if err := os.MkdirAll(place.session, 0o700); err != nil {
		t.Fatal(err)
	}
	var data bytes.Buffer
	picture := image.NewRGBA(image.Rect(0, 0, 40, 20))
	if err := png.Encode(&data, picture); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(place.session, "shot.png"), data.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
	label := "spore-session://s1/shot.png"
	var view TranscriptView
	view.Apply("t", protocol.ToolStartedEvent{ID: "c", Name: "browser_use", Arguments: jsontext.Value(`{"action":"run"}`)})
	view.Apply("t", protocol.ToolFinishedEvent{ID: "c", Output: `{"preview":"` + label + `"}`})
	entry := view.Entries[0]
	if len(entry.Images) != 1 || entry.Images[0] != label {
		t.Fatal(entry.Images)
	}
	render := func(images []string) int {
		section := Section{Kind: KindTool, Text: "TOOL " + entry.Text, Images: images}
		return len(RenderSection(section, RenderOptions{Width: 60, Theme: Theme{Mode: ColorTrueColor}, Images: &imageStore{later: func(work func() func()) {}}, place: place}).Lines)
	}
	if render(entry.Images) <= render(nil) {
		t.Fatal("no thumbnail in the folded card")
	}
	// The image is drawn once, below the header.
	section := Section{Kind: KindTool, Text: "TOOL " + entry.Text, Images: entry.Images}
	out := RenderSection(section, RenderOptions{Width: 60, Theme: Theme{Mode: ColorTrueColor},
		Images: &imageStore{later: func(work func() func()) {}}, place: place})
	if first := out.Lines[0].Text(); !strings.Contains(first, "browser_use") {
		t.Fatalf("header is not first: %q", first)
	}
}

// A model can send the browser command as quoted JSON.
func TestToolCardOfAQuotedBrowserCommand(t *testing.T) {
	var view TranscriptView
	for id, command := range []string{
		`"{\"command\": \"type\", \"selector\": \"#p\", \"text\": \"hunter2\"}"`,
		`"{\"command\": \"type\", \"text\": \"hunter2\""`,
	} {
		view.Apply("t", protocol.ToolStartedEvent{ID: strconv.Itoa(id), Name: "browser_use",
			Arguments: jsontext.Value(`{"action":"run","command":` + command + `}`)})
		text := view.Entries[id].Text
		if strings.Contains(text, "hunter2") || !strings.HasPrefix(text, "browser_use · running\ninput: ") || !strings.Contains(text, "[hidden]") {
			t.Error(text)
		}
	}
	quoted := jsontext.Value(`"{\"command\": \"wait\", \"milliseconds\": 2000}"`)
	if got := string(protocol.UnquoteCommand(quoted)); got != `{"command": "wait", "milliseconds": 2000}` {
		t.Error(got)
	}
}
