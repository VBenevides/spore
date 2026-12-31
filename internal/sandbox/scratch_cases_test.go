//go:build unix

package sandbox

import (
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/testutil"
)

func TestJobCapture(t *testing.T) {
	output, state := t.TempDir(), t.TempDir()
	job := func(name string) *Operation {
		return &Operation{Kind: OpManagedShell, Command: "true", TimeoutMS: 1000, Live: state + "/" + name}
	}
	prepare := func(operation *Operation) *jobCapture {
		capture, err := prepareJobCapture(operation, output)
		if err != nil || capture == nil {
			t.Error(capture, err)
			t.FailNow()
		}
		return capture
	}
	closeCapture := func(capture *jobCapture) {
		t.Helper()
		if err := capture.close(); err != nil {
			t.Error(err)
		}
	}
	empty := func() {
		if entries, err := os.ReadDir(output); err != nil || len(entries) != 0 {
			t.Error("a spool stays", entries, err)
		}
	}
	for _, operation := range []Operation{shellOp("true"), {Kind: OpManagedShell, Command: "true"}} {
		if capture, err := prepareJobCapture(&operation, output); capture != nil || err != nil {
			t.Error("a bridge", err)
		}
	}
	empty()

	operation := job("job")
	capture := prepare(operation)
	if !strings.HasPrefix(operation.Live, "/output/") || strings.HasPrefix(operation.Live, state) {
		t.Error(operation.Live)
	}
	put(t, capture.spool+"/capture.stdout", "before")
	put(t, capture.spool+"/capture.stderr", "diagnostic")
	// The job sees its output in the host file before it ends.
	finish := make(chan struct{})
	ended := make(chan error)
	go func() {
		_, err := capture.run(func() (Output, error) {
			<-finish
			return Output{}, ErrCancelled
		})
		ended <- err
	}()
	for deadline := time.Now().Add(5 * time.Second); contents(state+"/job.stdout") != "before" || contents(state+"/job.stderr") != "diagnostic"; time.Sleep(10 * time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal("no live output")
		}
	}
	if contents(state+"/job.stderr") != "diagnostic" {
		t.Error(contents(state + "/job.stderr"))
	}
	put(t, capture.spool+"/capture.stdout", "before after")
	close(finish)
	if err := <-ended; !errors.Is(err, ErrCancelled) || contents(state+"/job.stdout") != "before after" {
		t.Error(err, contents(state+"/job.stdout"))
	}
	closeCapture(capture)
	empty()

	// A link at the spool name cannot redirect the host read.
	put(t, state+"/private", "must not be copied")
	capture = prepare(job("linked"))
	path := capture.spool + "/capture.stdout"
	put(t, path, "original")
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(state+"/private", path); err != nil {
		t.Fatal(err)
	}
	if err := capture.sync(); err != nil || contents(state+"/linked.stdout") != "original" {
		t.Error(err, contents(state+"/linked.stdout"))
	}
	closeCapture(capture)
	if contents(state+"/private") != "must not be copied" {
		t.Error("changed")
	}

	capture = prepare(job("large"))
	if err := os.Truncate(capture.spool+"/capture.stdout", streamCeiling+1); err != nil {
		t.Fatal(err)
	}
	for range 2 {
		if err := capture.sync(); err != nil {
			t.Error(err)
		}
	}
	if info, err := os.Stat(state + "/large.stdout"); err != nil || info.Size() != streamCeiling {
		t.Error(info, err)
	}
	closeCapture(capture)
	if _, err := prepareJobCapture(job("missing/job"), output); err == nil {
		t.Error("an unwritable destination")
	}
	empty()

	var group sync.WaitGroup
	for _, name := range []string{"left", "right"} {
		group.Go(func() {
			capture := prepare(job(name))
			defer closeCapture(capture)
			put(t, capture.spool+"/capture.stdout", name)
			if err := capture.sync(); err != nil {
				t.Error(err)
			}
		})
	}
	group.Wait()
	if contents(state+"/left.stdout") != "left" || contents(state+"/right.stdout") != "right" {
		t.Error("the captures mixed")
	}
	empty()

	capture = prepare(job("closed"))
	if err := capture.streams[0].source.Close(); err != nil {
		t.Fatal(err)
	}
	if err := capture.close(); !errors.Is(err, os.ErrClosed) {
		t.Error("capture close lost the stream failure", err)
	}
	if _, err := capture.streams[1].destination.WriteString("closed"); !errors.Is(err, os.ErrClosed) {
		t.Error("capture close stopped before releasing the other streams", err)
	}
	empty()
}

func TestPrivateTmpDirectories(t *testing.T) {
	root := t.TempDir()
	path := root + "/" + privateTmpBase + "/sandbox_Abc12345"
	if err := ensurePrivateTmp(path); err != nil {
		t.Fatal(err)
	}
	if info, err := os.Stat(root + "/" + privateTmpBase); err != nil || info.Mode().Perm() != 0o700 {
		t.Error(info, err)
	}
	put(t, path+"/file", "x")
	if err := ensurePrivateTmp(path); err != nil || contents(path+"/file") != "x" {
		t.Error("the second call", err)
	}

	refuse := func(path, want string) {
		t.Helper()
		if err := ensurePrivateTmp(path); err == nil || !strings.Contains(err.Error(), want) {
			t.Error(err)
		}
	}
	open := t.TempDir()
	folder(t, open+"/"+privateTmpBase)
	testutil.Check(t, os.Chmod(open+"/"+privateTmpBase, 0o755))
	refuse(open+"/"+privateTmpBase+"/sandbox_A", "open to other users")
	linked, elsewhere := t.TempDir(), t.TempDir()
	if err := os.Symlink(elsewhere, linked+"/"+privateTmpBase); err != nil {
		t.Fatal(err)
	}
	refuse(linked+"/"+privateTmpBase+"/sandbox_A", "symbolic link")
	if entries, _ := os.ReadDir(elsewhere); len(entries) != 0 {
		t.Error("wrote through a link")
	}
	put(t, root+"/plain", "x")
	refuse(root+"/plain/"+privateTmpBase+"/sandbox_A", "not ")

	together := t.TempDir()
	var group sync.WaitGroup
	for index := range 8 {
		group.Go(func() {
			if err := ensurePrivateTmp(fmt.Sprintf("%s/%s/sandbox_S%d", together, privateTmpBase, index)); err != nil {
				t.Error(err)
			}
		})
	}
	group.Wait()
	if entries, _ := os.ReadDir(together + "/" + privateTmpBase); len(entries) != 8 {
		t.Error(len(entries))
	}

	for _, id := range []string{"a\\b", "x\x00y", "id with space"} {
		if ValidSessionID(id) {
			t.Error("accepted", id)
		}
	}
	if filesystemOf("/") == kindUnknown || filesystemOf("/definitely/not/here") != kindUnknown {
		t.Error("the probe")
	}
	if info, err := os.Stat("/dev/shm"); err == nil && info.IsDir() && filesystemOf("/dev/shm") != kindRAM {
		t.Error("/dev/shm is in memory")
	}
}

func TestScratchMeasureEdges(t *testing.T) {
	root := t.TempDir()
	gone, err := os.Create(root + "/gone")
	if err != nil {
		t.Fatal(err)
	}
	defer testutil.Close(t, gone)
	testutil.Write(t, gone, make([]byte, 2_000_000))
	testutil.Check(t, os.Remove(root+"/gone"))
	if used, _ := allocatedBytes([]string{root}, time.Second); used >= 100_000 {
		t.Error("an unlinked file counted", used)
	}
	for index := range 1000 {
		put(t, fmt.Sprintf("%s/f%d", root, index), "x")
	}
	if used, complete := allocatedBytes([]string{root}, 10*time.Second); !complete || used == 0 {
		t.Error(used, complete)
	}
	if _, complete := allocatedBytes([]string{root}, 0); complete {
		t.Error("the walk did not stop")
	}
	message := scratchMessage(12<<30, 10<<30, "/tmp/spore/sandbox_Abc12345")
	for _, part := range []string{"10.0 GiB", "12.0 GiB", "/tmp/spore/sandbox_Abc12345", "every 2 seconds", "sandbox_scratch_mb"} {
		if !strings.Contains(message, part) {
			t.Error(part, message)
		}
	}
	// A finished operation ends its watch and is not stopped.
	ctx := context.Background()
	guard := startScratchGuard(ctx, 1<<30, []string{root}, 5*time.Millisecond)
	time.Sleep(30 * time.Millisecond)
	if guard.ctx.Err() != nil {
		t.Error("stopped below the limit")
	}
	if _, err := guard.finish(ctx, Output{}, nil); err != nil {
		t.Error(err)
	}
}
