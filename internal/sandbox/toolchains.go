package sandbox

import (
	"fmt"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
)

const (
	toolchainBin   = "/opt/spore-toolchains/bin"
	toolchainCache = "/output/toolchains"
)

var toolchainCommands = []string{
	"python3", "python", "pip3", "pip", "uv", "go", "gofmt", "rustup", "cargo",
	"rustc", "rustfmt", "cargo-fmt", "cargo-clippy", "clippy-driver",
	"cargo-audit", "ouro", "typst", "node", "nodejs", "npm", "npx", "corepack",
	"pnpm", "yarn", "bun", "bunx", "deno", "tsc", "tsserver", "tsx", "ts-node",
}

var javascriptCommands = []string{
	"node", "nodejs", "npm", "npx", "corepack", "pnpm", "yarn", "tsc", "tsserver", "tsx", "ts-node",
}

var rustCommands = []string{"rustc", "cargo", "rustfmt", "cargo-fmt", "cargo-clippy", "clippy-driver"}

// protectedName reports a file or directory that holds secrets.
func protectedName(name string) bool {
	return name == ".env" || strings.HasPrefix(name, ".env.") || slices.Contains([]string{
		".ssh", ".aws", ".azure", ".kube", ".gnupg", ".netrc", ".npmrc", "npmrc",
		"pip.conf", "pip.ini", ".pypirc", ".git-credentials", "credentials.toml",
	}, name)
}

type mountPair struct{ source, target string }

// toolchains are the host compilers that the sandbox can read.
type toolchains struct {
	mounts        []mountPair
	environment   map[string]string
	aliases       map[string]string
	rustupDefault string
	libraries     map[string]bool // see hasPythonLibrary
}

type trust struct {
	home, workspace string
	references      []string
}

// pathWithin is within, but an empty root holds nothing.
func pathWithin(path, root string) bool { return root != "" && within(path, root) }

// allows refuses a source that is broad, holds secrets, or is part of the
// shared roots.
func (t trust) allows(path string) bool {
	if !filepath.IsAbs(path) || slices.Contains(components(path), "..") {
		return false
	}
	path = filepath.Clean(path)
	if slices.Contains([]string{"/", "/opt", "/srv", "/var", "/tmp", "/home", "/root", "/mnt", "/media", "/run"}, path) {
		return false
	}
	relative := path
	if t.home != "" {
		if within(t.home, path) {
			return false
		}
		for _, directory := range []string{".local", ".config", ".cache", ".cargo", ".rustup"} {
			if path == join(t.home, directory) {
				return false
			}
		}
		if below, ok := stripPrefix(path, t.home); ok {
			relative = below
		}
	}
	for _, root := range append([]string{t.workspace}, t.references...) {
		if within(root, path) || pathWithin(path, root) {
			return false
		}
	}
	for _, root := range []string{"/workspace", "/references", "/output", "/proc", "/dev", "/etc", "/opt/spore-toolchains"} {
		if within(path, root) {
			return false
		}
	}
	return !slices.ContainsFunc(components(relative), func(name string) bool {
		return name == ".spore" || protectedName(name)
	})
}

func isExecutable(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().IsRegular() && info.Mode().Perm()&0o111 != 0
}

func isRegular(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().IsRegular()
}

// hasPythonLibrary reports a standard library below prefix. A system prefix
// lists many files, so libraries keeps the answer for one discovery.
func hasPythonLibrary(prefix string, libraries map[string]bool) bool {
	found, known := libraries[prefix]
	if !known {
		entries, _ := os.ReadDir(prefix + "/lib")
		found = slices.ContainsFunc(entries, func(entry os.DirEntry) bool {
			return strings.HasPrefix(entry.Name(), "python") && isRegular(prefix+"/lib/"+entry.Name()+"/os.py")
		})
		libraries[prefix] = found
	}
	return found
}

// installationRoot is the tree that a command needs, or "" when the file is
// enough.
func installationRoot(executable, name string, libraries map[string]bool) string {
	javascript := slices.Contains(javascriptCommands, name)
	if javascript {
		for path := executable; path != "/" && path != "."; path = filepath.Dir(path) {
			if filepath.Base(path) == "node_modules" {
				return path
			}
		}
	}
	bin := filepath.Dir(executable)
	prefix := filepath.Dir(bin)
	if filepath.Base(bin) != "bin" || prefix == "/" {
		return ""
	}
	python := slices.Contains([]string{"python", "python3", "pip", "pip3"}, name)
	if python && !isRegular(prefix+"/pyvenv.cfg") {
		python = hasPythonLibrary(prefix, libraries)
	}
	golang := (name == "go" || name == "gofmt") && isDirectory(prefix+"/src/runtime") && isDirectory(prefix+"/pkg/tool")
	node := javascript && isRegular(prefix+"/bin/node") && isDirectory(prefix+"/lib/node_modules")
	rust := slices.Contains(rustCommands, name) && isDirectory(prefix+"/lib/rustlib")
	if python || golang || node || rust {
		return prefix
	}
	return ""
}

func (t *toolchains) addMount(source, target string) {
	if source == target && within(source, "/usr") {
		return
	}
	covers := func(outer, inner mountPair) bool {
		relative, ok := stripPrefix(inner.target, outer.target)
		return ok && inner.source == join(outer.source, relative)
	}
	added := mountPair{source, target}
	if slices.ContainsFunc(t.mounts, func(old mountPair) bool { return covers(old, added) }) {
		return
	}
	t.mounts = slices.DeleteFunc(t.mounts, func(old mountPair) bool { return covers(added, old) })
	t.mounts = append(t.mounts, added)
}

func (t *toolchains) addCommand(name, candidate string, trusted trust, bins map[string]bool) (bool, error) {
	if !filepath.IsAbs(candidate) {
		return false, nil
	}
	parent, err := canonical(filepath.Dir(candidate))
	if err != nil {
		return false, nil
	}
	candidate = join(parent, filepath.Base(candidate))
	executable, err := canonical(candidate)
	if err != nil || !isExecutable(executable) || !trusted.allows(candidate) || !trusted.allows(executable) {
		return false, nil
	}
	root := installationRoot(candidate, name, t.libraries)
	if root == "" {
		root = installationRoot(executable, name, t.libraries)
	}
	if root == "" {
		t.addMount(executable, executable)
		t.aliases[name] = executable
		return true, nil
	}
	source, err := canonical(root)
	if err != nil {
		return false, err
	}
	if !trusted.allows(source) || !trusted.allows(root) {
		return false, nil
	}
	t.addMount(source, root)
	t.addMount(source, source)
	if base := installationRoot(executable, name, t.libraries); base != "" {
		baseSource, err := canonical(base)
		if err != nil {
			return false, err
		}
		if !trusted.allows(baseSource) {
			return false, nil
		}
		t.addMount(baseSource, base)
		t.addMount(baseSource, baseSource)
	}
	t.addMount(executable, executable)
	if isDirectory(root + "/bin") {
		bins[root+"/bin"] = true
	}
	entry := executable
	if isRegular(root + "/pyvenv.cfg") {
		entry = candidate
	}
	t.aliases[name] = entry
	if name == "go" {
		t.environment["GOROOT"] = root
	}
	return true, nil
}

func channelName(name string) bool {
	for _, b := range []byte(name) {
		if (b < 'a' || b > 'z') && (b < 'A' || b > 'Z') && (b < '0' || b > '9') && b != '-' && b != '_' && b != '.' {
			return false
		}
	}
	return name != "" && name != "." && name != ".."
}

func defaultToolchain(settings string) string {
	info, err := os.Stat(settings)
	if err != nil || info.Size() > 65536 {
		return ""
	}
	data, err := os.ReadFile(settings)
	if err != nil {
		return ""
	}
	for _, line := range textLines(string(data)) {
		key, value, found := strings.Cut(line, "=")
		if found && strings.TrimSpace(key) == "default_toolchain" {
			return strings.Trim(strings.TrimSpace(value), `"`)
		}
	}
	return ""
}

// discoverToolchains finds the compilers in the host environment. getenv
// reads one host variable.
func discoverToolchains(workspace string, references []string, getenv func(string) string) (toolchains, error) {
	found := toolchains{environment: map[string]string{}, aliases: map[string]string{}, libraries: map[string]bool{}}
	home := getenv("HOME")
	if home != "" {
		if resolved, err := canonical(home); err == nil {
			home = resolved
		}
	}
	trusted := trust{home, workspace, references}
	search := filepath.SplitList(getenv("PATH"))
	bins := map[string]bool{}
	for _, name := range toolchainCommands {
		var candidates []string
		if name == "ouro" && getenv("OURO_BIN") != "" {
			candidates = append(candidates, getenv("OURO_BIN"))
		}
		for _, directory := range search {
			if filepath.IsAbs(directory) {
				candidates = append(candidates, join(directory, name))
			}
		}
		for _, candidate := range candidates {
			added, err := found.addCommand(name, candidate, trusted, bins)
			if err != nil {
				return found, err
			}
			if added {
				break
			}
		}
	}
	rustup := getenv("RUSTUP_HOME")
	if rustup == "" && home != "" {
		rustup = join(home, ".rustup")
	}
	if rustup != "" {
		source, err := canonical(rustup + "/toolchains")
		if err == nil && trusted.allows(source) && isDirectory(source) {
			found.addMount(source, toolchainCache+"/rustup/toolchains")
			found.environment["RUSTUP_HOME"] = toolchainCache + "/rustup"
			selected := getenv("RUSTUP_TOOLCHAIN")
			if selected == "" {
				selected = defaultToolchain(rustup + "/settings.toml")
			}
			if channelName(selected) {
				found.rustupDefault = selected
			}
		}
	}
	path := []string{toolchainBin, toolchainCache + "/cargo/bin", toolchainCache + "/go/bin", "/output/home/.local/bin"}
	path = append(path, slices.Sorted(maps.Keys(bins))...)
	path = append(path, "/usr/local/bin", "/usr/bin", "/bin")
	if slices.ContainsFunc(path, func(entry string) bool { return strings.ContainsRune(entry, ':') }) {
		return found, denied("toolchain PATH is not representable")
	}
	found.environment["PATH"] = strings.Join(path, ":")
	for key, directory := range map[string]string{
		"CARGO_HOME": "cargo", "GOPATH": "go", "GOCACHE": "go-build",
		"GOMODCACHE": "go/pkg/mod", "PIP_CACHE_DIR": "pip",
		"PYTHONPYCACHEPREFIX": "pycache", "npm_config_cache": "npm",
	} {
		found.environment[key] = toolchainCache + "/" + directory
	}
	return found, nil
}

// prepare makes the private cache directories below the output directory.
func (t *toolchains) prepare(output string) error {
	root := output + "/toolchains"
	for _, name := range []string{"cargo", "go/pkg/mod", "go-build", "pip", "pycache", "npm", "rustup"} {
		if err := os.MkdirAll(root+"/"+name, fs.ModePerm); err != nil {
			return err
		}
	}
	if err := os.MkdirAll(output+"/home", fs.ModePerm); err != nil {
		return err
	}
	if t.rustupDefault != "" {
		settings := fmt.Sprintf("version = \"12\"\ndefault_toolchain = \"%s\"\n", t.rustupDefault)
		if err := os.WriteFile(root+"/rustup/settings.toml", []byte(settings), 0o666); err != nil {
			return err
		}
	}
	return ValidateShellEnvironment(t.environment)
}

// arguments are the Bubblewrap arguments of the toolchains.
func (t *toolchains) arguments() []string {
	var out []string
	for _, mount := range t.mounts {
		out = append(out, "--ro-bind", mount.source, mount.target)
	}
	if t.environment == nil {
		return out
	}
	out = append(out, "--dir", toolchainBin)
	for _, name := range slices.Sorted(maps.Keys(t.aliases)) {
		out = append(out, "--symlink", t.aliases[name], toolchainBin+"/"+name)
	}
	for _, key := range slices.Sorted(maps.Keys(t.environment)) {
		out = append(out, "--setenv", key, t.environment[key])
	}
	return out
}
