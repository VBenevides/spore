package tui

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"syscall"
	"unicode"
	"unicode/utf8"
)

const (
	PersistenceFileName   = "composer.json"
	PersistenceVersion    = 2
	MaxPersistenceBytes   = 256 * 1024
	MaxHistory            = 100
	MaxHistoryEntryBytes  = 16 * 1024
	MaxHistoryBytes       = 128 * 1024
	MaxDraftBytes         = 32 * 1024
	MaxDrafts             = 32
	MaxHistorySessions    = 16
	MaxDraftsBytes        = 64 * 1024
	MaxWorkspaceKeyBytes  = 512
	maxStoredKeyBytes     = 1024
	MaxInvalidPersistence = "invalid private state"
)

func invalidState(message string) error { return errors.New(message) }

// StateSearch carries explicit path inputs so resolution never reads process
// environment twice or depends on the caller's working directory.
type StateSearch struct {
	Explicit, XDGDataHome, Home, Temp string
}

func StateSearchFromEnvironment() StateSearch {
	value := func(name string) string {
		v := os.Getenv(name)
		if strings.ContainsRune(v, '\x00') {
			return ""
		}
		return v
	}
	temp := os.TempDir()
	return StateSearch{Explicit: value("SPORE_STATE_DIR"), XDGDataHome: value("XDG_DATA_HOME"), Home: value("HOME"), Temp: temp}
}

// Resolve applies the documented order and returns an empty string when no
// usable path exists. Callers degrade closed.
func (s StateSearch) Resolve() string {
	if s.Explicit != "" {
		return s.Explicit
	}
	if s.XDGDataHome != "" {
		return filepath.Join(s.XDGDataHome, "spore")
	}
	if s.Home != "" {
		return filepath.Join(s.Home, ".local", "share", "spore")
	}
	if s.Temp != "" {
		return filepath.Join(s.Temp, "spore")
	}
	return ""
}

// BoundedText removes terminal controls and caps the result at a UTF-8 boundary.
func BoundedText(text string, maxBytes int) string {
	clean := Sanitize(text)
	if len(clean) <= maxBytes {
		return clean
	}
	end := maxBytes
	for end > 0 && !utf8.RuneStart(clean[end]) {
		end--
	}
	return clean[:end]
}

func rememberHistory(history []string, text string) []string {
	text = BoundedText(text, MaxHistoryEntryBytes)
	if text == "" || len(history) > 0 && history[len(history)-1] == text {
		return history
	}
	history = append(history, text)
	if len(history) > MaxHistory {
		history = history[len(history)-MaxHistory:]
	}
	total := 0
	for _, entry := range history {
		total += len(entry)
	}
	for total > MaxHistoryBytes && len(history) > 0 {
		total -= len(history[0])
		history = history[1:]
	}
	return history
}

func normalizeHistory(entries []string) []string {
	var history []string
	for _, entry := range entries {
		history = rememberHistory(history, entry)
	}
	return history
}

// WorkspaceKey canonicalizes a workspace path and collapses very long keys to
// a stable 64-bit FNV-1a digest.
func WorkspaceKey(workspace string) string {
	path, e := filepath.EvalSymlinks(workspace)
	if e != nil {
		path = workspace
	}
	if path == "" {
		return "."
	}
	if len(path) <= MaxWorkspaceKeyBytes {
		return path
	}
	return "#" + fnv64(path)
}

func fnv64(text string) string {
	const digits = "0123456789abcdef"
	var hash uint64 = 0xcbf29ce484222325
	for i := 0; i < len(text); i++ {
		hash ^= uint64(text[i])
		hash *= 0x100000001b3
	}
	var out [16]byte
	for i := 15; i >= 0; i-- {
		out[i] = digits[hash&15]
		hash >>= 4
	}
	return string(out[:])
}

type persistenceDisk struct {
	Version uint64              `json:"version"`
	History map[string][]string `json:"history"`
	Drafts  map[string]string   `json:"drafts"`
}

// Persistence holds composer prompt history and per-workspace drafts. Secret
// content never enters this state. A failed write closes persistence.
type Persistence struct {
	path      string
	histories map[string][]string
	session   string
	drafts    map[string]string
	current   string
}

func LoadPersistence() Persistence {
	dir := StateSearchFromEnvironment().Resolve()
	if dir == "" {
		return Persistence{}
	}
	return LoadPersistenceAt(dir)
}

func LoadPersistenceAt(directory string) Persistence {
	return loadPersistenceFile(filepath.Join(directory, PersistenceFileName))
}

func loadPersistenceFile(path string) Persistence {
	parent := filepath.Dir(path)
	if path == "" || parent == "" || ensurePrivateDirectory(parent) != nil {
		return Persistence{}
	}
	data, e := readPersistenceDisk(path)
	if e != nil {
		return Persistence{}
	}
	pruneSessions(&data.History, "")
	data.Drafts = pruneDrafts(data.Drafts, "")
	return Persistence{path: path, histories: data.History, drafts: data.Drafts}
}

// Path returns the save target, or empty when persistence is closed.
func (p *Persistence) Path() string  { return p.path }
func (p *Persistence) Enabled() bool { return p.path != "" }

// History returns prompts of the selected session.
func (p *Persistence) History() []string {
	if p.session == "" {
		return nil
	}
	return slices.Clone(p.histories[p.session])
}

// Session returns the selected session identity.
func (p *Persistence) Session() string { return p.session }

// SetSession selects session history. It reports a change only for a new valid.
func (p *Persistence) SetSession(session string) bool {
	if !validSessionID(session) || p.session == session {
		return false
	}
	p.session = session
	if p.histories == nil {
		p.histories = map[string][]string{}
	}
	if _, ok := p.histories[session]; !ok {
		p.histories[session] = nil
	}
	return true
}

// SetWorkspace selects the current workspace draft and returns a non-empty
// draft when one must be restored.
func (p *Persistence) SetWorkspace(workspace string) string {
	key := WorkspaceKey(workspace)
	p.current = key
	if value := p.drafts[key]; value != "" {
		return value
	}
	return ""
}

// Draft returns the current workspace draft.
func (p *Persistence) Draft() string {
	if p.current == "" {
		return ""
	}
	return p.drafts[p.current]
}

// Remember stores a submitted prompt in the selected session history.
func (p *Persistence) Remember(text string) {
	if p.session == "" {
		return
	}
	if p.histories == nil {
		p.histories = map[string][]string{}
	}
	p.histories[p.session] = rememberHistory(p.histories[p.session], text)
}

// SaveDraft updates memory and atomically rewrites the file.
func (p *Persistence) SaveDraft(text string) error {
	p.SetDraft(text)
	return p.write()
}

func (p *Persistence) SetDraft(text string) {
	if p.current == "" {
		return
	}
	text = BoundedText(text, MaxDraftBytes)
	if text == "" {
		delete(p.drafts, p.current)
	} else {
		if p.drafts == nil {
			p.drafts = map[string]string{}
		}
		p.drafts[p.current] = text
	}
	p.drafts = pruneDrafts(p.drafts, p.current)
}
func (p *Persistence) ClearDraft() error { return p.SaveDraft("") }
func (p *Persistence) Save() error       { return p.write() }

func (p *Persistence) write() error {
	if p.path == "" {
		return nil
	}
	bytes, e := p.encoded()
	if e != nil {
		p.path = ""
		return e
	}
	if e = WritePrivateAtomic(p.path, bytes); e != nil {
		p.path = ""
		return e
	}
	return nil
}

func (p *Persistence) encoded() ([]byte, error) {
	pruneSessions(&p.histories, p.session)
	for {
		if p.histories == nil {
			p.histories = map[string][]string{}
		}
		if p.drafts == nil {
			p.drafts = map[string]string{}
		}
		bytes, e := json.Marshal(persistenceDisk{Version: PersistenceVersion, History: p.histories, Drafts: p.drafts})
		if e != nil {
			return nil, invalidState("composer state serialization failed")
		}
		if len(bytes) <= MaxPersistenceBytes {
			return bytes, nil
		}
		if !p.shrink() {
			return nil, invalidState("composer state exceeds size limit")
		}
	}
}

func (p *Persistence) shrink() bool {
	if entries := p.histories[p.session]; p.session != "" && len(entries) > 0 {
		p.histories[p.session] = entries[1:]
		return true
	}
	for _, key := range sortedHistoryKeys(p.histories) {
		if key != p.session {
			delete(p.histories, key)
			return true
		}
	}
	for _, key := range sortedDraftKeys(p.drafts) {
		if key != p.current {
			delete(p.drafts, key)
			return true
		}
	}
	if value := p.drafts[p.current]; p.current != "" && value != "" {
		end := len(value) / 2
		for end > 0 && !utf8.RuneStart(value[end]) {
			end--
		}
		p.drafts[p.current] = value[:end]
		return true
	}
	if len(p.drafts) > 0 {
		clear(p.drafts)
		return true
	}
	return false
}

func sortedHistoryKeys(m map[string][]string) []string {
	keys := make([]string, 0, len(m))
	for key := range m {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	return keys
}
func sortedDraftKeys(m map[string]string) []string {
	keys := make([]string, 0, len(m))
	for key := range m {
		keys = append(keys, key)
	}
	slices.Sort(keys)
	return keys
}

func pruneSessions(histories *map[string][]string, keep string) {
	if *histories == nil {
		*histories = map[string][]string{}
	}
	for key, entries := range *histories {
		if len(entries) == 0 {
			delete(*histories, key)
		}
	}
	for len(*histories) > MaxHistorySessions {
		var removable string
		for _, key := range sortedHistoryKeys(*histories) {
			if key != keep {
				removable = key
				break
			}
		}
		if removable == "" {
			break
		}
		delete(*histories, removable)
	}
}

func pruneDrafts(drafts map[string]string, keep string) map[string]string {
	if drafts == nil {
		drafts = map[string]string{}
	}
	for key, value := range drafts {
		if value == "" {
			delete(drafts, key)
		}
	}
	for len(drafts) > MaxDrafts {
		var removable string
		for _, key := range sortedDraftKeys(drafts) {
			if key != keep {
				removable = key
				break
			}
		}
		if removable == "" {
			break
		}
		delete(drafts, removable)
	}
	total := 0
	for _, value := range drafts {
		total += len(value)
	}
	for total > MaxDraftsBytes && len(drafts) > 1 {
		var removable string
		for _, key := range sortedDraftKeys(drafts) {
			if key != keep {
				removable = key
				break
			}
		}
		if removable == "" {
			break
		}
		total -= len(drafts[removable])
		delete(drafts, removable)
	}
	if total > MaxDraftsBytes {
		for key, value := range drafts {
			if keep == "" || keep == key {
				end := MaxDraftsBytes
				for end > 0 && !utf8.RuneStart(value[end]) {
					end--
				}
				drafts[key] = value[:end]
			}
		}
	}
	return drafts
}

func readPersistenceDisk(path string) (persistenceDisk, error) {
	data := persistenceDisk{History: map[string][]string{}, Drafts: map[string]string{}}
	bytes, ok, e := ReadPrivateBytes(path, MaxPersistenceBytes)
	if e != nil || !ok {
		return data, e
	}
	var root map[string]jsontext.Value
	if json.Unmarshal(bytes, &root) != nil {
		return data, nil
	}
	var version uint64
	if root["version"].Kind() == '0' {
		_ = json.Unmarshal(root["version"], &version)
	}
	switch version {
	case PersistenceVersion:
		data.History = parseHistory(root)
		data.Drafts = pruneDrafts(parseDrafts(root), "")
	case 1:
		data.Drafts = pruneDrafts(parseDrafts(root), "")
	}
	return data, nil
}

func parseHistory(root map[string]jsontext.Value) map[string][]string {
	histories := map[string][]string{}
	var entries map[string]jsontext.Value
	if root["history"].Kind() != '{' || json.Unmarshal(root["history"], &entries) != nil {
		return histories
	}
	for session, raw := range entries {
		if !validSessionID(session) {
			continue
		}
		var list []string
		if raw.Kind() != '[' || json.Unmarshal(raw, &list) != nil {
			continue
		}
		history := normalizeHistory(list)
		if len(history) > 0 {
			histories[session] = history
		}
	}
	return histories
}

func validDraftKey(key string) bool {
	if key == "" || len(key) > maxStoredKeyBytes {
		return false
	}
	return !strings.ContainsFunc(key, unicode.IsControl)
}

func parseDrafts(root map[string]jsontext.Value) map[string]string {
	drafts := map[string]string{}
	var entries map[string]jsontext.Value
	if root["drafts"].Kind() != '{' || json.Unmarshal(root["drafts"], &entries) != nil {
		return drafts
	}
	for key, raw := range entries {
		if !validDraftKey(key) || raw.Kind() != '"' {
			continue
		}
		var value string
		if json.Unmarshal(raw, &value) != nil {
			continue
		}
		value = BoundedText(value, MaxDraftBytes)
		if value != "" {
			drafts[key] = value
		}
	}
	return drafts
}

// ReadPrivateBytes reads at most max bytes from an owner-only regular file.
// Missing files return (nil, false, nil). Symlinks, special files, oversized
// files, and files with any group or other permission bits are rejected.
func ReadPrivateBytes(path string, maxBytes int) ([]byte, bool, error) {
	info, e := os.Lstat(path)
	if e != nil {
		if errors.Is(e, os.ErrNotExist) {
			return nil, false, nil
		}
		return nil, false, e
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
		return nil, false, invalidState("private state must be a regular file")
	}
	fd, e := openNoFollow(path)
	if e != nil {
		if errors.Is(e, syscall.ENOENT) {
			return nil, false, nil
		}
		if errors.Is(e, syscall.ELOOP) {
			return nil, false, invalidState("private state must be a regular file")
		}
		return nil, false, e
	}
	file := os.NewFile(uintptr(fd), path)
	defer closeQuietly(file)
	if info, e = file.Stat(); e != nil {
		return nil, false, e
	}
	if !info.Mode().IsRegular() {
		return nil, false, invalidState("private state must be a regular file")
	}
	if info.Mode().Perm()&0o077 != 0 {
		return nil, false, invalidState("private state file must be owner-only")
	}
	if info.Size() > int64(maxBytes) {
		return nil, false, nil
	}
	bytes, e := io.ReadAll(io.LimitReader(file, int64(maxBytes)+1))
	if e != nil {
		return nil, false, e
	}
	if len(bytes) > maxBytes {
		return nil, false, nil
	}
	return bytes, true, nil
}

var temporarySequence atomic.Uint64

func createPrivateTemporary(parent, name string) (*os.File, string, error) {
	for range 32 {
		sequence := temporarySequence.Add(1) - 1
		path := filepath.Join(parent, "."+name+"."+stringPID()+"."+u64String(sequence)+".tmp")
		fd, e := openTemporary(path)
		if e == nil {
			return os.NewFile(uintptr(fd), path), path, nil
		}
		if !errors.Is(e, os.ErrExist) && !errors.Is(e, syscall.EEXIST) {
			return nil, "", e
		}
	}
	return nil, "", invalidState("private state temporary file is unavailable")
}

// WritePrivateAtomic replaces path through an owner-only temporary file in the
// same directory. The parent is prepared owner-only and symlink targets fail.
func WritePrivateAtomic(path string, bytes []byte) error {
	parent := filepath.Dir(path)
	if parent == "" || parent == "." && path == filepath.Base(path) {
		return invalidState("private state needs a parent directory")
	}
	if e := ensurePrivateDirectory(parent); e != nil {
		return e
	}
	if info, e := os.Lstat(path); e == nil {
		if info.Mode()&os.ModeSymlink != 0 || !info.Mode().IsRegular() {
			return invalidState("private state target is not a regular file")
		}
	} else if !errors.Is(e, os.ErrNotExist) {
		return e
	}
	name := filepath.Base(path)
	if name == "" || name == "." || name == "/" {
		name = "state"
	}
	temporary, temporaryPath, e := createPrivateTemporary(parent, name)
	if e != nil {
		return e
	}
	success := false
	defer func() {
		closeQuietly(temporary)
		if !success {
			_ = os.Remove(temporaryPath)
		}
	}()
	if _, e = temporary.Write(bytes); e != nil {
		return e
	}
	if e = temporary.Sync(); e != nil {
		return e
	}
	if e = temporary.Chmod(0o600); e != nil {
		return e
	}
	if e = temporary.Close(); e != nil {
		return e
	}
	if e = os.Rename(temporaryPath, path); e != nil {
		return e
	}
	success = true
	if directory, e := os.Open(parent); e == nil {
		_ = directory.Sync()
		_ = directory.Close()
	}
	return nil
}

func ensurePrivateDirectory(path string) error {
	if path == "" {
		return invalidState("composer state directory is empty")
	}
	if _, e := os.Stat(path); errors.Is(e, os.ErrNotExist) {
		if e = createOwnerOnlyDirectory(path); e != nil {
			return e
		}
	}
	info, e := os.Stat(path)
	if e != nil {
		return e
	}
	if !info.IsDir() {
		return invalidState("composer state path is not a directory")
	}
	return nil
}

const maxSessionID = 80

// validSessionID accepts bounded ASCII identifiers used by journals and
// detached page ownership. It grants no filesystem authority by itself.
func validSessionID(id string) bool {
	if id == "" || len(id) > maxSessionID {
		return false
	}
	for i := 0; i < len(id); i++ {
		c := id[i]
		if (c < 'a' || c > 'z') && (c < 'A' || c > 'Z') && (c < '0' || c > '9') && c != '-' && c != '_' {
			return false
		}
	}
	return true
}
