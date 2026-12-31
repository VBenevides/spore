//go:build unix

package sandbox

import (
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/testutil"
)

// toolHome is a canonical fixture with a home and a workspace beside it.
func toolHome(t *testing.T) (root, home string) {
	t.Helper()
	root, err := canonical(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	return root, folder(t, root+"/home")
}

func program(t *testing.T, path string) {
	t.Helper()
	folder(t, filepath.Dir(path))
	put(t, path, "#!/bin/sh\nexit 0\n")
	if err := os.Chmod(path, 0o755); err != nil {
		t.Fatal(err)
	}
}

func symlinked(t *testing.T, target, path string) {
	t.Helper()
	folder(t, filepath.Dir(path))
	if err := os.Symlink(target, path); err != nil {
		t.Fatal(err)
	}
}

func discover(t *testing.T, workspace, home, path string, more ...string) toolchains {
	t.Helper()
	environment := map[string]string{"HOME": home, "PATH": path, "OPENAI_API_KEY": "must-not-leak"}
	for index := 0; index+1 < len(more); index += 2 {
		environment[more[index]] = more[index+1]
	}
	found, err := discoverToolchains(workspace, nil, func(key string) string { return environment[key] })
	if err != nil {
		t.Fatal(err)
	}
	return found
}

func mounted(found toolchains, source string) bool {
	return slices.ContainsFunc(found.mounts, func(mount mountPair) bool { return mount.source == source })
}

func TestToolchainDiscoveryFollowsTheHost(t *testing.T) {
	root, home := toolHome(t)
	bin := home + "/.local/bin"
	typst := bin + "/typst"
	program(t, typst)
	program(t, bin+"/unrelated")
	found := discover(t, root+"/workspace", home, bin)
	if found.aliases["typst"] != typst || !mounted(found, typst) || mounted(found, bin) || found.aliases["unrelated"] != "" {
		t.Error("typst", found.mounts, found.aliases)
	}
	testutil.Check(t, os.Remove(typst))
	if found = discover(t, root+"/workspace", home, bin); found.aliases["typst"] != "" || mounted(found, typst) {
		t.Error("a removed tool stays", found.aliases)
	}
}

func TestToolchainPathBoundaries(t *testing.T) {
	trusted := trust{home: "/home/developer", workspace: "/home/developer/project"}
	for _, path := range []string{"/", "/home", "/home/developer", "/home/developer/.local", "/home/developer/.config",
		"/home/developer/.cargo", "/opt", "/tmp", "/etc/go", "/output/go", "/opt/spore-toolchains/go",
		"/home/developer/project/.venv", "/home/developer/.ssh/ouro", "/home/developer/.spore/ouro", "/home/developer/bin/../ouro"} {
		if trusted.allows(path) {
			t.Error("allowed", path)
		}
	}
	if !trusted.allows("/home/developer/.cargo/bin/rustup") {
		t.Error("refused rustup")
	}
	trusted.references = []string{"/opt/ref"}
	if trusted.allows("/opt/ref/bin/node") {
		t.Error("allowed a reference root")
	}
}

func TestToolchainLayouts(t *testing.T) {
	root, home := toolHome(t)
	workspace := root + "/workspace"

	prefix := home + "/node"
	bin := prefix + "/bin"
	program(t, bin+"/node")
	npm := prefix + "/lib/node_modules/npm/bin/npm-cli.js"
	tsc := prefix + "/lib/node_modules/typescript/bin/tsc"
	program(t, npm)
	program(t, tsc)
	symlinked(t, npm, bin+"/npm")
	symlinked(t, tsc, bin+"/tsc")
	found := discover(t, workspace, home, bin)
	if found.aliases["node"] != bin+"/node" || found.aliases["npm"] != npm || found.aliases["tsc"] != tsc ||
		!slices.Equal(found.mounts, []mountPair{{prefix, prefix}}) || found.environment["OPENAI_API_KEY"] != "" ||
		found.environment["npm_config_cache"] != "/output/toolchains/npm" {
		t.Error("node", found.mounts, found.aliases)
	}
	arguments := found.arguments()
	link := slices.Index(arguments, npm)
	if !slices.Contains(arguments, "--ro-bind") || slices.Contains(arguments, "--bind") || slices.Contains(arguments, "must-not-leak") ||
		link < 1 || arguments[link-1] != "--symlink" || arguments[link+1] != "/opt/spore-toolchains/bin/npm" {
		t.Error(arguments)
	}

	base, venv := home+"/python", home+"/venv"
	program(t, base+"/bin/python3")
	folder(t, base+"/lib/python3.14")
	put(t, base+"/lib/python3.14/os.py", "")
	folder(t, venv+"/bin")
	put(t, venv+"/pyvenv.cfg", "home = base\n")
	symlinked(t, base+"/bin/python3", venv+"/bin/python3")
	found = discover(t, workspace, home, venv+"/bin")
	if found.aliases["python3"] != venv+"/bin/python3" || !slices.Contains(found.mounts, mountPair{venv, venv}) ||
		!slices.Contains(found.mounts, mountPair{base, base}) {
		t.Error("venv", found.mounts, found.aliases)
	}

	cargo, rustup := home+"/.cargo", home+"/.rustup"
	program(t, cargo+"/bin/rustup")
	symlinked(t, cargo+"/bin/rustup", cargo+"/bin/cargo")
	folder(t, rustup+"/toolchains/stable-test/lib/rustlib")
	put(t, rustup+"/settings.toml", "version = \"12\"\ndefault_toolchain = \"stable-test\"\n[overrides]\nsecret = \"private\"\n")
	found = discover(t, workspace, home, cargo+"/bin")
	if found.rustupDefault != "stable-test" || mounted(found, cargo) || mounted(found, rustup) ||
		!slices.Contains(found.mounts, mountPair{rustup + "/toolchains", "/output/toolchains/rustup/toolchains"}) ||
		found.environment["CARGO_HOME"] != "/output/toolchains/cargo" {
		t.Error("rustup", found.mounts, found.environment)
	}
	output := t.TempDir()
	if err := found.prepare(output); err != nil {
		t.Fatal(err)
	}
	if settings := contents(output + "/toolchains/rustup/settings.toml"); !strings.Contains(settings, "stable-test") || strings.Contains(settings, "secret") {
		t.Error(settings)
	}

	golang := home + "/sdk/go"
	program(t, golang+"/bin/go")
	folder(t, golang+"/src/runtime")
	folder(t, golang+"/pkg/tool")
	ouro, real := home+"/local/bin/ouro-custom", home+"/tools/ouro"
	program(t, real)
	symlinked(t, real, ouro)
	found = discover(t, workspace, home, golang+"/bin", "OURO_BIN", ouro)
	if found.environment["GOROOT"] != golang || found.aliases["ouro"] != real || mounted(found, filepath.Dir(ouro)) ||
		slices.ContainsFunc(found.mounts, func(mount mountPair) bool { return mount.target == ouro }) {
		t.Error("go and ouro", found.mounts, found.aliases)
	}
}

func TestToolchainRefusals(t *testing.T) {
	_, home := toolHome(t)
	workspace := home + "/project"
	program(t, workspace+"/bin/ouro")
	symlinked(t, workspace+"/bin", home+"/host-bin")
	if found := discover(t, workspace, home, home+"/host-bin"); len(found.mounts) != 0 || len(found.aliases) != 0 {
		t.Error("a workspace tool", found.mounts, found.aliases)
	}
	found, err := discoverToolchains("/workspace", nil, func(string) string { return "" })
	if err != nil || len(found.mounts) != 0 || len(found.aliases) != 0 {
		t.Error(found.mounts, err)
	}
	for _, name := range []string{"", ".", "..", "../stable", "stable\"\nsecret=1"} {
		if channelName(name) {
			t.Error("accepted", name)
		}
	}
}

func TestScratchOwnerMarkers(t *testing.T) {
	root := t.TempDir()
	marker := root + "/" + ScratchOwnerMarker
	for _, row := range []struct {
		content string
		want    OwnerState
	}{{"not json", OwnerUnknown}, {strings.Repeat("x", 4096), OwnerUnknown}, {`{"pid":4294967294,"start":1}`, OwnerDead}} {
		put(t, marker, row.content)
		if got := ScratchOwnerState(root); got != row.want {
			t.Error(row.content[:8], got)
		}
	}
	testutil.Check(t, os.Remove(marker))
	if err := ClaimScratch(root); err != nil {
		t.Fatal(err)
	}
	testutil.Check(t, os.Rename(marker, root+"/other"))
	symlinked(t, root+"/other", marker)
	if got := ScratchOwnerState(root); got != OwnerUnknown {
		t.Error("followed a link", got)
	}
}
