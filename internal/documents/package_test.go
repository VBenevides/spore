package documents

import (
	"archive/zip"
	"bytes"
	"encoding/binary"
	"errors"
	"io/fs"
	"strconv"
	"strings"
	"testing"
)

// zipOf stores each name with its own name as content, or with a given value.
func zipOf(t *testing.T, parts ...[2]string) []byte {
	t.Helper()
	var out bytes.Buffer
	writer := zip.NewWriter(&out)
	for _, part := range parts {
		file, err := writer.Create(part[0])
		if err == nil && !strings.HasSuffix(part[0], "/") {
			_, err = file.Write([]byte(part[1]))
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

func TestHostilePackagesAreRefused(t *testing.T) {
	open := func(data []byte) error { _, err := openPackage(data, zipLimits); return err }
	for _, name := range []string{"../a", "/a", "a/../b", `a\b`, "C:a", "a//b", "./a"} {
		if open(zipOf(t, [2]string{name, "x"})) == nil {
			t.Error("accepted member", name)
		}
	}
	for _, names := range [][]string{{"a", "a/b"}, {"a/b", "a"}} {
		if open(zipOf(t, [2]string{names[0], "x"}, [2]string{names[1], "y"})) == nil {
			t.Error("accepted file and directory", names)
		}
	}
	for _, names := range [][]string{{"a/", "a/b", "a/c/d"}, {"a", "ab", "a.b/c"}} {
		var parts [][2]string
		for _, name := range names {
			parts = append(parts, [2]string{name, "x"})
		}
		if err := open(zipOf(t, parts...)); err != nil {
			t.Error(names, err)
		}
	}
	two := zipOf(t, [2]string{"a", "1234"}, [2]string{"b", "5678"})
	for _, c := range []struct {
		budget zipBudget
		want   error
	}{{zipBudget{2, 4, 8}, nil}, {zipBudget{1, 4, 8}, ErrMemberCount}, {zipBudget{2, 3, 8}, ErrMemberBudget}, {zipBudget{2, 4, 7}, ErrExpansionBudget}} {
		if _, err := openPackage(two, c.budget); !errors.Is(err, c.want) {
			t.Error(c.budget, err)
		}
	}

	var link bytes.Buffer
	writer := zip.NewWriter(&link)
	header := &zip.FileHeader{Name: "link"}
	header.SetMode(fs.ModeSymlink | 0o777)
	file, err := writer.CreateHeader(header)
	if err != nil {
		t.Fatal(err)
	}
	_, _ = file.Write([]byte("/private"))
	_ = writer.Close()
	if open(link.Bytes()) == nil {
		t.Error("accepted a link")
	}
	// The writer refuses duplicates, so both stored names are forged.
	duplicate := zipOf(t, [2]string{"a", "x"}, [2]string{"b", "y"})
	for i := range duplicate {
		for signature, offset := range map[string]int{"PK\x03\x04": 30, "PK\x01\x02": 46} {
			if bytes.HasPrefix(duplicate[i:], []byte(signature)) && duplicate[i+offset] == 'b' {
				duplicate[i+offset] = 'a'
			}
		}
	}
	if open(duplicate) == nil {
		t.Error("accepted a duplicate name")
	}
	// The declared size is smaller than the content.
	forged := zipOf(t, [2]string{"a", "12345678"})
	central := bytes.Index(forged, []byte("PK\x01\x02"))
	binary.LittleEndian.PutUint32(forged[central+24:], 1)
	if _, err := openPackage(forged, zipBudget{1, 4, 4}); err == nil {
		t.Error("accepted a false size")
	}
}

func TestHostileXMLIsRefused(t *testing.T) {
	for _, xml := range []string{
		"<!DOCTYPE x SYSTEM 'file:///private'><x/>", "<x>&secret;</x>", "<x>", "<x></y>", "<x/><y/>",
		"<x a='&secret;'/>", strings.Repeat("<x>", 257) + strings.Repeat("</x>", 257),
	} {
		if err := validateXML([]byte(xml)); !errors.Is(err, ErrInvalidXML) {
			t.Error(xml[:min(len(xml), 60)], err)
		}
	}
	if err := validateXML([]byte("<x a='&amp;'>&lt;&#65;</x>")); err != nil {
		t.Error(err)
	}
}

func TestMemberCountBoundary(t *testing.T) {
	for _, count := range []int{MaxMembers, MaxMembers + 1} {
		var parts [][2]string
		for i := range count {
			parts = append(parts, [2]string{strconv.Itoa(i), ""})
		}
		if _, err := openPackage(zipOf(t, parts...), zipLimits); (err == nil) != (count == MaxMembers) {
			t.Error(count, err)
		}
	}
}
