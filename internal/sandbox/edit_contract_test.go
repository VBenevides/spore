//go:build unix

package sandbox

import (
	"os"
	"strconv"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func single(version string, start, end int, old, new string) Operation {
	return Operation{Kind: OpVerifiedEdit, Path: "file", OldText: old, NewText: new, ExpectedSHA256: version, ReadStart: start, ReadEnd: end}
}

func batchOf(version string, start, end int, pairs ...string) Operation {
	operation := Operation{Kind: OpVerifiedEditBatch, Path: "file", ExpectedSHA256: version, ReadStart: start, ReadEnd: end}
	for i := 0; i < len(pairs); i += 2 {
		operation.Edits = append(operation.Edits, EditEntry{OldText: pairs[i], NewText: pairs[i+1]})
	}
	return operation
}

func editBox(t *testing.T, content string) (string, string, Environment) {
	t.Helper()
	root := t.TempDir()
	put(t, root+"/file", content)
	return root + "/file", digest([]byte(content)), hostEnvironment(t, Profile{Workspace: root, AllowUnsandboxed: true})
}

func apply(t *testing.T, environment Environment, operation Operation) {
	t.Helper()
	if _, err := exec1(environment, operation); err != nil {
		t.Fatal(err)
	}
}

// same avoids the print of a large content.
func same(t *testing.T, path, want string) {
	t.Helper()
	if got := contents(path); got != want {
		t.Errorf("%s: %d bytes %.80q, want %d bytes %.80q", path, len(got), got, len(want), want)
	}
}

func TestBatchEditContract(t *testing.T) {
	five := "alpha\nbeta\ngamma\ndelta\nepsilon\n"
	path, version, environment := editBox(t, five)
	apply(t, environment, batchOf(version, 1, 5, "gamma", "GAMMA", "alpha", "ALPHA"))
	same(t, path, "ALPHA\nbeta\nGAMMA\ndelta\nepsilon\n")

	ranged := func(start, end int, pairs ...string) Operation {
		operation := batchOf(digest([]byte(five)), start, end, pairs...)
		operation.ReadRanges = []ReadRange{{Start: 1, End: 2}, {Start: 4, End: 5}}
		return operation
	}
	path, _, environment = editBox(t, five)
	apply(t, environment, ranged(1, 5, "alpha", "ALPHA", "epsilon", "EPSILON"))
	same(t, path, "ALPHA\nbeta\ngamma\ndelta\nEPSILON\n")

	for name, c := range map[string]struct {
		content   string
		operation func(version string) Operation
		reasons   []string
	}{
		"out of range": {five, func(v string) Operation { return batchOf(v, 1, 2, "beta", "BETA", "delta", "DELTA") },
			[]string{"edit 2 of 2", "match lines 4-4", "read 1-9"}},
		"outside the ranges": {five, func(string) Operation { return ranged(1, 5, "gamma", "GAMMA") },
			[]string{"match lines 3-3", "Read-Ranges: 1-2, 4-5"}},
		"missing": {"alpha\nbeta\n", func(v string) Operation { return batchOf(v, 1, 2, "missing", "x") },
			[]string{"edit 1 of 1 old_text was not found"}},
		"ambiguous": {"dup\nkeep\ndup\n", func(v string) Operation { return batchOf(v, 1, 3, "dup", "x") },
			[]string{"edit 1 of 1 old_text matches 2 times", "lines 1-1, 3-3", "include more surrounding context"}},
		"overlap": {"alpha\nbeta\ngamma\ndelta\n", func(v string) Operation { return batchOf(v, 1, 4, "beta\ngamma", "B", "gamma\ndelta", "D") },
			[]string{"edit 2 of 2 overlaps edit 1 of 2", "merge the overlapping edits into one"}},
		"nested": {"alpha\nbeta\ngamma\ndelta\n", func(v string) Operation { return batchOf(v, 1, 4, "beta\ngamma\ndelta", "B", "gamma", "G") },
			[]string{"edit 2 of 2 overlaps edit 1 of 2"}},
		"stale":    {"alpha\nbeta\n", func(string) Operation { return batchOf(strings.Repeat("0", 64), 1, 2, "alpha", "A") }, []string{"file version changed"}},
		"no edit":  {"alpha\nbeta\n", func(v string) Operation { return batchOf(v, 1, 2) }, []string{"at least one edit"}},
		"no match": {"alpha\nbeta\n", func(v string) Operation { return batchOf(v, 1, 2, "", "x") }, []string{"empty old_text"}},
	} {
		path, version, environment := editBox(t, c.content)
		_, err := exec1(environment, c.operation(version))
		if err == nil {
			t.Error(name, "accepted")
			continue
		}
		for _, reason := range c.reasons {
			if !strings.Contains(err.Error(), reason) {
				t.Error(name, err)
			}
		}
		same(t, path, c.content)
	}
}

func TestEditsAcceptLargeContent(t *testing.T) {
	const cap = 16 * 1024 * 1024
	run := func(content string, operation func(version string) Operation, want string) {
		t.Helper()
		path, version, environment := editBox(t, content)
		apply(t, environment, operation(version))
		same(t, path, want)
		testutil.Check(t, environment.Shutdown())
	}
	batch := func(pairs ...string) func(string) Operation {
		return func(version string) Operation { return batchOf(version, 1, 1, pairs...) }
	}
	one := func(old, new string) func(string) Operation {
		return func(version string) Operation { return single(version, 1, 1, old, new) }
	}

	original := strings.Repeat("x", cap-26) + "needle" + strings.Repeat("y", 10)
	run(original, batch("needle", strings.Repeat("z", 30)), strings.Replace(original, "needle", strings.Repeat("z", 30), 1))

	for _, size := range []int{1024*1024 + 1, cap, cap + 1024*1024} {
		original := "needle!" + strings.Repeat("x", size-12) + "tail!"
		changed := strings.Replace(original, "needle!", "changed", 1)
		run(original, one("needle!", "changed"), changed)
		run(original, batch("needle!", "changed", "tail!", "TAIL!"), strings.Replace(changed, "tail!", "TAIL!", 1))
	}

	straddling := "needle" + strings.Repeat("x", cap-7) + "é"
	run(straddling, one("needle", "changed"), strings.Replace(straddling, "needle", "changed", 1))
	run(straddling, batch("needle", "changed"), strings.Replace(straddling, "needle", "changed", 1))

	below := "needle" + strings.Repeat("x", cap-11) + "tail"
	for _, replacement := range []string{"needlé", "needlé!"} {
		changed := strings.Replace(below, "needle", replacement, 1)
		run(below, one("needle", replacement), changed)
		run(below, batch("needle", replacement, "tail", "TAIL"), strings.Replace(changed, "tail", "TAIL", 1))
	}

	mib := strings.Repeat("x", 1024*1024+1)
	replacement := strings.Repeat("y", 1024*1024) + "é"
	run(mib, one(mib, replacement), replacement)
	run(mib, batch(mib, replacement), replacement)
	run("", func(string) Operation {
		return Operation{Kind: OpWrite, Path: "file", Content: replacement}
	}, replacement)

	var many strings.Builder
	var pairs []string
	for index := range 65 {
		number := strconv.Itoa(100 + index)
		many.WriteString("entry-" + number + "\n")
		pairs = append(pairs, "entry-"+number, "changed-"+number)
	}
	run(many.String(), func(version string) Operation { return batchOf(version, 1, 65, pairs...) },
		strings.ReplaceAll(many.String(), "entry-", "changed-"))
}

func TestEditsNeedVerifiedVersionsAndRanges(t *testing.T) {
	for _, backend := range []string{"none", "bubblewrap"} {
		t.Run(backend, func(t *testing.T) {
			if _, err := systemProgram("bwrap"); err != nil && backend == "bubblewrap" {
				t.Skip(err)
			}
			editContract(t, backend)
		})
	}
}

func editContract(t *testing.T, backend string) {
	root := t.TempDir()
	path, empty := root+"/file", root+"/empty"
	original := "first\r\nβ second\r\nthird\r\n"
	put(t, path, original)
	version := digest([]byte(original))
	environment := create(t, backend, Profile{Workspace: root, AllowUnsandboxed: true})
	deny := func(operation Operation, file, want string) {
		t.Helper()
		if _, err := exec1(environment, operation); err == nil {
			t.Error("accepted", operation.Kind, operation.Path)
		}
		same(t, file, want)
	}
	read := func(name, want string) {
		t.Helper()
		output, err := exec1(environment, Operation{Kind: OpRead, Path: name, Offset: 1, Limit: 200})
		if err != nil || output.Stdout != want {
			t.Error(name, output.Stdout, err)
		}
	}
	deny(single(strings.Repeat("0", 64), 1, 3, "first", "changed"), path, original)
	deny(single(version, 1, 1, "second", "changed"), path, original)
	deny(single(version, 1, 3, "", "changed"), path, original)
	deny(Operation{Kind: OpEdit, Path: "file", OldText: "first", NewText: "bad"}, path, original)
	apply(t, environment, single(version, 2, 2, "β second", "changed"))
	changed := "first\r\nchanged\r\nthird\r\n"
	same(t, path, changed)
	deny(single(version, 1, 3, "third", "changed"), path, changed)

	// An empty file accepts one insert with the range 1-0.
	insert := func(name, version string, start, end int) Operation {
		operation := single(version, start, end, "", "inserted\n")
		operation.Path = name
		return operation
	}
	put(t, empty, "")
	none := digest(nil)
	read("empty", "Version: "+none+"\nRead-Range: 1-0\n")
	deny(insert("empty", none, 2, 1), empty, "")
	apply(t, environment, insert("empty", none, 1, 0))
	same(t, empty, "inserted\n")
	put(t, empty, "external\n")
	deny(insert("empty", none, 1, 0), empty, "external\n")
	deny(insert("empty", digest([]byte("external\n")), 1, 1), empty, "external\n")

	for _, content := range []string{"content\n", "", "replacement\n"} {
		apply(t, environment, Operation{Kind: OpWrite, Path: "write-target", Content: content})
		same(t, root+"/write-target", content)
	}
	put(t, root+"/already-empty", "")
	apply(t, environment, Operation{Kind: OpWrite, Path: "already-empty"})
	same(t, root+"/already-empty", "")

	put(t, root+"/read-only", "")
	testutil.Check(t, os.Chmod(root+"/read-only", 0o444))
	read("read-only", "Version: "+none+"\nRead-Range: 1-0\n")
	deny(insert("read-only", none, 1, 0), root+"/read-only", "")
	testutil.Check(t, os.Chmod(root+"/read-only", 0o644))

	if err := os.Symlink("file", root+"/alias"); err != nil {
		t.Fatal(err)
	}
	alias := single(digest([]byte(changed)), 1, 3, "third", "changed")
	alias.Path = "alias"
	deny(alias, path, changed)
}
