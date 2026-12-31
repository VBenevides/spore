package harness

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"
)

func script(t *testing.T, path, body string) string {
	t.Helper()
	if err := os.WriteFile(path, []byte("#!/bin/sh\n"+body+"\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestOuroInstallerNeedsTheChecksum(t *testing.T) {
	installer := "mkdir -p \"$OURO_INSTALL_DIR\"\n" +
		"printf '#!/bin/sh\\nexit 0\\n' > \"$OURO_INSTALL_DIR/ouro\"\n/bin/chmod 0755 \"$OURO_INSTALL_DIR/ouro\""
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/error":
			w.WriteHeader(404)
		case "/empty":
			if _, err := io.WriteString(w, "exit 0"); err != nil {
				t.Error(err)
			}
		default:
			if _, err := io.WriteString(w, installer); err != nil {
				t.Error(err)
			}
		}
	}))
	defer server.Close()
	sum := func(text string) string { return fmt.Sprintf("%x", sha256.Sum256([]byte(text))) }
	step := func() installStep { return installStep{context.Background(), t.TempDir(), t.TempDir()} }

	s := step()
	binary, err := s.installOuroRelease(server.URL+"/install.sh", sum(installer), false)
	if err != nil || !extensionExecutable(binary, s.workspace) {
		t.Fatal(binary, err)
	}
	for url, want := range map[[2]string]string{
		{"/install.sh", sum("other")}: "checksum mismatch",
		{"/error", sum(installer)}:    "download failed",
		{"/empty", sum("exit 0")}:     "did not produce",
	} {
		s := step()
		_, err := s.installOuroRelease(server.URL+url[0], url[1], false)
		if err == nil || !strings.Contains(err.Error(), want) {
			t.Fatal(url, err)
		}
		if _, statErr := os.Stat(s.root + "/install"); statErr == nil {
			t.Fatal("an unchecked installer ran")
		}
	}
	// A release download refuses plain HTTP.
	if _, err := step().installOuroRelease(server.URL, sum(installer), true); err == nil {
		t.Fatal("HTTPS was not required")
	}
}

func TestInstallSteps(t *testing.T) {
	got, err := installOuro(func() (string, error) { return "", errors.New("release") },
		func() (string, error) { return "source", nil })
	if err != nil || got != "source" {
		t.Fatal(got, err)
	}
	_, err = installOuro(func() (string, error) { return "", errors.New("one") },
		func() (string, error) { return "", errors.New("two") })
	if err.Error() != "the Ouro release install failed: one; source build failed: two" {
		t.Fatal(err)
	}

	step := installStep{context.Background(), t.TempDir(), t.TempDir()}
	_, err = step.run(nil, "/bin/sh", "-c", "printf 'a\\033b' >&2; /usr/bin/head -c 100000 /dev/zero >&2; exit 1")
	if err == nil || len(err.Error()) > 8300 || !strings.HasPrefix(err.Error(), "extension command failed: ab") {
		t.Fatal(err)
	}
	// A helper that stays behind does not outlive the step.
	start := time.Now()
	out, err := step.run([]string{"A=1"}, "/bin/sh", "-c", "/bin/sleep 30 >/dev/null 2>&1 & echo $A$HOME")
	if err != nil || out != "1"+step.root+"\n" || time.Since(start) > 10*time.Second {
		t.Fatal(out, err)
	}
	if _, err := step.run(nil, step.workspace+"/tool"); err == nil {
		t.Fatal("ran a workspace tool")
	}
}

func TestPublishExtension(t *testing.T) {
	root := t.TempDir()
	bin, moved := root+"/bin", root+"/moved"
	if err := os.Mkdir(bin, 0o755); err != nil {
		t.Fatal(err)
	}
	directory, err := os.Open(bin)
	if err != nil {
		t.Fatal(err)
	}
	defer checkTestClose(t, directory)
	// A replaced path cannot redirect the write.
	must(t, os.Rename(bin, moved))
	must(t, os.Symlink(root, bin))
	source := script(t, root+"/source", "exit 0")
	if err := publishExtension(source, directory, "typst"); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(moved + "/typst")
	if err != nil || info.Mode().Perm() != 0o755 {
		t.Fatal(info, err)
	}
	if entries, _ := os.ReadDir(moved); len(entries) != 1 {
		t.Fatal(entries)
	}
	if err := publishExtension(source, directory, "typst"); err == nil {
		t.Fatal("replaced a file")
	}
	must(t, os.Symlink(root+"/missing", moved+"/ouro"))
	if err := publishExtension(source, directory, "ouro"); err == nil {
		t.Fatal("followed a symlink")
	}
	if err := publishExtension(source, directory, "../typst"); err == nil {
		t.Fatal("accepted an unknown name")
	}
	parent, err := os.Open(root)
	must(t, err)
	defer checkTestClose(t, parent)
	if _, err := openExtensionDirectory(parent, "bin"); err == nil {
		t.Fatal("opened a symlink")
	}
}

func TestInstallExtension(t *testing.T) {
	home, workspace := t.TempDir(), t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("PATH", "")
	t.Setenv("OURO_BIN", "")
	ctx := context.Background()
	if err := InstallExtension(ctx, "other", workspace); err == nil {
		t.Fatal("installed an unknown extension")
	}
	// An installed extension is left alone without a download.
	must(t, os.MkdirAll(home+"/.local/bin", 0o755))
	script(t, home+"/.local/bin/typst", "exit 0")
	if err := InstallExtension(ctx, "typst", workspace); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", workspace)
	if err := InstallExtension(ctx, "typst", workspace); err == nil || !strings.Contains(err.Error(), "inside workspace") {
		t.Fatal(err)
	}
}

func TestOuroSkillSync(t *testing.T) {
	root := t.TempDir()
	workspace := t.TempDir()
	directory := root + "/skills/ouro-quality"
	must(t, os.MkdirAll(directory, 0o700))
	printed := "---\nname: ouro-quality\n---\nnew\n"
	program := script(t, root+"/ouro", "[ \"$1\" = skill ] && [ -z \"$HOME\" ] && printf -- '---\\nname: ouro-quality\\n---\\nnew\\n'")
	ctx := context.Background()
	read := func(name string) string {
		data, _ := os.ReadFile(directory + "/" + name)
		return string(data)
	}
	if changed, err := syncOuroSkill(ctx, program, root); changed || err != nil {
		t.Fatal("created a missing skill", err)
	}
	must(t, os.WriteFile(directory+"/SKILL.md", []byte("old"), 0o600))
	t.Setenv("OURO_BIN", program)
	t.Setenv("PATH", "")
	t.Setenv(ouroSyncVariable, "off")
	config := &Config{Workspace: workspace, StateDir: root}
	if StartOuroSync(ctx, config) != nil {
		t.Fatal("ignored the opt-out")
	}
	t.Setenv(ouroSyncVariable, "")
	offline := "script.json"
	if StartOuroSync(ctx, &Config{Workspace: workspace, StateDir: root, Script: &offline}) != nil ||
		StartOuroSync(ctx, &Config{Workspace: workspace, StateDir: root, ReadOnlyHost: true}) != nil {
		t.Fatal("started for an offline or read-only host")
	}
	<-StartOuroSync(ctx, config)
	if read("SKILL.md") != printed || read("SKILL.md.bak") != "old" {
		t.Fatalf("%q %q", read("SKILL.md"), read("SKILL.md.bak"))
	}
	if changed, err := syncOuroSkill(ctx, program, root); changed || err != nil {
		t.Fatal(changed, err)
	}
	for body, part := range map[string]string{
		"exit 2":                                 "did not print",
		"printf -- '---\\nname: other\\n---\\n'": "did not print",
		"/usr/bin/head -c 300000 /dev/zero":      "too large",
	} {
		_, err := syncOuroSkill(ctx, script(t, root+"/bad", body), root)
		if err == nil || !strings.Contains(err.Error(), part) || read("SKILL.md") != printed {
			t.Fatal(body, err)
		}
	}
	must(t, os.Remove(directory+"/SKILL.md"))
	must(t, os.Symlink(root+"/ouro", directory+"/SKILL.md"))
	if changed, err := syncOuroSkill(ctx, program, root); changed || err != nil {
		t.Fatal("replaced a symlink", err)
	}
}

func TestExtensionNamesPinsAndExecutables(t *testing.T) {
	for _, name := range []string{"../typst", "Typst"} {
		if extensionKnown(name) || ExtensionInstalled(name, "/") {
			t.Error(name)
		}
	}
	for architecture, part := range map[string]string{"amd64": "x86_64", "arm64": "aarch64"} {
		release := typstReleases[architecture]
		if !strings.Contains(release.name, part) || len(release.sha256) != 64 || strings.Trim(release.sha256, "0123456789abcdef") != "" {
			t.Error(architecture, release)
		}
	}
	if len(typstReleases) != 2 || len(ouroInstallerSHA256) != 64 || strings.Trim(ouroInstallerSHA256, "0123456789abcdef") != "" ||
		!strings.Contains(ouroInstaller, "/"+ouroCommit+"/install.sh") {
		t.Error("pins")
	}
	root, workspace := t.TempDir(), t.TempDir()
	file := root + "/typst"
	if err := os.WriteFile(file, []byte("test"), 0o600); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{"typst", root, file} {
		if extensionExecutable(path, workspace) {
			t.Error("accepted", path)
		}
	}
	for mode, want := range map[os.FileMode]bool{0o755: true, 0o775: false} {
		if err := os.Chmod(file, mode); err != nil {
			t.Fatal(err)
		}
		if extensionExecutable(file, workspace) != want || extensionExecutable(file, root) {
			t.Error(mode)
		}
	}
	// A missing checksum does not run an installer.
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if _, err := io.WriteString(w, "exit 0"); err != nil {
			t.Error(err)
		}
	}))
	defer server.Close()
	step := installStep{context.Background(), t.TempDir(), t.TempDir()}
	if _, err := step.installOuroRelease(server.URL, "", false); err == nil || !strings.Contains(err.Error(), "checksum mismatch") {
		t.Error(err)
	}
}
