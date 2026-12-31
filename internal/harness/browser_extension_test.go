package harness

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"context"
	"io/fs"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/sandbox"
	"github.com/VBenevides/spore/internal/testutil"
)

// archives packs two directories in the layout of the upstream downloads.
func archives(t *testing.T, core, shell string) (tarball, zipped []byte) {
	t.Helper()
	walk := func(root string, add func(name string, mode fs.FileMode, data []byte)) {
		must(t, filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
			if err != nil || entry.IsDir() {
				return err
			}
			info, err := entry.Info()
			must(t, err)
			data, err := os.ReadFile(path)
			must(t, err)
			name, err := filepath.Rel(root, path)
			must(t, err)
			add(name, info.Mode(), data)
			return nil
		}))
	}
	var tarData, zipData bytes.Buffer
	compressed := gzip.NewWriter(&tarData)
	tarWriter := tar.NewWriter(compressed)
	walk(core, func(name string, mode fs.FileMode, data []byte) {
		must(t, tarWriter.WriteHeader(&tar.Header{Name: "package/" + name, Mode: int64(mode.Perm()), Size: int64(len(data)), Typeflag: tar.TypeReg}))
		_, err := tarWriter.Write(data)
		must(t, err)
	})
	must(t, tarWriter.Close())
	must(t, compressed.Close())
	zipWriter := zip.NewWriter(&zipData)
	walk(shell, func(name string, mode fs.FileMode, data []byte) {
		header := &zip.FileHeader{Name: "chrome-headless-shell-linux64/" + name, Method: zip.Deflate}
		header.SetMode(mode)
		file, err := zipWriter.CreateHeader(header)
		must(t, err)
		_, err = file.Write(data)
		must(t, err)
	})
	must(t, zipWriter.Close())
	return tarData.Bytes(), zipData.Bytes()
}

func serveRelease(t *testing.T, tarball, zipped []byte, coreDigest, shellDigest string) browserRelease {
	t.Helper()
	server := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		if request.URL.Path == "/core" {
			_, _ = writer.Write(tarball)
		} else {
			_, _ = writer.Write(zipped)
		}
	}))
	t.Cleanup(server.Close)
	return browserRelease{server.URL + "/core", coreDigest, server.URL + "/shell", shellDigest}
}

func TestBrowserExtensionInstallAndGuidance(t *testing.T) {
	if hostNode(t.TempDir()) == "" {
		t.Skip("node is not installed")
	}
	t.Setenv("HOME", t.TempDir())
	source, workspace := t.TempDir(), t.TempDir()
	must(t, os.MkdirAll(source+"/core", 0o700))
	must(t, os.MkdirAll(source+"/shell", 0o700))
	must(t, os.WriteFile(source+"/core/index.mjs", []byte("export {};\n"), 0o600))
	must(t, os.WriteFile(source+"/shell/chrome-headless-shell", []byte("#!/bin/sh\n"), 0o755))
	coreDigest, err := treeDigest(source + "/core")
	must(t, err)
	shellDigest, err := treeDigest(source + "/shell")
	must(t, err)
	tarball, zipped := archives(t, source+"/core", source+"/shell")

	config := &Config{Workspace: workspace, Tools: []string{"browser_use"}}
	if guidance := BrowserGuidance(config); !strings.Contains(guidance, "/settings") || len(guidance) > 71 {
		t.Fatal(guidance)
	}
	step := installStep{context.Background(), t.TempDir(), workspace}
	bad := serveRelease(t, tarball, zipped, coreDigest, strings.Repeat("0", 64))
	if err := step.installBrowser(bad, false); err == nil || browserInstalled(workspace) != "" {
		t.Fatal("a wrong checksum was installed", err)
	}
	step.root = t.TempDir()
	must(t, step.installBrowser(serveRelease(t, tarball, zipped, coreDigest, shellDigest), false))
	if !ExtensionInstalled("browser", workspace) || BrowserGuidance(config) != "" {
		t.Fatal(BrowserGuidance(config))
	}
	if disabled := BrowserGuidance(&Config{Workspace: workspace}); disabled != "" {
		t.Fatal(disabled)
	}
}

func TestBrowserExtensionRefusesUnsafeEntries(t *testing.T) {
	budget := int64(4)
	for _, name := range []string{"package/../x", "other/x", "package//etc/x"} {
		if extractEntry(t.TempDir(), "package/", name, 0o600, strings.NewReader("x"), &budget) == nil {
			t.Error(name)
		}
	}
	if extractEntry(t.TempDir(), "package/", "package/big", 0o600, strings.NewReader("12345"), &budget) == nil {
		t.Error("size limit")
	}
}

// Run with SPORE_BROWSER_CORE and SPORE_BROWSER_SHELL set to a local
// playwright-core and headless shell. It downloads nothing from the internet.
func TestBrowserUseRealChromium(t *testing.T) {
	core, shell := os.Getenv("SPORE_BROWSER_CORE"), os.Getenv("SPORE_BROWSER_SHELL")
	if core == "" || shell == "" {
		t.Skip("set SPORE_BROWSER_CORE and SPORE_BROWSER_SHELL")
	}
	t.Setenv("HOME", t.TempDir())
	workspace := t.TempDir()
	release, err := browserReleaseForHost()
	must(t, err)
	tarball, zipped := archives(t, core, shell)
	// The pinned digests must match the real runtime.
	local := serveRelease(t, tarball, zipped, release.coreDigest, release.shellDigest)
	must(t, installStep{t.Context(), t.TempDir(), workspace}.installBrowser(local, false))

	site := httptest.NewServer(http.HandlerFunc(func(writer http.ResponseWriter, request *http.Request) {
		writer.Header().Set("Content-Type", "text/html")
		switch request.URL.Path {
		case "/moved":
			http.Redirect(writer, request, "/", http.StatusFound)
		case "/metadata":
			http.Redirect(writer, request, "http://169.254.169.254/", http.StatusFound)
		case "/report":
			writer.Header().Set("Content-Disposition", `attachment; filename="report.txt"`)
			_, _ = writer.Write([]byte("report"))
		case "/files":
			_, _ = writer.Write([]byte(`<button id="all" onclick="for(let i=0;i<6;i++){const a=document.createElement('a');a.href='/report';a.download='';a.click()}for(let i=0;i<3;i++){const a=document.createElement('a');a.href=window.URL.createObjectURL(new Blob(['blob']));a.download='note.txt';a.click()}">All</button>`))
		default:
			_, _ = writer.Write([]byte(`<title>Fixture</title><input id="who"><button id="go" onclick="out.textContent='hello '+who.value">Go</button><p id="out">waiting</p>`))
		}
	}))
	defer site.Close()

	// Use the profile of a real session, which has more mounts than a bare one.
	defaults := DefaultConfig()
	config := &defaults
	config.Workspace, config.StateDir = workspace, t.TempDir()
	config.SandboxNetwork, config.Tools = true, []string{"browser_use"}
	// A real session has this folder, and the sandbox then mounts it noexec. In
	// the workspace, the sandbox also scans it for secret files.
	must(t, os.MkdirAll(filepath.Join(workspace, DownloadsWorkspaceDirectory), 0o700))
	tool, err := NewBrowserUse(config)
	must(t, err)
	defer tool.Close()
	environment, err := sandbox.NewBubblewrapBackend(os.Args[0]).Create(t.Context(), applicationProfile(config, ""))
	must(t, err)
	defer testutil.Call(t, environment.Shutdown)
	call := func(arguments string) (string, error) {
		return tool.Execute(t.Context(), []byte(arguments), environment)
	}
	run := func(command, want string) {
		t.Helper()
		output, err := call(`{"action":"run","command":` + command + `}`)
		if err != nil || !strings.Contains(output, want) {
			t.Fatalf("%s: %s %v", command, output, err)
		}
	}
	_, err = call(`{"action":"start","timeout_ms":30000}`)
	must(t, err)
	run(`{"command":"navigate","url":"`+site.URL+`/moved"}`, `"ok":true`)
	run(`{"command":"type","selector":"#who","text":"spore"}`, `"ok":true`)
	run(`{"command":"click","selector":"#go"}`, `"ok":true`)
	// The model gets a picture of the page after a command.
	if part, ok := tool.Screen(); !ok || part.MediaType != "image/png" {
		t.Fatal("no picture of the page")
	}
	run(`{"command":"read","selector":"#out"}`, "hello spore")
	run(`{"command":"evaluate","text":"document.cookie='kept=1'; document.title"}`, `"value":"Fixture"`)
	_, err = call(`{"action":"start"}`)
	must(t, err)
	run(`{"command":"evaluate","text":"document.cookie"}`, "kept=1")
	// Text has a size only when the sandbox finds a font.
	run(`{"command":"evaluate","text":"(()=>{const s=document.createElement('span');s.textContent='WWWW';document.body.append(s);return s.getBoundingClientRect().width>10})()"}`, `"value":true`)
	tool.sessionID = func() string { return "s1" }
	run(`{"command":"screenshot","path":"page.png"}`, `"preview":"`+SessionImagePrefix+"s1/")
	if data, err := os.ReadFile(workspace + "/" + BrowserUseDirectory + "/page.png"); err != nil || !bytes.HasPrefix(data, []byte("\x89PNG")) {
		t.Fatal(err)
	}
	// A model can send the command as quoted JSON.
	run(`"{\"command\": \"wait\", \"milliseconds\": 10}"`, `"ok":true`)
	run(`{"command":"navigate","url":"`+site.URL+`/metadata"}`, `"ok":false`)
	// A web page cannot move to a local file.
	must(t, os.WriteFile(workspace+"/local.txt", []byte("LOCALMARKER"), 0o600))
	_, err = call(`{"action":"run","command":{"command":"evaluate","text":"setTimeout(()=>{location.href='file:///workspace/local.txt'},100); 1"}}`)
	must(t, err)
	run(`{"command":"wait","milliseconds":1000}`, `"ok":true`)
	output, err := call(`{"action":"run","command":{"command":"read"}}`)
	must(t, err)
	if strings.Contains(output, "LOCALMARKER") || strings.Contains(output, "file:") {
		t.Fatal("a web page read a local file: " + output)
	}
	// Downloads are off by default.
	run(`{"command":"navigate","url":"`+site.URL+`/files"}`, `"ok":true`)
	run(`{"command":"click","selector":"#all"}`, "enable Browser downloads")
	if entries, err := os.ReadDir(config.DownloadDir()); err != nil || len(entries) != 0 {
		t.Fatal(entries, err)
	}
	config.BrowserDownloads = true
	saving, err := NewBrowserUse(config)
	must(t, err)
	defer saving.Close()
	tool.Close()
	tool = saving
	_, err = call(`{"action":"start","timeout_ms":30000}`)
	must(t, err)
	run(`{"command":"navigate","url":"`+site.URL+`/files"}`, `"ok":true`)
	run(`{"command":"click","selector":"#all"}`, `"downloads"`)
	run(`{"command":"wait","milliseconds":1000}`, `"ok":true`)
	run(`{"command":"navigate","url":"`+site.URL+`/report"}`, `"downloads"`)
	entries, err := os.ReadDir(config.DownloadDir())
	must(t, err)
	// Six named by the server, three blobs, and one from the direct address.
	if len(entries) != 10 {
		t.Fatal(entries)
	}
	for _, entry := range entries {
		info, err := entry.Info()
		must(t, err)
		if info.Mode() != 0o600 || info.Size() == 0 {
			t.Fatal(entry.Name(), info.Mode(), info.Size())
		}
	}
	// A name that the sandbox treats as secret must not stop the browser.
	run(`{"command":"evaluate","text":"for(const n of ['server.pem','id_rsa']){const a=document.createElement('a');a.href=window.URL.createObjectURL(new Blob(['x']));a.download=n;a.click()}; 1"}`, `"downloads"`)
	run(`{"command":"read"}`, `"ok":true`)
	_, err = call(`{"action":"start","fresh":true}`)
	must(t, err)
	run(`{"command":"navigate","url":"`+site.URL+`/"}`, `"ok":true`)
	run(`{"command":"evaluate","text":"document.cookie"}`, `"value":""`)
	_, err = call(`{"action":"close"}`)
	must(t, err)
}

// TestMain lets the test binary serve as the sandbox worker.
func TestMain(m *testing.M) {
	if len(os.Args) > 1 && os.Args[1] == "--execution-worker" {
		if err := sandbox.WorkerMain(); err != nil {
			os.Exit(1)
		}
		return
	}
	os.Exit(m.Run())
}

func TestEnabledBrowserUseWithoutExtensionIsNotRegistered(t *testing.T) {
	t.Setenv("HOME", t.TempDir())
	app := liveApp(t, func(c *Config) { c.Tools = []string{"read", "browser_use"} })
	for _, tool := range app.Tools() {
		if tool.Definition().Name == "browser_use" {
			t.Fatal("browser_use was registered without the extension")
		}
	}
}

func TestEnabledComputerUseRegistersItsTools(t *testing.T) {
	app := liveApp(t, func(c *Config) { c.Tools = []string{"read", "computer_use"} })
	config := app.Config()
	found := 0
	for _, tool := range app.Tools() {
		if name := tool.Definition().Name; name == "computer_use" && slices.Contains(config.EffectiveTools(), name) {
			found++
		}
	}
	if found != 1 {
		t.Fatal(found, config.EffectiveTools())
	}
}

func TestBrowserExtensionSettingToggles(t *testing.T) {
	app := liveApp(t, func(c *Config) {})
	if app.Config().BrowserDownloads {
		t.Fatal("browser downloads are on by default")
	}
	for _, value := range []string{"true", "false"} {
		apply(t, app, "browser_downloads", value)
		if got := app.Config().BrowserDownloads; got != (value == "true") {
			t.Fatal(value, got)
		}
		apply(t, app, "extensions.browser", value)
		if got := app.Config().Extensions.Browser; got != (value == "true") {
			t.Fatal(value, got)
		}
	}
}
