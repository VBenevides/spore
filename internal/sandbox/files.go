package sandbox

import (
	"crypto/sha256"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/policy"
)

const (
	maxTextRead   = 1 << 20
	maxRowBytes   = 50 * 1024
	maxReadWindow = 2000
)

// denyMatcher compiles the path rules. It returns nil when there is no rule.
// Rules that do not compile deny each access.
func (p *Profile) denyMatcher() (*policy.DenyMatcher, error) {
	paths := p.denyRules()
	if len(paths.DenyRead) == 0 && len(paths.DenyWrite) == 0 {
		return nil, nil
	}
	home := p.DenyHome
	if home == "" {
		var found bool
		if home, found = os.LookupEnv("HOME"); !found {
			return nil, nil
		}
	}
	matcher, err := paths.Matcher(home)
	if err != nil {
		return nil, denied("path rules are invalid: " + err.Error())
	}
	return matcher, nil
}

func (p *Profile) denyRules() policy.DenyPaths {
	if p.DenyPaths == nil {
		return policy.DefaultDenyPaths()
	}
	return *p.DenyPaths
}

func denyResolved(profile *Profile, resolved string, write bool) error {
	matcher, err := profile.denyMatcher()
	if matcher == nil || err != nil {
		return err
	}
	access := policy.Read
	if write {
		access = policy.Write
	}
	if denial, found := matcher.Check(resolved, access); found {
		return denied(fmt.Sprintf("path is permanently denied: %s matches %s rule %s", resolved, denial.List, quote(denial.Rule)))
	}
	return nil
}

// denyOpened checks the path that the open descriptor really has.
func denyOpened(file *os.File, profile *Profile, write bool) error {
	actual, err := os.Readlink("/proc/self/fd/" + strconv.Itoa(int(file.Fd())))
	if err != nil {
		if matcher, matchErr := profile.denyMatcher(); matcher == nil {
			return matchErr
		}
		return denied("cannot verify the opened path: " + err.Error())
	}
	return denyResolved(profile, actual, write)
}

// checkPrivateCapture keeps the output files of another environment private.
func checkPrivateCapture(profile *Profile, path string, write bool) error {
	capture := slices.ContainsFunc(components(path), func(name string) bool {
		return strings.HasPrefix(name, "spore-reduced-") || strings.HasPrefix(name, "spore-output-")
	})
	switch {
	case !capture:
		return nil
	case write:
		return denied("private output captures are read-only")
	}
	if own, err := canonical(profile.Scratch); err == nil && within(path, own) {
		return nil
	}
	return denied("private output captures belong to another environment")
}

// ResolvePath returns the real path of a tool argument, or denies it.
func ResolvePath(profile *Profile, path string, write bool) (string, error) {
	if path == "" || strings.TrimSpace(path) != path || strings.ContainsRune(path, 0) {
		return "", denied("invalid path; remove surrounding whitespace")
	}
	if slices.Contains(components(path), "..") {
		return "", denied("parent traversal is not allowed")
	}
	// Clean is safe: the path has no "..".
	candidate := filepath.Clean(join(profile.Workspace, path))
	resolved, err := canonical(candidate)
	if _, statErr := os.Stat(candidate); statErr != nil {
		var parent string
		if parent, err = canonical(filepath.Dir(candidate)); err == nil {
			resolved = join(parent, filepath.Base(candidate))
		}
	}
	if err != nil {
		return "", err
	}
	if err := denyResolved(profile, resolved, write); err != nil {
		return "", err
	}
	if err := checkPrivateCapture(profile, resolved, write); err != nil {
		return "", err
	}
	below := func(root string) bool { return within(resolved, root) }
	if profile.HostPaths || write && slices.ContainsFunc(profile.WritableRoots, below) {
		return resolved, nil
	}
	inReference := slices.ContainsFunc(profile.ReadOnlyRoots, below)
	if write && inReference || !below(profile.Workspace) && (write || !inReference) {
		return "", denied("path is outside the permitted tool roots")
	}
	return resolved, nil
}

// validateEditPath refuses a symbolic link in any part of an edit path.
func validateEditPath(profile *Profile, path string) error {
	candidate := join(profile.Workspace, path)
	for {
		info, err := os.Lstat(candidate)
		if err != nil {
			return err
		}
		if info.Mode()&fs.ModeSymlink != 0 {
			return denied("verified edits reject symlink paths")
		}
		parent := filepath.Dir(candidate)
		if parent == candidate {
			return nil
		}
		candidate = parent
	}
}

// createPlanParents makes the directories of a write below the plan directory.
func createPlanParents(profile *Profile, path string) error {
	relative, ok := stripPrefix(path, profile.Workspace)
	if !ok {
		relative = path
	}
	if strings.HasPrefix(relative, "/") {
		return nil
	}
	parts := components(relative)
	if len(parts) < 2 || parts[0] != policy.PlanDirectory || slices.Contains(parts, "..") {
		return nil
	}
	if err := denyResolved(profile, join(profile.Workspace, strings.Join(parts, "/")), true); err != nil {
		return err
	}
	current := profile.Workspace
	for _, part := range parts[:len(parts)-1] {
		current = join(current, part)
		info, err := os.Lstat(current)
		switch {
		case errors.Is(err, fs.ErrNotExist):
			if err := os.Mkdir(current, 0o777); err != nil {
				return err
			}
		case err != nil:
			return err
		case !info.IsDir():
			return nil
		}
	}
	return nil
}

func openForRead(profile *Profile, path string) (*os.File, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	if err := denyOpened(file, profile, false); err != nil {
		cleanup.Close(file)
		return nil, err
	}
	return file, nil
}

func writeFile(profile *Profile, path, content string) error {
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0o666)
	if err != nil {
		return err
	}
	defer cleanup.Close(file)
	// The check comes before the truncation.
	if err := denyOpened(file, profile, true); err != nil {
		return err
	}
	if err := file.Truncate(0); err != nil {
		return err
	}
	if _, err := file.WriteString(content); err != nil {
		return err
	}
	return file.Close()
}

// openRegular resolves and opens a regular file.
func openRegular(profile *Profile, path, message string) (*os.File, error) {
	resolved, err := ResolvePath(profile, path, false)
	if err != nil {
		return nil, err
	}
	file, err := openForRead(profile, resolved)
	if err != nil {
		return nil, err
	}
	if info, err := file.Stat(); err != nil || !info.Mode().IsRegular() {
		cleanup.Close(file)
		if err != nil {
			return nil, err
		}
		return nil, denied(message)
	}
	return file, nil
}

func digest(data []byte) string { return fmt.Sprintf("%x", sha256.Sum256(data)) }

func fingerprint(profile *Profile, path string) (string, error) {
	file, err := openRegular(profile, path, "check inputs must be regular files")
	if err != nil {
		return "", err
	}
	defer cleanup.Close(file)
	data, err := io.ReadAll(io.LimitReader(file, maxTextRead+1))
	if err != nil {
		return "", err
	}
	if len(data) > maxTextRead {
		return "", denied("check input exceeds 1 MiB")
	}
	return digest(data), nil
}

// document is an open document that the parser worker reads.
type document struct {
	file    *os.File
	size    int64
	changed time.Time
	data    []byte
}

// finish reads the rest and checks that the file did not change.
func (d *document) finish() ([]byte, error) {
	defer cleanup.Close(d.file)
	rest, err := io.ReadAll(io.LimitReader(d.file, documents.MaxInputBytes+1-int64(len(d.data))))
	if err != nil {
		return nil, err
	}
	d.data = append(d.data, rest...)
	if err := documents.CheckInputSize(int64(len(d.data))); err != nil {
		return nil, failed(err.Error())
	}
	after, err := d.file.Stat()
	if err != nil {
		return nil, err
	}
	if after.Size() != d.size || !after.ModTime().Equal(d.changed) {
		return nil, failed("document changed during reading; retry the read")
	}
	return d.data, nil
}

type textWindow struct {
	version    string
	start, end int
	rows       string
	cut        bool
}

func (w textWindow) body() string {
	return fmt.Sprintf("Version: %s\nRead-Range: %d-%d\n%s", w.version, w.start, w.end, w.rows)
}

// fileRead holds one of the three kinds of read.
type fileRead struct {
	directory *Output
	text      *textWindow
	document  *document
}

func readFile(profile *Profile, path string, offset, limit int) (fileRead, error) {
	return readFileWithLimit(profile, path, offset, limit, documents.MaxInputBytes)
}

func readFileWithLimit(profile *Profile, path string, offset, limit int, maxBytes int64) (fileRead, error) {
	var none fileRead
	if offset <= 0 || limit <= 0 || limit > maxReadWindow {
		return none, denied("offset must be positive; limit must be 1..2000")
	}
	resolved, err := ResolvePath(profile, path, false)
	if err != nil {
		return none, err
	}
	file, err := openForRead(profile, resolved)
	if err != nil {
		return none, err
	}
	keep := false
	defer func() {
		if !keep {
			cleanup.Close(file)
		}
	}()
	info, err := file.Stat()
	if err != nil {
		return none, err
	}
	if info.IsDir() {
		output, err := readDirectory(file, offset, limit)
		return fileRead{directory: &output}, err
	}
	if !info.Mode().IsRegular() {
		return none, denied("read requires a regular file or directory")
	}
	head, err := io.ReadAll(io.LimitReader(file, 8))
	if err != nil {
		return none, err
	}
	if documents.LooksLikeDocument(head, resolved) {
		if err := documents.CheckInputSize(info.Size()); err != nil {
			return none, failed(err.Error())
		}
		keep = true
		return fileRead{document: &document{file, info.Size(), info.ModTime(), head}}, nil
	}
	tooLarge := func() error {
		if maxBytes >= mib && maxBytes%mib == 0 {
			return denied(fmt.Sprintf("file exceeds the %d MiB read limit", maxBytes/mib))
		}
		return denied(fmt.Sprintf("file exceeds the %d byte read limit", maxBytes))
	}
	if info.Size() > maxBytes {
		return none, tooLarge()
	}
	rest, err := io.ReadAll(io.LimitReader(file, maxBytes-int64(len(head))+1))
	if err != nil {
		return none, err
	}
	data := append(head, rest...)
	if int64(len(data)) > maxBytes {
		return none, tooLarge()
	}
	if slices.Contains(data, 0) {
		return none, denied("binary files are not supported; read supports UTF-8 text, PDF, DOCX, spreadsheets, and directories")
	}
	if !utf8.Valid(data) {
		return none, denied("file is not UTF-8; read supports UTF-8 text, PDF, DOCX, spreadsheets, and directories")
	}
	rows, end, cut := numberedRows(string(data), offset, limit)
	return fileRead{text: &textWindow{digest(data), offset, end, rows, cut}}, nil
}

// textLines splits as Rust str::lines does.
func textLines(text string) []string {
	var lines []string
	for line := range strings.Lines(text) {
		if trimmed, ok := strings.CutSuffix(line, "\n"); ok {
			line = strings.TrimSuffix(trimmed, "\r")
		}
		lines = append(lines, line)
	}
	return lines
}

// numberedRows returns the window, the last line number, and whether more text
// follows.
func numberedRows(text string, offset, limit int) (string, int, bool) {
	var body strings.Builder
	end := 0
	lines := textLines(text)
	for index := offset - 1; index < len(lines); index++ {
		number := strconv.Itoa(index + 1)
		if index-(offset-1) >= limit || body.Len()+len(number)+len(lines[index])+3 > maxRowBytes {
			return body.String(), end, true
		}
		body.WriteString(number)
		body.WriteString(": ")
		body.WriteString(lines[index])
		body.WriteByte('\n')
		end = index + 1
	}
	return body.String(), end, false
}

func rawRead(profile *Profile, path string) (version, text string, err error) {
	file, err := openRegular(profile, path, "Spore reads require a regular UTF-8 file.")
	if err != nil {
		return "", "", err
	}
	defer cleanup.Close(file)
	data, err := io.ReadAll(io.LimitReader(file, maxTextRead+1))
	if err != nil {
		return "", "", err
	}
	if len(data) > maxTextRead || slices.Contains(data, 0) {
		return "", "", denied("The Spore text read exceeds 1 MiB or contains binary data.")
	}
	if !utf8.Valid(data) {
		return "", "", denied("Spore reads require UTF-8.")
	}
	return digest(data), string(data), nil
}

func encode(value any) (string, error) {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return "", failed(err.Error())
	}
	return string(data), nil
}

func rawSlice(profile *Profile, path string, offset, limit int) (string, error) {
	version, text, err := rawRead(profile, path)
	if err != nil {
		return "", err
	}
	lines := strings.Split(text, "\n")
	if offset <= 0 {
		return "", denied("read offset must be at least one")
	}
	if offset > len(lines) {
		return "", failed(fmt.Sprintf("Offset %d is beyond end of file (%d lines total)", offset, len(lines)))
	}
	end := offset - 1 + min(max(limit, 0), len(lines)-offset+1)
	return encode(struct {
		Lines      int    `json:"lines"`
		PlainLines int    `json:"plain_lines"`
		Text       string `json:"text"`
		Version    string `json:"version"`
	}{len(lines), len(textLines(text)), strings.Join(lines[offset-1:end], "\n"), version})
}

func batchEntry(profile *Profile, request ReadRequest) (ReadBatchEntry, error) {
	switch {
	case request.Offset == nil && request.Limit == nil:
		hash, err := fingerprint(profile, request.Path)
		return ReadBatchEntry{Hash: hash}, err
	case request.Offset == nil || request.Limit == nil:
		return ReadBatchEntry{}, denied("batch read requires both offset and limit")
	}
	read, err := readFile(profile, request.Path, *request.Offset, *request.Limit)
	if read.document != nil {
		cleanup.Close(read.document.file)
	}
	if err != nil || read.text == nil {
		return ReadBatchEntry{}, err
	}
	return ReadBatchEntry{Version: read.text.version, Start: &read.text.start, End: &read.text.end}, nil
}

func readBatch(profile *Profile, requests []ReadRequest) (string, error) {
	if len(requests) > MaxReadBatch {
		return "", denied(fmt.Sprintf("read batch exceeds %d requests", MaxReadBatch))
	}
	entries := make([]ReadBatchEntry, len(requests))
	for i, request := range requests {
		entry, err := batchEntry(profile, request)
		if err = ioFailure(err); err != nil {
			entry = ReadBatchEntry{Error: err.Error()}
			if own, ok := errors.AsType[*Error](err); ok && own.Kind != KindCancelled {
				entry.Error, entry.Denied = own.Message, own.Kind == KindDenied
			}
		}
		entries[i] = entry
	}
	return encode(entries)
}

// escapeName makes a file name safe to show on one line.
func escapeName(name string) string {
	var out strings.Builder
	for index, r := range name {
		switch r {
		case '\t':
			out.WriteString(`\t`)
		case '\r':
			out.WriteString(`\r`)
		case '\n':
			out.WriteString(`\n`)
		case 0:
			out.WriteString(`\0`)
		case '\\', '\'', '"':
			out.WriteByte('\\')
			out.WriteRune(r)
		default:
			if unicode.IsPrint(r) && (index != 0 || !unicode.In(r, unicode.Mn, unicode.Me)) {
				out.WriteRune(r)
			} else {
				fmt.Fprintf(&out, `\u{%x}`, r)
			}
		}
	}
	return out.String()
}

// readDirectory lists an open directory. A later rename of the path cannot
// change the result.
func readDirectory(directory *os.File, offset, limit int) (Output, error) {
	const maxEntries, maxBytes = 10_000, 32_000
	found, err := directory.ReadDir(maxEntries + 1)
	if err != nil && err != io.EOF {
		return Output{}, err
	}
	truncated := len(found) > maxEntries
	found = found[:min(len(found), maxEntries)]
	entries := make([]string, len(found))
	for i, entry := range found {
		suffix := ""
		if entry.IsDir() {
			suffix = "/"
		} else if entry.Type()&fs.ModeSymlink != 0 {
			suffix = "@"
		}
		entries[i] = escapeName(lossyUTF8([]byte(entry.Name()))) + suffix
	}
	slices.Sort(entries)
	var out strings.Builder
	out.WriteString("Directory listing (directories end in /, symlinks in @)\n")
	if len(entries) == 0 {
		out.WriteString("(empty directory)\n")
	}
	start := offset - 1
	for index := start; index < len(entries) && index-start < limit; index++ {
		line := fmt.Sprintf("%d: %s\n", index+1, entries[index])
		if out.Len()+len(line) > maxBytes {
			truncated = true
			break
		}
		out.WriteString(line)
	}
	truncated = truncated || len(entries)-start > limit
	return Output{Stdout: out.String(), Truncated: truncated}, nil
}

// ioFailure gives a system error the text that Rust shows to the model.
func ioFailure(err error) error {
	var number syscall.Errno
	if _, own := errors.AsType[*Error](err); own || !errors.As(err, &number) {
		return err
	}
	text := number.Error()
	return &Error{KindIO, fmt.Sprintf("%s%s (os error %d)", strings.ToUpper(text[:1]), text[1:], uintptr(number))}
}

// fileOperation runs an operation that needs no process.
func fileOperation(profile *Profile, operation Operation) (Output, error) {
	var stdout string
	var err error
	switch operation.Kind {
	case OpReadRaw:
		var version, text string
		if version, text, err = rawRead(profile, operation.Path); err == nil {
			stdout, err = encode(map[string]string{"version": version, "text": text})
		}
	case OpReadRawSlice:
		stdout, err = rawSlice(profile, operation.Path, operation.Offset, operation.Limit)
	case OpFingerprint:
		stdout, err = fingerprint(profile, operation.Path)
	case OpReadBatch:
		stdout, err = readBatch(profile, operation.Requests)
	case OpWrite:
		var path string
		if err = createPlanParents(profile, operation.Path); err == nil {
			path, err = ResolvePath(profile, operation.Path, true)
		}
		if err == nil {
			err = writeFile(profile, path, operation.Content)
		}
		stdout = "file written"
	case OpVerifiedEdit, OpVerifiedEditBatch:
		stdout, err = verifiedEdit(profile, operation)
	case OpEdit:
		err = denied("unversioned edits are unsupported; read the file and use a verified edit")
	default:
		err = denied("operation " + quote(string(operation.Kind)) + " is not available in this build")
	}
	if err != nil {
		return Output{}, ioFailure(err)
	}
	return Output{Stdout: stdout}, nil
}
