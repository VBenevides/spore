package sandbox

import (
	"archive/zip"
	"bytes"
	"context"
	"errors"
	"fmt"
	"net"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/testutil"
)

// The test program is also the worker of the sandbox.
func TestMain(m *testing.M) {
	if len(os.Args) > 1 {
		switch os.Args[1] {
		case "--execution-worker":
			if err := WorkerMain(); err != nil {
				fmt.Fprint(os.Stderr, err)
				os.Exit(1)
			}
			os.Exit(0)
		case "--document-worker":
			os.Exit(documents.Main(os.Args[1:]))
		}
	}
	os.Exit(m.Run())
}

func fixture(t *testing.T) (workspace string, profile Profile) {
	t.Helper()
	root := t.TempDir()
	home := root + "/home"
	workspace = root + "/work"
	for _, directory := range []string{home + "/.ssh", workspace + "/sub", workspace + "/.git", root + "/scratch"} {
		if err := os.MkdirAll(directory, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	write(t, home+"/.ssh/id_rsa", "HOSTKEY", 0o600)
	write(t, workspace+"/a.txt", "one\ntwo\r\nthree", 0o600)
	write(t, workspace+"/sub/.env", "TOKEN=SECRET", 0o600)
	write(t, root+"/outside", "OUTSIDE", 0o600)
	if err := os.Symlink(root+"/outside", workspace+"/link"); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", home)
	return workspace, Profile{Workspace: workspace, Scratch: root + "/scratch"}
}

func create(t *testing.T, name string, profile Profile) Environment {
	t.Helper()
	backend, err := SelectBackendWithWorker(name, os.Args[0])
	if err != nil {
		t.Fatal(err)
	}
	if name == "bubblewrap" {
		if _, err := systemProgram("bwrap"); err != nil {
			t.Skip(err)
		}
	}
	environment, err := backend.Create(context.Background(), profile)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := environment.Shutdown(); err != nil {
			t.Error(err)
		}
	})
	return environment
}

func exec1(environment Environment, operation Operation) (Output, error) {
	return environment.Execute(context.Background(), operation)
}

func shellOp(command string) Operation {
	return Operation{Kind: OpShell, Command: command, TimeoutMS: 20_000}
}

func TestBackends(t *testing.T) {
	for _, name := range []string{"none", "bubblewrap"} {
		t.Run(name, func(t *testing.T) {
			workspace, profile := fixture(t)
			environment := create(t, name, profile)
			output, err := exec1(environment, Operation{Kind: OpRead, Path: workspace + "/a.txt", Offset: 1, Limit: 2})
			if err != nil || !strings.HasSuffix(output.Stdout, "Read-Range: 1-2\n1: one\n2: two\n") || !output.Truncated {
				t.Errorf("read: %q, %v", output.Stdout, err)
			}
			for _, path := range []string{"../outside", "link", "sub/.env", "/etc/hostname", " a.txt"} {
				output, err := exec1(environment, Operation{Kind: OpRead, Path: path, Offset: 1, Limit: 5})
				if err == nil {
					t.Errorf("read %s: %q", path, output.Stdout)
				}
			}
			if _, err := exec1(environment, Operation{Kind: OpWrite, Path: ".agent-work/plan/p.md", Content: "plan"}); err != nil {
				t.Error("write", err)
			}
			if data, _ := os.ReadFile(workspace + "/.agent-work/plan/p.md"); string(data) != "plan" {
				t.Errorf("written %q", data)
			}
			if _, err := exec1(environment, Operation{Kind: OpWrite, Path: "link", Content: "x"}); err == nil {
				t.Error("wrote through a link")
			}
			output, err = exec1(environment, Operation{Kind: OpReadBatch, Requests: []ReadRequest{{Path: "a.txt"}, {Path: "sub/.env"}}})
			// In the sandbox a mount hides the file, so the open fails there.
			refusal := map[string]string{"none": `"denied":true`, "bubblewrap": "Permission denied (os error 13)"}[name]
			if err != nil || strings.Count(output.Stdout, `"hash":"`) != 1 || !strings.Contains(output.Stdout, refusal) {
				t.Errorf("batch: %q, %v", output.Stdout, err)
			}
			output, err = exec1(environment, Operation{Kind: OpRead, Path: ".", Offset: 1, Limit: 20})
			if err != nil || !strings.Contains(output.Stdout, "link@\n") || !strings.Contains(output.Stdout, "sub/\n") {
				t.Errorf("list: %q, %v", output.Stdout, err)
			}
			output, err = exec1(environment, Operation{Kind: OpSearch, Path: ".", Query: "one", SearchKind: SearchText, Limit: 10})
			if err != nil || !strings.Contains(output.Stdout, `"a.txt"`) {
				t.Errorf("search: %q, %v", output.Stdout, err)
			}
			_, err = exec1(environment, Operation{Kind: OpASTSearch, Path: ".", Pattern: "", Language: "rust", Limit: 1})
			if err == nil || !strings.Contains(err.Error(), "invalid AST pattern") {
				t.Errorf("ast search validation: %v", err)
			}
			output, err = exec1(environment, Operation{Kind: OpInspect, Inspection: policy.Inspection{Kind: "pwd"}, TimeoutMS: 5000})
			if err != nil || strings.TrimSpace(output.Stdout) != environment.Workspace() {
				t.Errorf("pwd: %q, %v", output.Stdout, err)
			}
			edit := Operation{Kind: OpVerifiedEdit, Path: workspace + "/a.txt", OldText: "two", NewText: "2",
				ReadStart: 1, ReadEnd: 2}
			before, _ := os.ReadFile(workspace + "/a.txt")
			edit.ExpectedSHA256 = digest(before)
			output, err = exec1(environment, Operation{Kind: OpVerifiedEditFiles, Files: []Operation{edit}})
			if after, _ := os.ReadFile(workspace + "/a.txt"); err != nil || string(after) == string(before) {
				t.Errorf("edit: %+v, %v", output, err)
			}
			if _, err = exec1(environment, edit); err == nil || !strings.Contains(err.Error(), "file version changed") {
				t.Error("stale edit", err)
			}
			live := t.TempDir() + "/job"
			output, err = exec1(environment, Operation{Kind: OpManagedShell, Command: "echo out; echo err >&2", TimeoutMS: 20_000, Live: live})
			if err != nil || output.Stdout != "out\n" || output.Stderr != "err\n" {
				t.Errorf("job: %+v, %v", output, err)
			}
			if data, err := os.ReadFile(live + ".stdout"); string(data) != "out\n" {
				t.Errorf("live %q %v", data, err)
			}
			ctx, cancel := context.WithCancel(context.Background())
			time.AfterFunc(500*time.Millisecond, cancel)
			started := time.Now()
			if _, err := environment.Execute(ctx, shellOp("sleep 100 & sleep 100")); !errors.Is(err, ErrCancelled) || time.Since(started) > 15*time.Second {
				t.Error("cancel", err, time.Since(started))
			}
			testutil.Check(t, environment.Shutdown())
			if _, err := exec1(environment, shellOp("true")); !errors.Is(err, ErrDenied) {
				t.Error("after shutdown", err)
			}
		})
	}
}

func TestSandboxIsolation(t *testing.T) {
	workspace, profile := fixture(t)
	home := os.Getenv("HOME")
	root := strings.TrimSuffix(workspace, "/work")
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := listener.Close(); err != nil {
			t.Error(err)
		}
	})
	t.Setenv("OPENAI_API_KEY", "HOSTENV")
	profile.ScratchLimitMB = MinScratchMB
	environment := create(t, "bubblewrap", profile)
	_, port, _ := net.SplitHostPort(listener.Addr().String())
	output, err := exec1(environment, shellOp(
		"cat "+home+"/.ssh/id_rsa "+root+"/outside sub/.env link; env; "+
			"(echo x >/dev/tcp/127.0.0.1/"+port+") && echo NETWORK; "+
			"touch /usr/spore-probe && echo WROTE-USR; echo done"))
	if err != nil {
		t.Fatal(err)
	}
	for _, leak := range []string{"HOSTKEY", "OUTSIDE", "SECRET", "HOSTENV", "NETWORK\n", "WROTE-USR"} {
		if strings.Contains(output.Stdout, leak) {
			t.Error("leaked", leak)
		}
	}
	if !strings.HasSuffix(output.Stdout, "done\n") {
		t.Errorf("%q", output.Stdout)
	}
	_, err = exec1(environment, shellOp("head -c 100000000 /dev/zero >/output/big; sleep 15"))
	if err == nil || !strings.Contains(err.Error(), "sandbox_scratch_mb") {
		t.Error("scratch limit", err)
	}
	session, err := environment.CodeSession(RuntimeShell)
	if err != nil {
		t.Fatal(err)
	}
	defer session.Shutdown()
	result, err := session.Run(context.Background(), "cat "+root+"/outside; pwd", 20_000)
	if err != nil || result.Stdout != "/workspace\n" {
		t.Errorf("session: %+v, %v", result, err)
	}
}

// E5: a missing bwrap never runs the command on the host.
func TestMissingBubblewrap(t *testing.T) {
	workspace, profile := fixture(t)
	saved := sandboxSearchPath
	sandboxSearchPath = []string{t.TempDir()}
	defer func() { sandboxSearchPath = saved }()
	backend := NewBubblewrapBackend(os.Args[0])
	environment, err := backend.Create(context.Background(), profile)
	if err == nil || environment != nil || !strings.Contains(err.Error(), "bwrap was not found") {
		t.Error(environment, err)
	}
	prepared, err := backend.prepare(profile)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := prepared.Shutdown(); err != nil {
			t.Error(err)
		}
	})
	if _, err := exec1(prepared, shellOp("touch "+workspace+"/ran")); err == nil {
		t.Error("ran without bwrap")
	}
	if _, err := os.Stat(workspace + "/ran"); err == nil {
		t.Error("ran on the host")
	}
	if _, err := SelectBackendWithWorker("chroot", "x"); !errors.Is(err, ErrDenied) {
		t.Error(err)
	}
}

func TestCodeSession(t *testing.T) {
	_, profile := fixture(t)
	profile.AllowUnsandboxed = true
	environment := create(t, "none", profile)
	for _, runtime := range []Runtime{RuntimeShell, RuntimePython} {
		session, err := environment.CodeSession(runtime)
		if err != nil {
			t.Fatal(err)
		}
		code := map[Runtime]string{RuntimeShell: "x=4; echo $x", RuntimePython: "x=4\nprint(x)"}[runtime]
		for range 2 {
			output, err := session.Run(context.Background(), code, 20_000)
			if err != nil || output.Stdout != "4\n" {
				t.Errorf("%s: %+v, %v", runtime, output, err)
			}
		}
		large := map[Runtime]string{RuntimeShell: "head -c 1000000 /dev/zero | tr '\\0' a", RuntimePython: "print('a'*1000000)"}[runtime]
		output, err := session.Run(context.Background(), large, 20_000)
		if err != nil || !output.Truncated || len(output.Stdout) != maxSessionOutput {
			t.Errorf("%s: %d, %v", runtime, len(output.Stdout), err)
		}
		if _, err := session.Run(context.Background(), code, 1000); err == nil {
			t.Error("a truncated session continues")
		}
		session.Shutdown()
	}
	session, err := environment.CodeSession(RuntimeShell)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := session.Run(context.Background(), "sleep 100", 300); err == nil || !strings.Contains(err.Error(), "deadline") {
		t.Error(err)
	}
	other, _ := environment.CodeSession(RuntimeShell)
	if _, err := other.Run(context.Background(), "exit 3", 5000); err == nil || !strings.Contains(err.Error(), "exit status 3") {
		t.Error(err)
	}
}

// The agent socket and the public host keys reach the sandbox. No other
// descriptor does.
func TestSandboxSSHAndDownloads(t *testing.T) {
	workspace, profile := fixture(t)
	home := os.Getenv("HOME")
	write(t, home+"/.ssh/known_hosts", "host ssh-ed25519 YWJj comment\n", 0o600)
	// A socket path has a short limit.
	short, err := os.MkdirTemp("", "s")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.RemoveAll(short); err != nil {
			t.Error(err)
		}
	})
	listener, err := net.Listen("unix", short+"/agent")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := listener.Close(); err != nil {
			t.Error(err)
		}
	})
	download := strings.TrimSuffix(workspace, "/work") + "/downloads"
	if err := os.Mkdir(download, 0o700); err != nil {
		t.Fatal(err)
	}
	profile.SSHAgent, profile.DenyHome = short+"/agent", home
	profile.DownloadDir = download
	profile.Limits.CPUCores = 1
	environment := create(t, "bubblewrap", profile)
	output, err := exec1(environment, shellOp(
		`cat /etc/ssh/ssh_known_hosts; test -S "$SSH_AUTH_SOCK" && echo SOCKET; ls -l /proc/$$/fd; `+
			`grep Cpus_allowed_list /proc/self/status; `+
			`printf '#!/bin/sh\necho RAN\n' >`+download+`/run && chmod +x `+download+`/run; `+download+`/run; echo done`))
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"host ssh-ed25519 YWJj\n", "SOCKET\n", "done\n"} {
		if !strings.Contains(output.Stdout, want) {
			t.Error("missing", want, output.Stdout, output.Stderr)
		}
	}
	for _, unwanted := range []string{"comment", "RAN\n", " 3 -> ", " 4 -> "} {
		if strings.Contains(output.Stdout, unwanted) {
			t.Error("found", unwanted, output.Stdout)
		}
	}
	cpus, _ := currentCPUs()
	if !strings.Contains(output.Stdout, "Cpus_allowed_list:\t"+FormatCPUList(cpus[:1])+"\n") {
		t.Error("affinity", output.Stdout)
	}
}

func TestDocumentRead(t *testing.T) {
	workspace, profile := fixture(t)
	var data bytes.Buffer
	archive := zip.NewWriter(&data)
	for name, content := range map[string]string{
		"[Content_Types].xml": `<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`,
		"_rels/.rels":         `<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="r1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>`,
		"word/document.xml":   `<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>DOCTEXT</w:t></w:r></w:p></w:body></w:document>`,
	} {
		part, err := archive.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := part.Write([]byte(content)); err != nil {
			t.Fatal(err)
		}
	}
	if err := archive.Close(); err != nil {
		t.Fatal(err)
	}
	write(t, workspace+"/d.docx", data.String(), 0o600)
	for _, name := range []string{"none", "bubblewrap"} {
		environment := create(t, name, profile)
		for range 2 {
			output, err := exec1(environment, Operation{Kind: OpRead, Path: "d.docx", Offset: 1, Limit: 20})
			if err != nil || !strings.Contains(output.Stdout, "DOCTEXT") {
				t.Errorf("%s: %q, %v", name, output.Stdout, err)
			}
		}
	}
}
