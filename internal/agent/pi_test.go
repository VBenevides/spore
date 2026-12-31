package agent

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"testing"

	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/testutil"
)

func TestPiContractCopy(t *testing.T) {
	// Pin the reference bytes without requiring the retired workspace.
	const want = "c66f2f3050b9fc2b1428d1829122016fc3326459964d8a87d43c031d4e31e6d4"
	if got := fmt.Sprintf("%x", sha256.Sum256(piContractData)); got != want {
		t.Errorf("data/pi_contract.json: got %s, want %s", got, want)
	}
}

// The cases and answers come from the Rust crate. PI_CASES selects a larger
// set.
func TestPiOracle(t *testing.T) {
	path := "testdata/pi.jsonl"
	if other := os.Getenv("PI_CASES"); other != "" {
		path = other
	}
	file, err := os.Open(path)
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, file)
	scanner := bufio.NewScanner(file)
	scanner.Buffer(nil, 1<<26)
	count, failures := 0, 0
	for scanner.Scan() {
		var line struct {
			In struct {
				Messages jsontext.Value `json:"messages"`
				Text     string         `json:"text"`
				Repeat   int            `json:"repeat"`
				Keep     int            `json:"keep"`
				Output   int            `json:"output"`
				Summary  int            `json:"summary"`
				Cwd      string         `json:"cwd"`
				Tools    []string       `json:"tools"`
			} `json:"in"`
			Out map[string]jsontext.Value `json:"out"`
		}
		if err := json.Unmarshal(scanner.Bytes(), &line); err != nil {
			t.Fatal(err)
		}
		messages, ok := decodeMessages(line.In.Messages)
		if !ok {
			t.Fatal("messages")
		}
		count++
		text := string(bytes.Repeat([]byte(line.In.Text), line.In.Repeat))
		head, headCut := PiTruncate(text, false)
		tail, tailCut := PiTruncate(text, true)
		tokens := []int{}
		for _, message := range messages {
			tokens = append(tokens, EstimateTokens(message))
		}
		plan := func(c *Compaction) any {
			if c == nil {
				return nil
			}
			summaries := []string{"first", "second"}[:len(c.Requests)]
			return map[string]any{"cut": c.Cut, "requests": c.Requests, "view": c.Finish(messages, summaries)}
		}
		got := map[string]any{
			"head":   []any{head, headCut},
			"tail":   []any{tail, tailCut},
			"tokens": tokens,
			"auto":   plan(PrepareCompaction(messages, line.In.Keep, line.In.Output, line.In.Summary)),
			"manual": plan(PrepareManualCompaction(messages, line.In.Output, line.In.Summary)),
		}
		if line.In.Tools != nil {
			got["assets"] = PiAssets(line.In.Cwd, line.In.Tools)
		}
		for name, want := range line.Out {
			want = want.Clone()
			have := mustEncode(got[name])
			if err := errors.Join(want.Canonicalize(), have.Canonicalize()); err != nil {
				t.Fatal(err)
			}
			if string(have) != string(want) {
				if failures++; failures <= 3 {
					t.Errorf("case %d %s: got %.600s want %.600s", count, name, have, want)
				}
			}
		}
	}
	if scanner.Err() != nil || count == 0 || failures > 0 {
		t.Error(count, failures, scanner.Err())
	}
}

func TestSummaryReply(t *testing.T) {
	request := summaryRequest("x", 10)
	provider := models.NewScripted([]models.Step{{Reply: models.Reply{Text: "cut", Truncated: true}}, {Reply: models.Reply{Text: "done"}}})
	var usage []models.Usage
	reply, err := SummaryReply(t.Context(), provider, request, &usage)
	if err != nil || reply.Text != "done" || len(usage) != 2 {
		t.Error(reply, err, usage)
	}
	if _, err := SummaryReply(t.Context(), models.NewScripted(make([]models.Step, 2)), request, &usage); err == nil {
		t.Error("accepted an empty summary")
	}
	if got := WiderOutputCap(request, models.ModelInfo{OutputTokens: 15}); got != 15 {
		t.Error(got)
	}
}
