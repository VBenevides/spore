package documents

import (
	"archive/zip"
	"bufio"
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json/v2"
	"errors"
	"os"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"
)

// The test binary is its own worker.
func TestMain(m *testing.M) {
	if i := slices.Index(os.Args, "--document-worker"); i >= 0 {
		os.Exit(testWorker(os.Args[i-1], os.Args[i:]))
	}
	os.Exit(m.Run())
}

// testWorker is the real worker, or a faulty one. The word before
// --document-worker selects the fault.
func testWorker(mode string, arguments []string) int {
	switch mode {
	case "panic":
		extractors[DOCX] = func([]byte) (*Lines, error) { panic("private document text") }
	case "crash":
		extractors[DOCX] = func([]byte) (*Lines, error) {
			go panic("private document text")
			select {}
		}
	case "memory":
		extractors[DOCX] = func([]byte) (*Lines, error) {
			var held [][]byte
			for len(held) < 48 {
				block := make([]byte, 64<<20)
				for i := 0; i < len(block); i += 4096 {
					block[i] = 1
				}
				held = append(held, block)
			}
			// 3 GiB were allocated. The limit did not work.
			return &Lines{Rows: []string{strconv.Itoa(len(held))}}, nil
		}
	case "hang":
		time.Sleep(time.Minute)
	case "noise":
		if _, err := os.Stdout.WriteString("private password document text"); err != nil {
			return 1
		}
		return 0
	case "flood":
		if _, err := os.Stdout.Write(make([]byte, 600_000)); err != nil {
			return 1
		}
		return 0
	case "exit":
		return 7
	}
	return Main(arguments)
}

func command(mode string) Command {
	return func(ctx context.Context, arguments []string) (*exec.Cmd, error) {
		return exec.CommandContext(ctx, os.Args[0], append([]string{mode}, arguments...)...), nil
	}
}

// docxFixture is the first successful case.
func docxFixture(t *testing.T) []byte {
	data, err := base64.StdEncoding.DecodeString(rustCases(t, "docx.jsonl")[0].Data)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

// E3 and E4: a faulty worker gives a named error and the host continues.
func TestWorkerFaults(t *testing.T) {
	request := Request{Data: docxFixture(t), Path: "a.docx", Offset: 1, Limit: 10}
	for mode, want := range map[string]error{"ok": nil, "panic": ErrWorkerFailed, "crash": ErrWorkerFailed,
		"memory": ErrWorkerFailed, "noise": ErrWorkerFailed, "exit": ErrWorkerFailed, "flood": ErrOutputBudget,
		"hang": ErrDeadline} {
		deadline := 20 * time.Second
		if mode == "hang" {
			deadline = 200 * time.Millisecond
		}
		output, _, err := run(context.Background(), command(mode), request, deadline, false)
		if !errors.Is(err, want) {
			t.Errorf("%s: %v %.80q", mode, err, output.Stdout)
		}
	}
	ctx, cancel := context.WithCancel(context.Background())
	time.AfterFunc(100*time.Millisecond, cancel)
	if _, err := Run(ctx, command("hang"), request); err != ErrCancelled {
		t.Error(err)
	}
	missing := func(ctx context.Context, _ []string) (*exec.Cmd, error) {
		return exec.CommandContext(ctx, "/missing/worker"), nil
	}
	if _, err := Run(context.Background(), missing, request); err != ErrWorkerUnavailable {
		t.Error(err)
	}
}

func TestAdmission(t *testing.T) {
	first, err := Acquire(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	second, err := Acquire(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Millisecond)
	defer cancel()
	if _, err := Acquire(ctx); err != ErrCancelled {
		t.Error(err)
	}
	first()
	second()
}

func TestCache(t *testing.T) {
	directory := t.TempDir()
	data := docxFixture(t)
	read := func(mode string, data []byte, limit int64) error {
		_, err := runCached(context.Background(), command(mode), Request{data, "a.docx", 1, 1}, directory, limit)
		return err
	}
	if err := read("exit", data, maxCacheBytes); err != ErrWorkerFailed {
		t.Fatal(err)
	}
	if entries, _ := os.ReadDir(directory); len(entries) != 0 {
		t.Fatal("a failure was stored")
	}
	if err := read("ok", data, maxCacheBytes); err != nil {
		t.Fatal(err)
	}
	// A hit starts no worker.
	if err := read("exit", data, maxCacheBytes); err != nil {
		t.Fatal(err)
	}
	entries, _ := os.ReadDir(directory)
	info, _ := entries[0].Info()
	// Bytes after the end of an archive change the hash only.
	other := append(slices.Clone(data), 0)
	if err := read("exit", other, maxCacheBytes); err != ErrWorkerFailed {
		t.Fatal("a changed file used the cache", err)
	}
	time.Sleep(20 * time.Millisecond)
	if err := read("ok", other, info.Size()); err != nil {
		t.Fatal(err)
	}
	if entries, _ := os.ReadDir(directory); len(entries) != 1 {
		t.Error("entries", len(entries))
	}
	if err := read("exit", data, maxCacheBytes); err != ErrWorkerFailed {
		t.Error("the old entry stayed", err)
	}
}

func TestCacheWriteFailureKeepsExtractionAndCleansTemporaryFile(t *testing.T) {
	directory := t.TempDir()
	request := Request{Data: docxFixture(t), Path: "a.docx", Offset: 1, Limit: 1}
	key := cacheKey(request.Data, request.Path)
	if err := os.Mkdir(directory+"/"+key, 0o700); err != nil {
		t.Fatal(err)
	}
	output, err := RunCached(t.Context(), command("ok"), request, directory)
	if err != nil || output.Stdout == "" {
		t.Fatal("cache failure discarded the extraction", output, err)
	}
	if err := store(directory, key, &extraction{}, maxCacheBytes); err == nil {
		t.Fatal("cache store did not report the replacement failure")
	}
	entries, err := os.ReadDir(directory)
	if err != nil || len(entries) != 1 || entries[0].Name() != key || !entries[0].IsDir() {
		t.Fatal("failed cache write left temporary files or changed the destination", entries, err)
	}
}

func TestBudgets(t *testing.T) {
	var archive bytes.Buffer
	writer := zip.NewWriter(&archive)
	for _, name := range []string{"a", "b"} {
		member, err := writer.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := member.Write([]byte("1234")); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	for budget, want := range map[zipBudget]error{{2, 4, 8}: nil, {1, 4, 8}: ErrMemberCount,
		{2, 3, 8}: ErrMemberBudget, {2, 4, 7}: ErrExpansionBudget} {
		if _, err := openPackage(archive.Bytes(), budget); !errors.Is(err, want) {
			t.Error(budget, err)
		}
	}
	// A declared size smaller than the content is refused.
	forged := slices.Clone(archive.Bytes())
	central := bytes.Index(forged, []byte("PK\x01\x02"))
	forged[central+24] = 1
	if _, err := openPackage(forged, zipLimits); err == nil {
		t.Error("a false size passed")
	}
	if CheckInputSize(MaxInputBytes) != nil || CheckInputSize(MaxInputBytes+1) != ErrInputBudget {
		t.Error("input boundary")
	}
}

type rustResult struct {
	Ok  *Output `json:"Ok"`
	Err Error   `json:"Err"`
}

type rustCase struct {
	Name   string     `json:"name"`
	Path   string     `json:"path"`
	Offset int        `json:"offset"`
	Limit  int        `json:"limit"`
	Data   string     `json:"data"`
	Want   rustResult `json:"want"`
}

func rustCases(t *testing.T, name string) []rustCase {
	file, err := os.Open("testdata/" + name)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := file.Close(); err != nil {
			t.Error(err)
		}
	})
	scanner := bufio.NewScanner(file)
	scanner.Buffer(nil, 1<<24)
	var cases []rustCase
	for scanner.Scan() {
		var c rustCase
		if err := json.Unmarshal(scanner.Bytes(), &c); err != nil {
			t.Fatal(err)
		}
		cases = append(cases, c)
	}
	return cases
}

func compare(t *testing.T, name string) {
	failures := 0
	for _, c := range rustCases(t, name) {
		data, err := base64.StdEncoding.DecodeString(c.Data)
		if err != nil {
			t.Fatal(err)
		}
		reply := work([]string{"--document-worker", c.Path, strconv.Itoa(c.Offset), strconv.Itoa(c.Limit)}, bytes.NewReader(data))
		var got, want string
		if reply.Result.Ok != nil {
			got = reply.Result.Ok.Stdout
		}
		if c.Want.Ok != nil {
			want = c.Want.Ok.Stdout
		}
		if got != want || reply.Result.Err != c.Want.Err {
			at := 0
			for at < len(got) && at < len(want) && got[at] == want[at] {
				at++
			}
			from := max(at-200, 0)
			t.Errorf("%s: error %q want %q\n got %q\nwant %q", c.Name, string(reply.Result.Err), string(c.Want.Err),
				got[from:min(at+100, len(got))], want[from:min(at+100, len(want))])
			if failures++; failures == 5 {
				return
			}
		}
	}
}

func TestDocxMatchesRust(t *testing.T) { compare(t, "docx.jsonl") }
func TestPDFMatchesRust(t *testing.T)  { compare(t, "pdf.jsonl") }
func TestXLSXMatchesRust(t *testing.T) { compare(t, "xlsx.jsonl") }
func TestODSMatchesRust(t *testing.T)  { compare(t, "ods.jsonl") }

func TestXLSBMatchesRust(t *testing.T) { compare(t, "xlsb.jsonl") }
func TestXLSMatchesRust(t *testing.T)  { compare(t, "xls.jsonl") }

// The Rust release showed text with replacement characters here. This release
// cannot decode such bytes in the same way, so it does not show them.
func TestUncertainCodePageText(t *testing.T) {
	for page, text := range map[uint16][]byte{932: {0x82}, 936: {0x81, 0x30}, 54936: {0xd6, 0xd0}, 50220: {0x0e}} {
		decoder := codePages[page]
		var out strings.Builder
		decoder.read(&out, text, len(text), nil)
		if !decoder.failed {
			t.Errorf("page %d shows %q", page, out.String())
		}
	}
}

func TestWorkerEnvironmentIsPrivate(t *testing.T) {
	t.Setenv("SPORE_PRIVATE", "value")
	command := func(ctx context.Context, _ []string) (*exec.Cmd, error) {
		return exec.CommandContext(ctx, "/bin/sh", "-c",
			`printf '{"result":{"Ok":{"stdout":"%s:%s","truncated":false}}}' "$PWD" "$SPORE_PRIVATE"`), nil
	}
	output, err := Run(context.Background(), command, Request{Path: "a.pdf", Offset: 1, Limit: 1})
	if err != nil {
		t.Fatal(err)
	}
	directory, value, _ := strings.Cut(output.Stdout, ":")
	if _, err := os.Stat(directory); value != "" || !os.IsNotExist(err) {
		t.Errorf("directory %q, value %q, stat error %v", directory, value, err)
	}
}
