package harness

// The browser extension is a pinned playwright-core and a headless Chromium.
// Node comes from the host.

import (
	"archive/tar"
	"archive/zip"
	"compress/gzip"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	browserExtensionName   = "browser"
	playwrightVersion      = "1.63.0"
	maxBrowserDownload     = 256 << 20
	maxBrowserExtracted    = 1 << 30
	browserShellExecutable = "headless-shell/chrome-headless-shell"
)

// browserRelease names the two archives. A digest covers the extracted names
// and contents, so it does not depend on how an archive was built.
type browserRelease struct {
	coreURL, coreDigest, shellURL, shellDigest string
}

var browserReleases = map[string]browserRelease{
	"amd64": {
		"https://registry.npmjs.org/playwright-core/-/playwright-core-" + playwrightVersion + ".tgz", "6bf8e6d392f411f43046a5688021a5ed083fea9129f2f84dbff5aee88b2de728",
		"https://cdn.playwright.dev/builds/cft/153.0.8010.12/linux64/chrome-headless-shell-linux64.zip", "027aa7f4d2f2e8b4ce3750b5e17a75f7d9580521e9b6494b203f59bfb6e3fa4e",
	},
}

// browserExtensionDir is the version directory. No part of it may be a link or
// writable by other users.
func browserExtensionDir(workspace string) (string, error) {
	home := os.Getenv("HOME")
	if !filepath.IsAbs(home) {
		return "", errors.New("absolute HOME required")
	}
	path, err := filepath.EvalSymlinks(home)
	if err != nil {
		return "", err
	}
	for _, name := range []string{".local", "share", "spore", "browser", playwrightVersion} {
		path = filepath.Join(path, name)
		info, err := os.Lstat(path)
		if errors.Is(err, fs.ErrNotExist) {
			continue
		}
		if err != nil {
			return "", err
		}
		if !info.IsDir() || info.Mode().Perm()&0o022 != 0 {
			return "", errors.New("browser extension directory is a link or writable by other users: " + path)
		}
	}
	canonical, err := filepath.EvalSymlinks(workspace)
	if err != nil {
		return "", err
	}
	if relative, err := filepath.Rel(canonical, path); err != nil || filepath.IsLocal(relative) {
		return "", errors.New("installation directory is inside workspace")
	}
	return path, nil
}

// browserInstalled returns the extension directory, or an empty string.
func browserInstalled(workspace string) string {
	directory, err := browserExtensionDir(workspace)
	if err != nil || !extensionExecutable(filepath.Join(directory, browserShellExecutable), workspace) {
		return ""
	}
	if info, err := os.Stat(filepath.Join(directory, "playwright-core", "index.mjs")); err != nil || !info.Mode().IsRegular() {
		return ""
	}
	return directory
}

// hostNode is the first trusted node on PATH.
func hostNode(workspace string) string { return hostProgram(workspace, "node") }

// hostProgram is the first trusted program with a name on PATH.
func hostProgram(workspace, name string) string {
	for _, directory := range filepath.SplitList(os.Getenv("PATH")) {
		path := filepath.Join(directory, name)
		if filepath.IsAbs(directory) && extensionExecutable(path, workspace) {
			if resolved, err := filepath.EvalSymlinks(path); err == nil {
				return resolved
			}
		}
	}
	return ""
}

// BrowserGuidance says why an enabled browser_use tool is not available. It is
// empty when the tool is disabled or ready. The status line shows one line, so
// each message must fit in 80 columns.
func BrowserGuidance(config *Config) string {
	switch {
	case !slices.Contains(config.EffectiveTools(), "browser_use"):
		return ""
	case browserInstalled(config.Workspace) == "":
		return "browser_use: open /settings > Extensions > Browser, press i to install"
	case hostNode(config.Workspace) == "":
		return "browser_use: install Node 20+ on PATH, then restart Spore"
	}
	return ""
}

func (s installStep) installBrowser(release browserRelease, httpsOnly bool) error {
	if hostNode(s.workspace) == "" {
		return errors.New("browser setup requires Node 20 or later on PATH")
	}
	directory, err := browserExtensionDir(s.workspace)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(directory), 0o700); err != nil {
		return err
	}
	staging, err := os.MkdirTemp(filepath.Dir(directory), ".install-")
	if err != nil {
		return err
	}
	defer cleanup.RemoveAll(staging)
	for _, part := range []struct {
		url, digest, name, prefix string
		extract                   func(archive, directory, prefix string) error
	}{
		{release.coreURL, release.coreDigest, "playwright-core", "package/", extractTarGz},
		{release.shellURL, release.shellDigest, "headless-shell", "chrome-headless-shell-linux64/", extractZip},
	} {
		archive := filepath.Join(s.root, part.name+".archive")
		if _, err := s.download(part.url, archive, maxBrowserDownload, httpsOnly); err != nil {
			return err
		}
		target := filepath.Join(staging, part.name)
		ReportInstallProgress(s.ctx, InstallProgress{Stage: "Extracting " + part.name})
		if err := part.extract(archive, target, part.prefix); err != nil {
			return fmt.Errorf("cannot extract %s: %w", part.name, err)
		}
		digest, err := treeDigest(target)
		if err != nil {
			return err
		}
		if digest != part.digest {
			return errors.New("extension checksum mismatch: " + part.name)
		}
	}
	// A directory that is incomplete or damaged is replaced by the checked one.
	if err := os.RemoveAll(directory); err != nil {
		return err
	}
	if err := os.Rename(staging, directory); err != nil {
		return err
	}
	if browserInstalled(s.workspace) == "" {
		return errors.New("the installed browser is not executable")
	}
	return nil
}

// extractEntry writes one regular file below directory and counts its bytes.
func extractEntry(directory, prefix, name string, mode fs.FileMode, content io.Reader, budget *int64) error {
	relative, ok := strings.CutPrefix(name, prefix)
	if !ok || !filepath.IsLocal(relative) {
		return errors.New("unexpected archive entry " + name)
	}
	path := filepath.Join(directory, relative)
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	permissions := fs.FileMode(0o600)
	if mode&0o111 != 0 {
		permissions = 0o700
	}
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, permissions)
	if err != nil {
		return err
	}
	written, err := io.Copy(file, io.LimitReader(content, *budget+1))
	*budget -= written
	if err == nil && *budget < 0 {
		err = errors.New("extension archive is too large")
	}
	return errors.Join(err, file.Close())
}

func extractTarGz(archive, directory, prefix string) error {
	file, err := os.Open(archive)
	if err != nil {
		return err
	}
	defer cleanup.Close(file)
	compressed, err := gzip.NewReader(file)
	if err != nil {
		return err
	}
	budget := int64(maxBrowserExtracted)
	for reader := tar.NewReader(compressed); ; {
		header, err := reader.Next()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			return err
		}
		switch header.Typeflag {
		case tar.TypeDir:
		case tar.TypeReg:
			if err := extractEntry(directory, prefix, header.Name, header.FileInfo().Mode(), reader, &budget); err != nil {
				return err
			}
		default:
			return errors.New("unexpected archive entry " + header.Name)
		}
	}
}

func extractZip(archive, directory, prefix string) error {
	reader, err := zip.OpenReader(archive)
	if err != nil {
		return err
	}
	defer cleanup.Close(reader)
	budget := int64(maxBrowserExtracted)
	for _, entry := range reader.File {
		if entry.FileInfo().IsDir() {
			continue
		}
		if !entry.Mode().IsRegular() {
			return errors.New("unexpected archive entry " + entry.Name)
		}
		content, err := entry.Open()
		if err != nil {
			return err
		}
		err = extractEntry(directory, prefix, entry.Name, entry.Mode(), content, &budget)
		cleanup.Close(content)
		if err != nil {
			return err
		}
	}
	return nil
}

// treeDigest hashes the sorted relative names and file contents.
func treeDigest(root string) (string, error) {
	var names []string
	err := filepath.WalkDir(root, func(path string, entry fs.DirEntry, err error) error {
		if err != nil || entry.IsDir() {
			return err
		}
		if !entry.Type().IsRegular() {
			return errors.New("unexpected file in extension: " + path)
		}
		names = append(names, strings.TrimPrefix(path, root+string(filepath.Separator)))
		return nil
	})
	if err != nil {
		return "", err
	}
	slices.Sort(names)
	tree := sha256.New()
	for _, name := range names {
		file, err := os.Open(filepath.Join(root, name))
		if err != nil {
			return "", err
		}
		content := sha256.New()
		_, err = io.Copy(content, file)
		cleanup.Close(file)
		if err != nil {
			return "", err
		}
		// A hash writer never fails.
		_, _ = fmt.Fprintf(tree, "%s\x00%x\n", name, content.Sum(nil))
	}
	return fmt.Sprintf("%x", tree.Sum(nil)), nil
}

func browserReleaseForHost() (browserRelease, error) {
	release, ok := browserReleases[runtime.GOARCH]
	if !ok {
		return release, errors.New("the browser extension supports only amd64")
	}
	return release, nil
}
