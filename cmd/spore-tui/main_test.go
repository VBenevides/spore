package main

import (
	"bufio"
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestEntryHelper(t *testing.T) {
	mode := os.Getenv("SPORE_ENTRY_TEST_HELPER")
	if mode == "" {
		return
	}
	os.Args = []string{"spore-tui", "--plain", "--server", os.Getenv("SPORE_ENTRY_TEST_SERVER")}
	if mode == "wait" {
		fmt.Println("ready")
	}
	main()
}
func TestEntryStalledInputSignal(t *testing.T) {
	exe, e := os.Executable()
	if e != nil {
		t.Fatal(e)
	}
	dir := t.TempDir()
	server := filepath.Join(dir, "server")
	marker := filepath.Join(dir, "spawned")
	if e = os.WriteFile(server, []byte("#!/bin/sh\nprintf started > \"$SPORE_ENTRY_TEST_MARKER\"\n"), 0700); e != nil {
		t.Fatal(e)
	}
	cmd := exec.Command(exe, "-test.run=^TestEntryHelper$")
	cmd.Env = append(os.Environ(), "SPORE_ENTRY_TEST_HELPER=wait", "SPORE_ENTRY_TEST_SERVER="+server, "SPORE_ENTRY_TEST_MARKER="+marker, "GORACE=atexit_sleep_ms=0")
	stdin, e := cmd.StdinPipe()
	if e != nil {
		t.Fatal(e)
	}
	defer func() {
		if err := stdin.Close(); err != nil && !errors.Is(err, os.ErrClosed) {
			t.Error(err)
		}
	}()
	stdout, e := cmd.StdoutPipe()
	if e != nil {
		t.Fatal(e)
	}
	if e = cmd.Start(); e != nil {
		t.Fatal(e)
	}
	defer func() {
		if cmd.ProcessState == nil {
			_ = cmd.Process.Kill()
			_ = cmd.Wait()
		}
	}()
	ready, e := bufio.NewReader(stdout).ReadString('\n')
	if e != nil || ready != "ready\n" {
		t.Fatal(ready, e)
	}
	time.Sleep(100 * time.Millisecond)
	if _, e = os.Stat(marker); !os.IsNotExist(e) {
		t.Fatal("server started before input validation", e)
	}
	if e = cmd.Process.Signal(syscall.SIGTERM); e != nil {
		t.Fatal(e)
	}
	done := make(chan error, 1)
	go func() { done <- cmd.Wait() }()
	select {
	case e := <-done:
		if e == nil {
			t.Fatal("signal succeeded unexpectedly")
		}
	case <-time.After(3 * time.Second):
		_ = cmd.Process.Kill()
		err := <-done
		t.Fatalf("SIGTERM did not interrupt stalled input: %v", err)
	}
}
func TestEntrySanitizesStartupError(t *testing.T) {
	exe, e := os.Executable()
	if e != nil {
		t.Fatal(e)
	}
	cmd := exec.Command(exe, "-test.run=^TestEntryHelper$")
	cmd.Env = append(os.Environ(), "SPORE_ENTRY_TEST_HELPER=error", "SPORE_ENTRY_TEST_SERVER=/missing/\x1b[31m", "GORACE=atexit_sleep_ms=0")
	cmd.Stdin = strings.NewReader("test")
	var out bytes.Buffer
	cmd.Stderr = &out
	if e = cmd.Run(); e == nil {
		t.Fatal("missing server unexpectedly ran")
	}
	if !strings.Contains(out.String(), "spore-tui:") || strings.ContainsRune(out.String(), '\x1b') {
		t.Fatal(out.String())
	}
}
