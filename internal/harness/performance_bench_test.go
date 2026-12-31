package harness

import (
	"bufio"
	"bytes"
	"encoding/json/jsontext"
	"fmt"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

type performanceFixture struct {
	name     string
	turns    int
	text     string
	tools    bool
	metadata bool
	images   bool
}

var performanceFixtures = []performanceFixture{
	{name: "empty"},
	{name: "single", turns: 1, text: "one turn"},
	{name: "text", turns: 100, text: strings.Repeat("alpha beta gamma delta. ", 700)},
	{name: "tools", turns: 100, text: strings.Repeat("tool output\n", 1300), tools: true},
	{name: "unicode", turns: 100, text: strings.Repeat("界 e\u0301 👩‍💻 \t\n", 400)},
	{name: "large", turns: 1000, text: strings.Repeat("journal text ", 700)},
	{name: "metadata", turns: 30, text: "opaque provider fixture", metadata: true},
	{name: "images", turns: 30, text: "image fixture", images: true},
}

// performanceJournal writes synthetic records without provider or network calls.
func performanceJournal(tb testing.TB, fixture performanceFixture) string {
	tb.Helper()
	path := filepath.Join(tb.TempDir(), "Perf0001.jsonl")
	file, err := os.OpenFile(path, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		tb.Fatal(err)
	}
	writer := bufio.NewWriter(file)
	id := 0
	appendEntry := func(entry jsontext.Value) {
		tb.Helper()
		id++
		line, err := encodeJournalLine(id, entry)
		if err != nil {
			tb.Fatal(err)
		}
		if _, err = writer.Write(line); err != nil {
			tb.Fatal(err)
		}
	}
	appendEntry(mustJSON(map[string]any{"type": "session", "workspace": "/synthetic", "page_context_version": 1}))
	var imagePart models.ImagePart
	if fixture.images {
		var encoded bytes.Buffer
		if err := png.Encode(&encoded, image.NewRGBA(image.Rect(0, 0, 1, 1))); err != nil {
			tb.Fatal(err)
		}
		source := "fixture.png"
		imagePart, err = models.NewImagePart("image/png", encoded.Bytes(), &source)
		if err != nil {
			tb.Fatal(err)
		}
	}
	for index := range fixture.turns {
		user := models.UserMessage(fmt.Sprintf("prompt %d", index))
		if fixture.images {
			user.Images = []models.ImagePart{imagePart}
		}
		appendEntry(messageEntry("message", user))
		reply := models.AssistantText(fixture.text)
		if fixture.metadata {
			reply.ProviderData = mustJSON(map[string]any{"perf_payload": strings.Repeat("e", 32768)})
		}
		if fixture.tools {
			call := fmt.Sprintf("call-%d", index)
			reply.ToolCalls = []models.ToolCall{{ID: call, Name: "read", Arguments: jsontext.Value(`{"path":"fixture"}`)}}
			appendEntry(messageEntry("message", reply))
			appendEntry(messageEntry("tool_outcome", models.ToolMessage(call, fixture.text, false)))
			reply = models.AssistantText("complete")
		}
		appendEntry(messageEntry("message", reply))
	}
	if err := writer.Flush(); err != nil {
		tb.Fatal(err)
	}
	if err := file.Close(); err != nil {
		tb.Fatal(err)
	}
	return path
}

func TestPerformanceFixturesRestoreExpectedHistory(t *testing.T) {
	for _, fixture := range performanceFixtures {
		t.Run(fixture.name, func(t *testing.T) {
			path := performanceJournal(t, fixture)
			session, err := OpenSessionActive(path)
			must(t, err)
			defer testutil.Close(t, session)
			history, err := session.History()
			must(t, err)
			multiplier := 2
			if fixture.tools {
				multiplier = 4
			}
			if len(history) != multiplier*fixture.turns {
				t.Fatal("history size", len(history))
			}
			if fixture.images && (len(history[0].Images) != 1 || history[0].Images[0].Validate() != nil) {
				t.Fatal("image fixture lost its valid payload")
			}
			if fixture.metadata && !bytes.Contains(history[1].ProviderData, []byte(strings.Repeat("e", 32768))) {
				t.Fatal("provider metadata fixture changed")
			}
			if got := len(IndexPagesWithArchive(session.Records(), session.Archive())); got != fixture.turns {
				t.Fatal("page count", got)
			}
		})
	}
}

func BenchmarkSessionResume(b *testing.B) {
	for _, fixture := range performanceFixtures {
		b.Run(fixture.name, func(b *testing.B) {
			path := performanceJournal(b, fixture)
			info, err := os.Stat(path)
			if err != nil {
				b.Fatal(err)
			}
			b.SetBytes(info.Size())
			b.ReportAllocs()
			b.ResetTimer()
			for b.Loop() {
				session, err := OpenSessionActive(path)
				if err != nil {
					b.Fatal(err)
				}
				history, err := session.History()
				if err != nil {
					b.Fatal(err)
				}
				pages := IndexPagesWithArchive(session.Records(), session.Archive())
				multiplier := 2
				if fixture.tools {
					multiplier = 4
				}
				if len(history) != multiplier*fixture.turns || len(pages) != fixture.turns {
					b.Fatal("fixture changed")
				}
				if err := session.Close(); err != nil {
					b.Fatal(err)
				}
			}
		})
	}
}

func BenchmarkJournalFieldLookup(b *testing.B) {
	record := mustJSON(map[string]any{"type": "message", "message": models.AssistantText(strings.Repeat("large string\n", 8000))})
	b.ReportAllocs()
	b.SetBytes(int64(len(record)))
	for b.Loop() {
		if recordKind(record) != "message" || recordRole(record) != "assistant" {
			b.Fatal("metadata changed")
		}
	}
}
