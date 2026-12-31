package secrets

import (
	"fmt"
	"os"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

func hidden(t *testing.T, s Snapshot, want bool, texts ...string) {
	t.Helper()
	for _, text := range texts {
		if (s.Redact(text) != text) != want {
			t.Errorf("%q: hidden must be %v, got %q", text, want, s.Redact(text))
		}
	}
}

func refreshed(t *testing.T, f *Filter) Snapshot {
	t.Helper()
	s, err := f.Refresh()
	if err != nil {
		t.Fatal(err)
	}
	return s
}

func TestEveryDotenvValueIsHidden(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/.env", "SMTP_PASS=mail-pass-5678\nSENTRY_DSN='https://abc123@example.invalid/1'\n"+
		"DEBUG=true\nPORT=3000\nAPI_KEY=abc9\nHERE="+root+"\n")
	write(t, root+"/.env.example", "GREETING=placeholder-text\nTOKEN=example-token-value\n")
	s := refreshed(t, NewFilter(root, ""))
	hidden(t, s, true, "mail-pass-5678", "https://abc123@example.invalid/1", "abc9", "example-token-value")
	// Short values, template text and the workspace path stay.
	hidden(t, s, false, "true", "3000", "placeholder-text", root+"/main.go")
}

func TestPrivateKeyLinesAreHidden(t *testing.T) {
	root := t.TempDir()
	secret, public := "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcw", "MIIDazCCAlOgAwIBAgIUJQ9Yb1a2c3d4e5f6"
	write(t, root+"/certs/server.pem", "-----BEGIN CERTIFICATE-----\n"+public+"\n-----END CERTIFICATE-----\n"+
		"-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\n"+secret+"\n-----END RSA PRIVATE KEY-----\n")
	write(t, root+"/.ssh/id_ed25519", "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\n")
	s := refreshed(t, NewFilter(root, ""))
	hidden(t, s, true, secret, "one line: "+secret, "b3BlbnNzaC1rZXktdjEAAAAA")
	hidden(t, s, false, public, "Proc-Type: 4,ENCRYPTED", "-----END RSA PRIVATE KEY-----")
}

func TestOtherSecretFiles(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/.netrc", "machine example.invalid login netrc-user-name password pw1\n")
	write(t, root+"/.git-credentials", "https://some-user-name:git%40pass@example.invalid\nhttps://token-as-username@example.invalid\n")
	write(t, root+"/.npmrc", "registry=https://registry.example.invalid/\nemail=someone@example.invalid\nindex=https://me:url-password-value@example.invalid/x\n# comment=not-a-value\n//registry.example/:_authToken=npm-token-value\nsave-exact=true\n")
	write(t, root+"/.cargo/credentials.toml", "[registry]\ntoken = \"cargo-token-value\"\n")
	write(t, root+"/.aws/credentials", "[default]\naws_access_key_id = AKIAEXAMPLEVALUE\n")
	write(t, root+"/notes/credentials", "label = ordinary-notes-text\n")
	s := refreshed(t, NewFilter(root, ""))
	hidden(t, s, true, "pw1", "git@pass", "git%40pass", "token-as-username", "url-password-value", "npm-token-value", "cargo-token-value", "AKIAEXAMPLEVALUE")
	hidden(t, s, false, "netrc-user-name", "some-user-name", "https://registry.example.invalid/", "someone@example.invalid", "not-a-value", "ordinary-notes-text", "example.invalid", "save-exact=true")
}

// A placeholder word is not a secret, even under a secret name.
func TestPlaceholderWordsStayVisible(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/.env", "API_KEY=none\nAUTH_TOKEN=NULL\nDB_PASSWORD=Disabled\nHOST=localhost\nCLIENT_SECRET=none-but-real\n")
	t.Setenv("SPORE_FIXTURE_TOKEN", "undefined")
	s := refreshed(t, NewFilter(root, ""))
	// bm9uZQ== is the Base64 form of the first word.
	hidden(t, s, false, "none", "bm9uZQ==", "NULL", "Disabled", "http://localhost:8080", "undefined")
	hidden(t, s, true, "none-but-real")
}

// The list grows with each pass, from the workspace and from the other roots.
func TestOtherRootsAndLaterFiles(t *testing.T) {
	root, reference := t.TempDir(), t.TempDir()
	inside := root + "/inside"
	write(t, reference+"/.env", "NAME=reference-value\n")
	write(t, inside+"/.env", "NAME=inside-value\n")
	f := NewFilter(root, "", reference, inside, root+"/absent")
	if f == NewFilter(root, "") {
		t.Fatal("other roots need another filter")
	}
	s := refreshed(t, f)
	hidden(t, s, true, "reference-value", "inside-value")
	hidden(t, s, false, "later-value-1234")
	write(t, reference+"/deep/.env.local", "NAME=later-value-1234\n")
	hidden(t, refreshed(t, f), true, "later-value-1234", "reference-value")
}

// Only a dotenv file can stop discovery.
func TestOddSecretFilesAreLeftOut(t *testing.T) {
	root := t.TempDir()
	write(t, root+"/binary.pem", "\xff\xfe\x00")
	write(t, root+"/large.pem", strings.Repeat("x", maxFileBytes+1))
	write(t, root+"/locked.pem", "x")
	testutil.Check(t, os.Chmod(root+"/locked.pem", 0o200))
	for i := range maxFiles + 1 {
		write(t, root+fmt.Sprintf("/certs/%d.pem", i), "-----BEGIN CERTIFICATE-----\n")
	}
	write(t, root+"/z/.env", "NAME=still-found-value\n")
	hidden(t, refreshed(t, NewFilter(root, "")), true, "still-found-value")
}

// Many ordinary values do not push out the values with a sensitive name.
func TestManyValuesKeepTheSensitiveOnes(t *testing.T) {
	root := t.TempDir()
	var many strings.Builder
	for i := range maxExtraValues + 100 {
		fmt.Fprintf(&many, "NAME%d=ordinary-%06d\n", i, i)
	}
	write(t, root+"/.env", many.String()+"API_TOKEN=sensitive-value\n")
	f := NewFilter(root, "")
	for range 2 {
		if _, err := f.Refresh(); err == nil || !strings.Contains(err.Error(), "too many values") {
			t.Fatal(err)
		}
	}
	hidden(t, f.Refreshed(), true, "sensitive-value", "ordinary-000000")
}

func TestHomeCredentialFiles(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	write(t, home+"/.docker/config.json", `{"auths":{"registry.example":{"auth":"ZG9ja2VyOnBhc3M="}}}`)
	write(t, home+"/.kube/config", "users:\n- name: admin\n  user:\n    client-key-data: a2V5LWRhdGEtdmFsdWU=\n")
	write(t, home+"/.config/gh/hosts.yml", "github.com:\n    oauth_token: gho_examplevalue\n")
	write(t, home+"/.aws/credentials", "[default]\naws_secret_access_key = aws-example-value\n")
	write(t, home+"/.ssh/id_ecdsa", "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEEIexample\n-----END EC PRIVATE KEY-----\n")
	write(t, home+"/notes.txt", "token=not-a-credential-file\n")
	if err := os.Symlink(home+"/.aws/credentials", home+"/.netrc"); err != nil {
		t.Fatal(err)
	}
	s := refreshed(t, NewFilter(t.TempDir(), "", append(HomeFiles(), home+"/notes.txt")...))
	hidden(t, s, true, "ZG9ja2VyOnBhc3M=", "a2V5LWRhdGEtdmFsdWU=", "gho_examplevalue", "aws-example-value", "MHQCAQEEIexample")
	hidden(t, s, false, "not-a-credential-file")
}

// Values that change over time stay within the limit and leave room for the
// values with a sensitive name.
func TestOrdinaryValuesHaveALifetimeLimit(t *testing.T) {
	root := t.TempDir()
	f := NewFilter(root, "")
	for pass := range 3 {
		var text strings.Builder
		for i := range 1000 {
			fmt.Fprintf(&text, "NAME%d=pass%d-%06d\n", i, pass, i)
		}
		write(t, root+"/.env", text.String())
		f.Refreshed()
	}
	write(t, root+"/.env", "API_TOKEN=sensitive-value\n")
	hidden(t, f.Refreshed(), true, "sensitive-value", "pass0-000000")
	if f.extraValues != maxExtraValues {
		t.Fatal(f.extraValues)
	}
}

func TestCommonShortValuesStayVisible(t *testing.T) {
	values := map[string]bool{}
	for _, value := range []string{"", "x", "ab", "300", "86400", "pw9", "86400000"} {
		if err := addValue(values, value); err != nil {
			t.Fatal(err)
		}
	}
	if len(values) != len("ab") || !values["pw9"] || !values["86400000"] {
		t.Fatal(values)
	}
}

func TestKeyNamesAreMaskedOnlyWithTheirKey(t *testing.T) {
	values, other := map[string]bool{}, map[string]bool{}
	text := "DB_PASSWORD=password\nAPI_KEY=\"api_key\"\nHEADER=client-secret\nSIGNING_KEY=signing-key\nTOKEN=Real-Token-Value\n"
	if err := parseEnv(text, values, (&collector{other: other}).extra); err != nil {
		t.Fatal(err)
	}
	snapshot, err := compile(values)
	if err != nil {
		t.Fatal(err)
	}
	for _, visible := range []string{"password", "DB_PASSWORD", "api_key", "API_KEY", "enter your password"} {
		if got := snapshot.Redact(visible); got != visible {
			t.Error("masked", visible, got)
		}
	}
	for _, hidden := range []string{"DB_PASSWORD=password", `API_KEY="api_key"`, "Real-Token-Value"} {
		if got := snapshot.Redact(hidden); got != Replacement {
			t.Error("visible", hidden, got)
		}
	}
	if len(other) != 0 {
		t.Error("key name kept as a value", other)
	}
}
