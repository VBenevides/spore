package secrets

import (
	"context"
	"encoding/base64"
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"

	"github.com/VBenevides/spore/internal/models"
)

const value = "zq-private-value/9+x"

func snapshot(t *testing.T, values ...string) Snapshot {
	set := map[string]bool{}
	for _, v := range values {
		set[v] = true
	}
	s, err := compile(set)
	if err != nil {
		t.Fatal(err)
	}
	return s
}

// E3: a secret split at each byte stays hidden.
func TestSplitSecret(t *testing.T) {
	s := snapshot(t, value, "línea-secreta")
	forms := []string{value, "línea-secreta", base64.StdEncoding.EncodeToString([]byte(value)),
		"zq-private-value%2F9%2Bx", ""}
	// A wrapped Base64 form.
	forms[4] = base64.StdEncoding.EncodeToString([]byte(value))
	forms[4] = forms[4][:10] + "\n" + forms[4][10:]
	for _, secret := range forms {
		text := "before " + secret + " after"
		want := "before " + Replacement + " after"
		for i := range len(text) + 1 {
			stream := s.Stream()
			got := stream.Write(text[:i]) + stream.Write(text[i:]) + stream.Flush()
			if got != want {
				t.Fatalf("split %d of %q: %q", i, secret, got)
			}
		}
		stream := s.Stream()
		var got strings.Builder
		for i := range len(text) {
			got.WriteString(stream.Write(text[i : i+1]))
		}
		if got.WriteString(stream.Flush()); got.String() != want {
			t.Errorf("bytes of %q: %q", secret, got.String())
		}
	}
	// Ordinary text is not held.
	if got := s.Stream().Write("hello world. "); got != "hello world. " {
		t.Errorf("held %q", got)
	}
}

func TestEncodedForms(t *testing.T) {
	s := snapshot(t, value)
	for _, prefix := range []string{"", "a", "ab", "user:"} {
		for _, encoding := range []*base64.Encoding{base64.StdEncoding, base64.RawURLEncoding} {
			encoded := encoding.EncodeToString([]byte(prefix + value + ":end"))
			got := s.Redact(encoded)
			if !strings.Contains(got, Replacement) {
				t.Error(prefix, got)
			}
		}
	}
	for _, text := range []string{"7a712d707269766174652d76616c75652f392b78", "7A:71:2D:70:72:69:76:61:74:65:2D:76:61:6C:75:65:2F:39:2B:78",
		"x+9/eulav-etavirp-qz", "z q - p r i v a t e - v a l u e / 9 + x", `zq-private-value\/9+x`[:16] + value[16:], value + value} {
		if got := s.Redact(text); strings.Contains(got, "private") || !strings.Contains(got, Replacement) {
			t.Error(text, got)
		}
	}
	short := snapshot(t, "zq", "zq-long")
	for text, want := range map[string]string{"zq-long zq": Replacement + " " + Replacement, Replacement: Replacement, "7a71": "7a71"} {
		if got := short.Redact(text); got != want {
			t.Error(text, got)
		}
	}
	overlap := snapshot(t, "abc-1", "-1def", "zz")
	if got := overlap.Redact("abc-1def zzz"); got != Replacement+" "+Replacement {
		t.Error("an overlapped secret is visible", got)
	}
	inside := snapshot(t, "A")
	for i := range len(Replacement) {
		stream := inside.Stream()
		if got := stream.Write(Replacement[:i]) + stream.Write(Replacement[i:]) + stream.Flush(); got != Replacement {
			t.Error("a split marker changed", i, got)
		}
	}
	marked := snapshot(t, "DACTED] tail")
	if got := marked.Redact(Replacement + " tail"); got != Replacement[:len(Replacement)-7]+Replacement {
		t.Error(got)
	}
}

func TestNames(t *testing.T) {
	for _, name := range []string{"API_KEY", "Db-Password", "database.url", "MONKEY", "Set_Cookie"} {
		if !SensitiveName(name) {
			t.Error(name)
		}
	}
	for _, name := range []string{"HOME", "PATH", "DATABASE"} {
		if SensitiveName(name) {
			t.Error(name)
		}
	}
}

func TestDotenv(t *testing.T) {
	values := map[string]bool{}
	err := parseEnv("\ufeffexport A_KEY=plain # note\n#X_KEY=no\nB_KEY='one\r\ntwo' # c\nC_KEY=\"a\\nb\\q\"\nD_KEY=a#b\nOTHER=x\n", values, nil)
	if err != nil {
		t.Fatal(err)
	}
	for _, want := range []string{"plain", "one\ntwo", `a\nb\q`, "a\nb\\q", "a#b"} {
		if !values[want] {
			t.Errorf("missing %q", want)
		}
		delete(values, want)
	}
	if len(values) > 0 {
		t.Error("extra", values)
	}
	for _, bad := range []string{"K_KEY='open", "K_KEY='a' junk", "K_KEY=" + strings.Repeat("a", maxValueBytes+1)} {
		if parseEnv(bad, map[string]bool{}, nil) == nil {
			t.Error("accepted", bad[:12])
		}
	}
}

func write(t *testing.T, path, text string) {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(text), 0o600); err != nil {
		t.Fatal(err)
	}
}

func TestScan(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/deep/.env.local", "API_KEY=nested-private\n")
	write(t, root+"/node_modules/.env", "API_KEY=module-private\n")
	write(t, root+"/state/.env", "API_KEY=state-private\n")
	outside := t.TempDir()
	write(t, outside+"/.env", "API_KEY=outside-private\n")
	if err := os.Symlink(outside, root+"/link"); err != nil {
		t.Fatal(err)
	}
	if err := syscall.Mkfifo(root+"/.env.pipe", 0o600); err != nil {
		t.Fatal(err)
	}
	t.Setenv("SPORE_TEST_TOKEN", "environment-private")
	f := NewFilter(root, root+"/state")
	if NewFilter(root, root+"/state") != f {
		t.Error("the filter is not shared")
	}
	s, err := f.Refresh()
	if err != nil {
		t.Fatal(err)
	}
	for text, hidden := range map[string]bool{"nested-private": true, "environment-private": true,
		"module-private": false, "state-private": false, "outside-private": false} {
		if (s.Redact(text) == Replacement) != hidden {
			t.Error(text, s.Redact(text))
		}
	}
	// A removed value stays hidden. A bad file fails without its value.
	write(t, root+"/deep/.env.local", "API_KEY='never-print-this\n")
	_, err = f.Refresh()
	if err == nil || strings.Contains(err.Error(), "never-print") || !strings.Contains(err.Error(), ".env.local") {
		t.Fatal(err)
	}
	if f.Refreshed().Redact("nested-private") != Replacement {
		t.Error("a known value is visible")
	}
}

func TestSkipRules(t *testing.T) {
	denied := error(syscall.EACCES)
	if !maySkip(syscall.ENOENT, false, 0, 0, 1) || !maySkip(denied, true, 2, 0o700, 1) || !maySkip(denied, true, 1, 0o40000, 1) ||
		maySkip(denied, true, 1, 0o100, 1) || maySkip(denied, false, 0, 0, 1) || maySkip(syscall.EIO, true, 2, 0, 1) {
		t.Error("skip rules")
	}
}

type recorder struct {
	models.Provider
	got *models.Request
}

func (r recorder) Stream(_ context.Context, request models.Request, _ chan<- models.Event) (models.Reply, error) {
	*r.got = request
	return models.Reply{}, nil
}

func TestRequestAndFrames(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/.env", "API_KEY="+value+"\n")
	source := value
	arguments := jsontext.Value(`{"n":12345678901234567890,"a":["` + value + `"]}`)
	original := models.Request{System: value, Tools: []models.ToolDefinition{{Name: "t", Description: value, Parameters: arguments}},
		Messages: []models.Message{{Role: "user", Text: value, ProviderData: arguments,
			ToolCalls: []models.ToolCall{{Arguments: arguments}}, Images: []models.ImagePart{{Source: &source}}}}}
	var got models.Request
	if _, err := Wrap(recorder{got: &got}, NewFilter(root, "")).Stream(context.Background(), original, nil); err != nil {
		t.Fatal(err)
	}
	encoded := string(got.Messages[0].ProviderData) + string(got.Messages[0].ToolCalls[0].Arguments) + string(got.Tools[0].Parameters) +
		got.System + got.Tools[0].Description + got.Messages[0].Text + *got.Messages[0].Images[0].Source
	if strings.Contains(encoded, value) || !strings.Contains(encoded, "12345678901234567890") {
		t.Error(encoded)
	}
	if original.Messages[0].Text != value || *original.Messages[0].Images[0].Source != value ||
		string(original.Messages[0].ToolCalls[0].Arguments) != string(arguments) {
		t.Error("the original changed")
	}
	frame := jsontext.Value(`{"id":"` + value + `","result":{"path":"` + value + `","text":"` + value + `","id":["` + value + `"]}}`)
	s := snapshot(t, value)
	shown, err := s.Display(frame)
	want := `{"id":"` + value + `","result":{"id":["` + Replacement + `"],"path":"` + value + `","text":"` + Replacement + `"}}`
	if err != nil || string(shown) != want {
		t.Error(string(shown), err)
	}
}

func TestScanSkipsImageLayersAndPrivateState(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/data/io.containerd.snapshotter.v1.overlayfs/1/.env", "API_KEY=containerd-layer\n")
	write(t, root+"/data/overlay2/abc/.env", "API_KEY=docker-layer\n")
	write(t, root+"/data/overlay2/l/keep", "")
	write(t, root+"/project/overlay2/.env", "API_KEY=project-folder\n")
	s, err := NewFilter(root, "").Refresh()
	if err != nil {
		t.Fatal(err)
	}
	if got := s.Redact("containerd-layer docker-layer project-folder"); got != "containerd-layer docker-layer "+Replacement {
		t.Fatal(got)
	}

	// The private state root is not scanned, but a child workspace in it is.
	root = t.TempDir()
	write(t, root+"/.env", "KEY=state-root-secret\n")
	write(t, root+"/child/.env", "TOKEN=isolated-child-secret\n")
	if s, err = NewFilter(root+"/child", root).Refresh(); err != nil || s.Redact("isolated-child-secret") != Replacement {
		t.Fatal("child workspace", err)
	}
}

func TestRefreshLearnsNewFilesAndKeepsOldValues(t *testing.T) {
	root := t.TempDir()
	filter := NewFilter(root, "")
	for _, step := range []struct {
		text  string
		known []string
	}{
		{"API_KEY=first-rotation\n", []string{"first-rotation"}},
		{"API_KEY=second-rotation\n", []string{"first-rotation", "second-rotation"}},
	} {
		write(t, root+"/new/.env", step.text)
		s, err := filter.Refresh()
		if err != nil {
			t.Fatal(err)
		}
		for _, value := range step.known {
			if s.Redact(value) != Replacement {
				t.Fatal("visible", value)
			}
		}
	}
}

func TestLargeAndOversizedDotenvValues(t *testing.T) {
	root := t.TempDir()
	large := strings.Repeat("k", maxValueBytes)
	write(t, root+"/.env", "TOKEN="+large+"\n")
	s, err := NewFilter(root, "").Refresh()
	if err != nil || s.Redact("x "+large) != "x "+Replacement {
		t.Fatal("large value", err)
	}
	for _, text := range []string{"TOKEN=" + strings.Repeat("x", maxValueBytes+1) + "\n", strings.Repeat("x", 257*1024)} {
		root := t.TempDir()
		write(t, root+"/.env", text)
		if _, err := NewFilter(root, "").Refresh(); err == nil || strings.Contains(err.Error(), "xxxx") {
			t.Fatal("accepted or printed an oversized file", err == nil)
		}
	}
}
