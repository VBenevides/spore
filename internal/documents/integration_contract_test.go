package documents

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"reflect"
	"regexp"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
)

func contractData(t *testing.T, c rustCase) []byte {
	t.Helper()
	data, err := base64.StdEncoding.DecodeString(c.Data)
	if err != nil {
		t.Fatal(err)
	}
	return data
}

func TestOriginalDocumentIntegrationsMatchRust(t *testing.T) {
	cases := rustCases(t, "contracts.jsonl")
	if len(cases) != 56 {
		t.Fatal("missing original integration captures", len(cases))
	}
	for _, c := range cases {
		t.Run(c.Name, func(t *testing.T) {
			data := contractData(t, c)
			before := sha256.Sum256(data)
			request := Request{Data: data, Path: c.Path, Offset: c.Offset, Limit: c.Limit}
			output, err := Run(t.Context(), command("ok"), request)
			if c.Want.Ok == nil {
				if !errors.Is(err, c.Want.Err) || strings.Contains(err.Error(), "password") {
					t.Errorf("error %v, want %v", err, c.Want.Err)
				}
			} else {
				if err != nil || !reflect.DeepEqual(output, *c.Want.Ok) {
					t.Fatalf("error %v\n got %#v\nwant %#v", err, output, *c.Want.Ok)
				}
				repeated, err := Run(t.Context(), command("ok"), request)
				if err != nil || !reflect.DeepEqual(repeated, output) {
					t.Error("repeated extraction changed the result", err)
				}
			}
			if sha256.Sum256(data) != before {
				t.Error("worker changed the source bytes")
			}
		})
	}
}

func TestDocumentExternalLinksAndMacrosStayInert(t *testing.T) {
	var requests atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		requests.Add(1)
		_, _ = w.Write([]byte("private remote content"))
	}))
	defer server.Close()
	url := regexp.MustCompile(`http://127\.0\.0\.1:[0-9]+/secret`)
	checked := 0
	for _, c := range rustCases(t, "contracts.jsonl") {
		if c.Want.Ok == nil || (!strings.HasPrefix(c.Name, "docx::external_relationships_") && !strings.HasPrefix(c.Name, "spreadsheet::macros_and_external_")) {
			continue
		}
		members, err := openPackage(contractData(t, c), zipLimits)
		if err != nil {
			t.Fatal(err)
		}
		marker := filepath.Join(t.TempDir(), "executed")
		if _, ok := members["xl/vbaProject.bin"]; ok {
			members["xl/vbaProject.bin"] = []byte("#!/bin/sh\ntouch '" + marker + "'")
		}
		var names []string
		for name := range members {
			names = append(names, name)
		}
		slices.Sort(names)
		var parts [][2]string
		for _, name := range names {
			parts = append(parts, [2]string{name, url.ReplaceAllString(string(members[name]), server.URL+"/secret")})
		}
		output, err := Run(t.Context(), command("ok"), Request{Data: zipOf(t, parts...), Path: c.Path, Offset: 1, Limit: 200})
		if err != nil {
			t.Fatal(err)
		}
		if strings.HasPrefix(c.Name, "docx::") && (!strings.Contains(output.Stdout, "link text") || !strings.Contains(output.Stdout, "was not fetched")) {
			t.Error("external DOCX relationship lost its inert warning", output.Stdout)
		}
		if strings.HasPrefix(c.Name, "spreadsheet::") && !strings.Contains(output.Stdout, "macros remain inactive") {
			t.Error("macro warning missing", output.Stdout)
		}
		if _, err := os.Stat(marker); !errors.Is(err, os.ErrNotExist) {
			t.Error("macro executed", err)
		}
		checked++
	}
	if checked != 2 || requests.Load() != 0 {
		t.Error("external relationship was fetched or fixture was lost", checked, requests.Load())
	}
}

func TestDocumentFormatsRejectCancellationAndOversizedInput(t *testing.T) {
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	seen := map[string]bool{}
	for _, c := range rustCases(t, "contracts.jsonl") {
		if c.Want.Ok == nil || seen[c.Path] {
			continue
		}
		seen[c.Path] = true
		_, err := Run(ctx, command("ok"), Request{Data: contractData(t, c), Path: c.Path, Offset: 1, Limit: 200})
		if !errors.Is(err, ErrCancelled) {
			t.Error(c.Path, err)
		}
	}
	if len(seen) < 9 {
		t.Error("format and alias coverage was lost", seen)
	}
	_, err := Run(t.Context(), command("exit"), Request{Data: make([]byte, MaxInputBytes+1), Path: "fixture.pdf", Offset: 1, Limit: 200})
	if !errors.Is(err, ErrInputBudget) {
		t.Error("oversized input reached the parser", err)
	}
}
