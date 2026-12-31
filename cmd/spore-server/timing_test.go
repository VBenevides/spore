package main

import (
	"bufio"
	"io"
	"regexp"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestTimingReportOnlyWhenProfiling(t *testing.T) {
	serve := func(t *testing.T, timing string) string {
		c := newCLI(t)
		if timing != "" {
			c.env = []string{"SPORE_UI_TIMING=" + timing}
		}
		script := write(t, c.root+"/script.json", "[]")
		requests := `{"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}` + "\n"
		got := c.ok(c.run(requests, "--script", script, "--backend", "none",
			"--workspace", c.workspace, "--state-dir", c.state))
		return got.stderr
	}
	for _, off := range []string{"", "0"} {
		if errors := serve(t, off); strings.Contains(errors, "server timing:") {
			t.Fatal(errors)
		}
	}
	// The line holds only names and numbers.
	line := regexp.MustCompile(`(?m)^server timing: loop_longest_ms=[0-9.]+ secret_scans=[0-9]+ secret_scan_total_ms=[0-9.]+ secret_scan_longest_ms=[0-9.]+ content_cache_hits=[0-9]+$`)
	if errors := serve(t, "1"); !line.MatchString(errors) {
		t.Fatal(errors)
	}
}

func TestRepeatedSearchCountsACacheHit(t *testing.T) {
	c := newCLI(t)
	c.env = []string{"SPORE_UI_TIMING=1"}
	write(t, c.workspace+"/notes.txt", "needle\n")
	step := `{"reply":{"text":"","usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"tool_use","tool_calls":[{"id":"ID","name":"search","arguments":{"path":".","query":"needle"}}]}}`
	done := `{"reply":{"text":"done","tool_calls":[],"usage":{"input_tokens":0,"output_tokens":0},"stop_reason":"stop"}}`
	script := write(t, c.root+"/script.json",
		"["+strings.Replace(step, "ID", "one", 1)+","+strings.Replace(step, "ID", "two", 1)+","+done+"]")
	command := c.command("--script", script, "--backend", "none", "--no-delegate",
		"--workspace", c.workspace, "--state-dir", c.state)
	var errors strings.Builder
	command.Stderr = &errors
	input, err := command.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	stdout, err := command.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	defer testutil.Call(t, command.Process.Kill)
	_, _ = io.WriteString(input, `{"jsonrpc":"2.0","id":"init","method":"initialize","params":{"version":1}}`+"\n"+
		`{"jsonrpc":"2.0","id":"go","method":"prompt","params":{"text":"find it"}}`+"\n")
	output := bufio.NewReader(stdout)
	for {
		line, err := output.ReadString('\n')
		if err != nil {
			t.Fatal(err, errors.String())
		}
		if strings.Contains(line, `"turn_finished"`) {
			break
		}
	}
	_ = input.Close()
	_, _ = io.Copy(io.Discard, output)
	if err := command.Wait(); err != nil {
		t.Fatal(err, errors.String())
	}
	match := regexp.MustCompile(`(?m)^server timing: .* content_cache_hits=([0-9]+)$`).FindStringSubmatch(errors.String())
	if match == nil {
		t.Fatal(errors.String())
	}
	if hits, _ := strconv.Atoi(match[1]); hits < 1 || strings.Contains(match[0], "needle") {
		t.Fatal(match[0])
	}
}
