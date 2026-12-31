//go:build unix

package tools

import (
	"archive/zip"
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json/v2"
	"errors"
	"fmt"
	"net"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// documentFixtures takes the first good case of each format from the cases that
// the Rust parsers recorded.
func documentFixtures(t *testing.T) map[string][]byte {
	t.Helper()
	fixtures := map[string][]byte{}
	for _, format := range []string{"pdf", "docx", "xlsx", "xls", "xlsb", "ods"} {
		file, err := os.Open("../documents/testdata/" + format + ".jsonl")
		if err != nil {
			t.Fatal(err)
		}
		defer testutil.Close(t, file)
		scanner := bufio.NewScanner(file)
		scanner.Buffer(nil, 1<<24)
		for fixtures[format] == nil && scanner.Scan() {
			var c struct {
				Path string `json:"path"`
				Data string `json:"data"`
				Want struct {
					Ok *struct {
						Stdout string `json:"stdout"`
					} `json:"Ok"`
				} `json:"want"`
			}
			if err := json.Unmarshal(scanner.Bytes(), &c); err != nil {
				t.Fatal(err)
			}
			if c.Want.Ok != nil && strings.HasSuffix(c.Path, "."+format) {
				if fixtures[format], err = base64.StdEncoding.DecodeString(c.Data); err != nil {
					t.Fatal(err)
				}
			}
		}
		if fixtures[format] == nil {
			t.Fatal("no fixture", format)
		}
	}
	fixtures["xlsm"], fixtures["xlam"], fixtures["xla"] = fixtures["xlsx"], fixtures["xlsx"], fixtures["xls"]
	return fixtures
}

func documentBox(t *testing.T, backend sandbox.Backend, profile sandbox.Profile) sandbox.Environment {
	t.Helper()
	environment, err := backend.Create(context.Background(), profile)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { testutil.Check(t, environment.Shutdown()) })
	return environment
}

func direct(t *testing.T, root string) sandbox.Environment {
	return documentBox(t, &sandbox.DirectBackend{Worker: os.Args[0]}, sandbox.Profile{Workspace: root})
}

func readWindow(environment sandbox.Environment, path string, offset, limit int) (sandbox.Output, error) {
	return environment.Execute(context.Background(), sandbox.Operation{Kind: sandbox.OpRead, Path: path, Offset: offset, Limit: limit})
}

func readAll(t *testing.T, environment sandbox.Environment, path string) sandbox.Output {
	t.Helper()
	output, err := readWindow(environment, path, 1, 2000)
	if err != nil {
		t.Fatal(path, err)
	}
	return output
}

func putBytes(t *testing.T, path string, data []byte) {
	t.Helper()
	if err := os.WriteFile(path, data, 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestDocumentReadsAreEqualInEachBackend(t *testing.T) {
	root := t.TempDir()
	environment := direct(t, root)
	outputs := map[string]sandbox.Output{}
	for extension, data := range documentFixtures(t) {
		name := "é spaced ; literal." + extension
		putBytes(t, root+"/"+name, data)
		relative := readAll(t, environment, name)
		if absolute := readAll(t, environment, root+"/"+name); relative.Stdout != absolute.Stdout ||
			!strings.HasPrefix(relative.Stdout, "Document-Format:") {
			t.Error(extension, relative.Stdout)
		}
		if cached := readAll(t, environment, name); cached.Stdout != relative.Stdout {
			t.Error("cached", extension)
		}
		if after, _ := os.ReadFile(root + "/" + name); !bytes.Equal(after, data) {
			t.Error("changed", extension)
		}
		outputs[name] = relative
	}
	if entries, _ := os.ReadDir(root); len(entries) != 9 {
		t.Error("extra files", len(entries))
	}
	compare := func(t *testing.T, backend *sandbox.BubblewrapBackend) {
		boxed := documentBox(t, backend, sandbox.Profile{Workspace: root})
		for name, want := range outputs {
			for range 2 {
				if got := readAll(t, boxed, name); got != want {
					t.Error(name, got.Stdout)
				}
			}
		}
	}
	t.Run("bubblewrap", func(t *testing.T) {
		if _, err := exec.LookPath("bwrap"); err != nil {
			t.Skip(err)
		}
		compare(t, sandbox.NewBubblewrapBackend(os.Args[0]))
	})
	t.Run("docker", func(t *testing.T) {
		image := os.Getenv("SPORE_TEST_IMAGE")
		if image == "" {
			t.Skip("SPORE_TEST_IMAGE is not set")
		}
		backend := sandbox.NewBubblewrapBackend(os.Args[0])
		if err := backend.SetContainer("docker", image); err != nil {
			t.Fatal(err)
		}
		compare(t, backend)
	})
}

func TestExtractionNeverAuthorizesEdits(t *testing.T) {
	root := t.TempDir()
	environment := direct(t, root)
	tools := Builtins()
	for extension, data := range documentFixtures(t) {
		path := "file." + extension
		putBytes(t, root+"/"+path, data)
		arguments := fmt.Sprintf(`{"path":%q}`, path)
		if output := mustCall(t, tools, environment, "read", arguments); !strings.Contains(output, "Document-Format:") {
			t.Error(extension, output)
		}
		_, err := call(t, tools, environment, "edit", fmt.Sprintf(`{"path":%q,"old_text":"fixture","new_text":"changed"}`, path))
		if err == nil || !strings.Contains(err.Error(), "extracted documents do not authorize") {
			t.Error(extension, err)
		}
		if after, _ := os.ReadFile(root + "/" + path); !bytes.Equal(after, data) {
			t.Error("changed", extension)
		}
		mustCall(t, tools, environment, "write", fmt.Sprintf(`{"path":%q,"content":"explicit"}`, path))
		if after, _ := os.ReadFile(root + "/" + path); string(after) != "explicit" {
			t.Error("write", extension, string(after))
		}
	}
	putBytes(t, root+"/ordinary.txt", []byte("alpha\nbeta"))
	mustCall(t, tools, environment, "read", `{"path":"ordinary.txt"}`)
	mustCall(t, tools, environment, "edit", `{"path":"ordinary.txt","old_text":"beta","new_text":"BETA"}`)
	if after, _ := os.ReadFile(root + "/ordinary.txt"); string(after) != "alpha\nBETA" {
		t.Error(string(after))
	}
}

func docxWith(t *testing.T, text string) []byte {
	t.Helper()
	var out bytes.Buffer
	writer := zip.NewWriter(&out)
	for name, content := range map[string]string{
		"[Content_Types].xml": "<Types/>",
		"_rels/.rels":         "<Relationships/>",
		"word/document.xml":   "<w:document xmlns:w='w'><w:body><w:p><w:r><w:t>" + text + "</w:t></w:r></w:p></w:body></w:document>",
	} {
		member, err := writer.Create(name)
		if err == nil {
			_, err = member.Write([]byte(content))
		}
		if err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return out.Bytes()
}

func TestLongDocumentOutputContinues(t *testing.T) {
	root := t.TempDir()
	environment := direct(t, root)
	data := docxWith(t, strings.Repeat("éΩ", 30000))
	putBytes(t, root+"/long.docx", data)
	backend := readAll(t, environment, "long.docx")
	output := mustCall(t, Builtins(), environment, "read", `{"path":"long.docx","limit":2000}`)
	if rest, ok := strings.CutPrefix(output, "exit_code: 0\ntruncated: true\n"); !ok || rest != backend.Stdout {
		t.Error(output[:200])
	}
	if len(backend.Stdout) > 50*1024 || !backend.Truncated || !strings.Contains(output, fmt.Sprintf("Source-SHA256: %x", sha256.Sum256(data))) {
		t.Error(len(backend.Stdout), backend.Truncated)
	}
	_, after, found := strings.Cut(output, "\nNext-Offset: ")
	line, _, _ := strings.Cut(after, "\n")
	next, err := strconv.Atoi(line)
	if !found || err != nil {
		t.Fatal("no next offset", err)
	}
	continuation, err := readWindow(environment, "long.docx", next, 2000)
	if err != nil || !strings.Contains(continuation.Stdout, fmt.Sprintf("Extracted-Range: %d-", next)) || strings.Contains(continuation.Stdout, "Read-Range:") {
		t.Fatal(err)
	}
	for _, rendered := range []string{backend.Stdout, continuation.Stdout} {
		if !strings.Contains(rendered, "--- Section 1 ---") || strings.Contains(rendered, "[section ") || strings.Contains(rendered, fmt.Sprintf("\n%d:", next)) {
			t.Error(rendered[:200])
		}
	}
}

func TestDocumentAdmissionChecks(t *testing.T) {
	// Avoid an extra test-name directory in the length-limited Unix socket path.
	root, err := os.MkdirTemp("", "doc-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(root); err != nil {
			t.Error(err)
		}
	})
	outside := t.TempDir()
	environment := direct(t, root)
	data := documentFixtures(t)["docx"]
	putBytes(t, outside+"/outside.docx", data)
	if err := os.Symlink(outside+"/outside.docx", root+"/alias.docx"); err != nil {
		t.Fatal(err)
	}
	socket, err := net.Listen("unix", root+"/socket.docx")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, socket)
	for _, path := range []string{outside + "/outside.docx", "alias.docx", "socket.docx"} {
		if _, err := readWindow(environment, path, 1, 200); err == nil {
			t.Error("read", path)
		}
	}
	putBytes(t, root+"/huge.docx", nil)
	if err := os.Truncate(root+"/huge.docx", documents.MaxInputBytes+1); err != nil {
		t.Fatal(err)
	}
	if _, err := readWindow(environment, "huge.docx", 1, 200); err == nil || !strings.Contains(err.Error(), "64 MiB") {
		t.Error(err)
	}
	if output := readAll(t, environment, "."); !strings.Contains(output.Stdout, "Directory listing") {
		t.Error(output.Stdout)
	}
}

func TestDocumentWorkerFailsClosed(t *testing.T) {
	root := t.TempDir()
	data := documentFixtures(t)["pdf"]
	putBytes(t, root+"/file.pdf", data)
	putBytes(t, root+"/text.txt", []byte("ordinary"))
	environment := documentBox(t, &sandbox.DirectBackend{Worker: root + "/missing-worker"}, sandbox.Profile{Workspace: root})
	if output := readAll(t, environment, "text.txt"); !strings.HasPrefix(output.Stdout, "Version:") {
		t.Error(output.Stdout)
	}
	if _, err := readWindow(environment, "file.pdf", 1, 200); err == nil || !strings.Contains(err.Error(), "worker is unavailable") {
		t.Error(err)
	}
	failing := t.TempDir() + "/failed-worker"
	if err := os.WriteFile(failing, []byte("#!/bin/sh\nexit 7\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	// A failed sandbox worker stops the environment. The host parses nothing.
	_, err := sandbox.NewBubblewrapBackend(failing).Create(context.Background(), sandbox.Profile{Workspace: root})
	if err == nil || !strings.Contains(err.Error(), "sandbox worker failed") {
		t.Error(err)
	}
}

func TestDocumentReadsWaitForAdmissionAndCancel(t *testing.T) {
	root := t.TempDir()
	putBytes(t, root+"/file.pdf", documentFixtures(t)["pdf"])
	backends := map[string]sandbox.Backend{"none": &sandbox.DirectBackend{Worker: os.Args[0]}}
	if _, err := exec.LookPath("bwrap"); err == nil {
		backends["bubblewrap"] = sandbox.NewBubblewrapBackend(os.Args[0])
	}
	hold := func() func() {
		var releases []func()
		for range 2 {
			release, err := documents.Acquire(context.Background())
			if err != nil {
				t.Fatal(err)
			}
			releases = append(releases, release)
		}
		return func() {
			for _, release := range releases {
				release()
			}
		}
	}
	for name, backend := range backends {
		for _, shutdown := range []bool{false, true} {
			environment := documentBox(t, backend, sandbox.Profile{Workspace: root, NoDocumentCache: true})
			release := hold()
			ctx, cancel := context.WithCancel(context.Background())
			pending := make(chan error, 1)
			go func() {
				_, err := environment.Execute(ctx, sandbox.Operation{Kind: sandbox.OpRead, Path: "file.pdf", Offset: 1, Limit: 200})
				pending <- err
			}()
			select {
			case err := <-pending:
				t.Fatal(name, "the read passed admission", err)
			case <-time.After(100 * time.Millisecond):
			}
			stopped := make(chan error, 1)
			if shutdown {
				go func() { stopped <- environment.Shutdown() }()
			} else {
				cancel()
				stopped <- nil
			}
			select {
			case err := <-pending:
				if !errors.Is(err, sandbox.ErrCancelled) {
					t.Error(name, shutdown, err)
				}
			case <-time.After(5 * time.Second):
				t.Error(name, shutdown, "the read did not stop")
			}
			cancel()
			release()
			testutil.Check(t, <-stopped)
			if !shutdown {
				first := readAll(t, environment, "file.pdf")
				if second := readAll(t, environment, "file.pdf"); first != second {
					t.Error(name, "the reads differ")
				}
			}
		}
	}
}
