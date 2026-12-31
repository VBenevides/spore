package secrets

import (
	"bytes"
	"encoding/base64"
	"encoding/hex"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"
	"sync"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

func diagnosticSnapshot(t *testing.T, value string, output *bytes.Buffer) Snapshot {
	t.Helper()
	snapshot, err := compileWithDiagnostics(map[string]bool{value: true},
		map[string]origin{value: {id: "fixture-rule", source: sourceDotenv, bytes: len(value)}},
		&redactionLog{writer: output})
	if err != nil {
		t.Fatal(err)
	}
	return snapshot
}

func TestRedactionDiagnosticsShortValueInProse(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/.env", "DIAGNOSTIC_TOKEN=qx9\n")
	filter := NewFilter(root, "")
	var output bytes.Buffer
	filter.log.writer = &output
	snapshot := refreshed(t, filter)
	if snapshot.Redact("Start a qx9 server.") != "Start a "+Replacement+" server." {
		t.Fatal("short-value filtering changed")
	}
	if !strings.Contains(output.String(), "source=dotenv value_bytes=3 match_bytes=3 form=literal") ||
		strings.Contains(output.String(), "qx9") || strings.Contains(output.String(), "DIAGNOSTIC_TOKEN") ||
		strings.Contains(output.String(), "Start a") {
		t.Fatal("short-value diagnostic is missing metadata or contains source text")
	}
}

func TestRedactionDiagnosticsSourcesAndRetention(t *testing.T) {
	const environment = "diagnostic-process-canary-731"
	t.Setenv("SPORE_DIAGNOSTIC_TEST_TOKEN", environment)
	root := t.TempDir()
	write(t, root+"/.env", "API_KEY=diagnostic-dotenv-canary-859\nORDINARY=diagnostic-ordinary-canary-274\n")
	write(t, root+"/.env.example", "API_KEY=diagnostic-template-canary-368\n")
	write(t, root+"/.npmrc", "_authToken=diagnostic-credential-canary-492\n")
	write(t, root+"/fixture.pem", "-----BEGIN PRIVATE KEY-----\ndiagnostic-key-canary-617\n-----END PRIVATE KEY-----\n")
	filter := NewFilter(root, "")
	var output bytes.Buffer
	filter.log.writer = &output
	snapshot := refreshed(t, filter)
	cases := []struct {
		value  string
		source source
	}{
		{environment, sourceEnvironment},
		{"diagnostic-dotenv-canary-859", sourceDotenv},
		{"diagnostic-ordinary-canary-274", sourceDotenv},
		{"diagnostic-template-canary-368", sourceTemplate},
		{"diagnostic-credential-canary-492", sourceCredential},
		{"diagnostic-key-canary-617", sourcePrivateKey},
	}
	for _, test := range cases {
		output.Reset()
		if snapshot.Redact(test.value) != Replacement {
			t.Fatal("fixture value was not masked")
		}
		line := output.String()
		if !strings.Contains(line, "source="+string(test.source)) ||
			!strings.Contains(line, fmt.Sprintf("value_bytes=%d match_bytes=%d form=literal", len(test.value), len(test.value))) {
			t.Fatalf("missing source or match metadata: %s", line)
		}
		for _, forbidden := range []string{test.value, root, "SPORE_DIAGNOSTIC_TEST_TOKEN", "API_KEY", "_authToken", ".env", ".pem"} {
			if strings.Contains(line, forbidden) {
				t.Fatal("diagnostic contains a value, variable name, or path")
			}
		}
		id := filter.origins[test.value].id
		if id == "" || !strings.Contains(line, "rule_id="+id) {
			t.Fatal("missing opaque rule identifier")
		}
	}

	const retained = "diagnostic-dotenv-canary-859"
	original := filter.origins[retained]
	output.Reset()
	write(t, root+"/.env", "API_KEY=diagnostic-rotated-canary-932\n")
	later := refreshed(t, filter)
	if later.Redact(retained) != Replacement {
		t.Fatal("refresh stopped masking the retained value")
	}
	if filter.origins[retained] != original {
		t.Fatal("refresh changed the retained provenance")
	}
	if err := os.Remove(root + "/.env"); err != nil {
		t.Fatal(err)
	}
	later = refreshed(t, filter)
	if later.Redact(retained) != Replacement || snapshot.Redact(retained) != Replacement {
		t.Fatal("old value stopped being masked")
	}
	if output.Len() != 0 {
		t.Fatal("history or refresh repeated an already reported rule/form")
	}
}

func TestRedactionDiagnosticsForms(t *testing.T) {
	const value = "fixture/diagnostic+canary-729"
	encoded := base64.StdEncoding.EncodeToString([]byte(value))
	characters := strings.Split(value, "")
	spaced := strings.Join(characters, " ")
	for left, right := 0, len(characters)-1; left < right; left, right = left+1, right-1 {
		characters[left], characters[right] = characters[right], characters[left]
	}
	cases := []struct {
		name, text, form string
	}{
		{"literal", value, "literal"},
		{"reversed", strings.Join(characters, ""), "reversed"},
		{"spaced", spaced, "spaced"},
		{"base64", encoded, "base64"},
		{"hex", strings.ToUpper(hex.EncodeToString([]byte(value))), "hex-upper"},
		{"url", strings.ReplaceAll(value, "/", "%2F"), "url-encoded+literal"},
		{"wrapped", encoded[:12] + "\n" + encoded[12:], "wrapped+base64"},
		{"json-wrapped", encoded[:12] + `\n` + encoded[12:], "wrapped+base64"},
		{"embedded", base64.StdEncoding.EncodeToString([]byte("user:" + value + ":tail")), "base64-embedded"},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			var output bytes.Buffer
			snapshot := diagnosticSnapshot(t, value, &output)
			if !strings.Contains(snapshot.Redact(test.text), Replacement) {
				t.Fatal("fixture representation was not masked")
			}
			if !strings.Contains(output.String(), "form="+test.form) {
				t.Fatalf("missing representation metadata: %s", output.String())
			}
			if test.name == "url" && !strings.Contains(output.String(), "match_bytes="+strconv.Itoa(len(test.text))) {
				t.Fatal("match length does not include percent escapes")
			}
			if strings.Contains(output.String(), value) || strings.Contains(output.String(), test.text) {
				t.Fatal("diagnostic contains matched bytes")
			}
		})
	}

	var output bytes.Buffer
	const quoted = "fixture-quote-\"-canary-731"
	snapshot := diagnosticSnapshot(t, quoted, &output)
	text, err := escaped(quoted)
	if err != nil {
		t.Fatal(err)
	}
	if snapshot.Redact(text) != Replacement || !strings.Contains(output.String(), "form=literal+json-escaped") {
		t.Fatal("JSON-escaped metadata missing or filtering changed")
	}
}

func TestRedactionDiagnosticsIgnoreProbesMarkersAndEmptyData(t *testing.T) {
	var output bytes.Buffer
	snapshot := diagnosticSnapshot(t, "SECRET", &output)
	if !snapshot.holdsSecret(jsontext.Value(`{"text":"SECRET"}`)) {
		t.Fatal("probe missed a fixture match")
	}
	if snapshot.Redact(Replacement) != Replacement {
		t.Fatal("existing replacement marker changed")
	}
	for _, input := range []string{`""`, `{}`, `[]`, `0`, `false`, `null`, `{"id":"SECRET"}`, `{"text":"","flag":false,"count":0}`} {
		if _, err := snapshot.Display(jsontext.Value(input)); err != nil {
			t.Fatal(err)
		}
	}
	request := models.Request{Messages: []models.Message{{ProviderData: jsontext.Value(
		`{"provider":"fixture","items":[{"type":"function_call","id":"SECRET","call_id":"SECRET"}]}`)}}}
	if _, err := snapshot.Request(request); err != nil {
		t.Fatal(err)
	}
	if output.Len() != 0 {
		t.Fatal("probe, preserved structural field, empty data, or marker produced a diagnostic")
	}
	if _, err := snapshot.Display(jsontext.Value(`{"text":"SECRET"}`)); err != nil {
		t.Fatal(err)
	}
	if strings.Count(output.String(), "Secret redaction:") != 1 {
		t.Fatal("actual display replacement was not logged once")
	}
}

func TestRedactionDiagnosticsRequestAndStreaming(t *testing.T) {
	var output bytes.Buffer
	const value = "diagnostic-boundary-canary-147"
	snapshot := diagnosticSnapshot(t, value, &output)
	request, err := snapshot.Request(models.Request{System: value})
	if err != nil || request.System != Replacement || output.Len() == 0 {
		t.Fatal("model-bound replacement did not produce a diagnostic")
	}
	output.Reset()
	stream := snapshot.Stream()
	got := stream.Write(value[:7]) + stream.Write(value[7:]) + stream.Flush()
	if got != Replacement || output.Len() != 0 {
		t.Fatal("streaming changed filtering or repeated a rule diagnostic")
	}
	var empty Snapshot
	if empty.Redact("") != "" || empty.Redact("ordinary text") != "ordinary text" {
		t.Fatal("zero snapshot changed text")
	}
	empty, err = compileWithDiagnostics(map[string]bool{"": true}, nil, &redactionLog{writer: &output})
	if err != nil || empty.Redact("ordinary text") != "ordinary text" || output.Len() != 0 {
		t.Fatal("empty value produced a diagnostic or changed filtering")
	}
}

func TestRedactionDiagnosticsAreBoundedAndConcurrent(t *testing.T) {
	var output bytes.Buffer
	log := &redactionLog{writer: &output}
	detail := matchDetail{origin: origin{id: "shared-rule", source: sourceEnvironment, bytes: 27}, form: "literal"}
	var workers sync.WaitGroup
	for range 16 {
		workers.Go(func() {
			for range 10 {
				log.record(detail, "literal", 27)
			}
		})
	}
	workers.Wait()
	if strings.Count(output.String(), "rule_id=") != 1 {
		t.Fatal("concurrent matches were not deduplicated")
	}
	for i := range maxDiagnostics + 10 {
		detail.id = fmt.Sprintf("fixture-rule-%d", i)
		log.record(detail, "literal", 27)
	}
	if len(log.seen) != maxDiagnostics || strings.Count(output.String(), "rule_id=") != maxDiagnostics ||
		strings.Count(output.String(), "diagnostic limit reached") != 1 {
		t.Fatal("diagnostic records or deduplication storage exceeded the bound")
	}
	// A saturated diagnostic channel must never disable redaction.
	const value = "diagnostic-limit-canary-394"
	snapshot, err := compileWithDiagnostics(map[string]bool{value: true},
		map[string]origin{value: {id: "after-limit", source: sourceDotenv, bytes: len(value)}}, log)
	if err != nil || snapshot.Redact(value) != Replacement {
		t.Fatal("diagnostic limit changed filtering")
	}
}

type diagnosticFailure struct{}

func (diagnosticFailure) Write([]byte) (int, error) { return 0, errors.New("fixture log failure") }

func TestRedactionDiagnosticFailureDoesNotChangeFiltering(t *testing.T) {
	const value = "diagnostic-output-failure-canary-528"
	snapshot, err := compileWithDiagnostics(map[string]bool{value: true},
		map[string]origin{value: {id: "failed-writer", source: sourceDotenv, bytes: len(value)}},
		&redactionLog{writer: diagnosticFailure{}})
	if err != nil || snapshot.Redact(value) != Replacement {
		t.Fatal("diagnostic output error changed filtering")
	}
}
