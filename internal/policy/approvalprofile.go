package policy

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"slices"
	"strings"
	"sync"
	"syscall"
	"time"
)

const (
	maxProfileEntries = 1000
	maxProfileCommand = 2000
	maxProfileBytes   = 512 * 1024
	// maxProfileRead holds the largest possible kept log.
	maxProfileRead = 16 * 1024 * 1024
)

// Verdict is the short form of a guard answer.
type Verdict string

const (
	VerdictPass  Verdict = "pass"
	VerdictAsk   Verdict = "ask"
	VerdictBlock Verdict = "block"
)

// VerdictOf shortens a decision.
func VerdictOf(d Decision) Verdict {
	switch d.Action {
	case GuardAllow:
		return VerdictPass
	case GuardAsk:
		return VerdictAsk
	}
	return VerdictBlock
}

// ProfileEntry is one recorded guard answer.
type ProfileEntry struct {
	At      int64   `json:"at"`
	Mode    string  `json:"mode"`
	Lax     Verdict `json:"lax"`
	Strict  Verdict `json:"strict"`
	Command string  `json:"command"`
}

// NewProfileEntry limits the length of the command.
func NewProfileEntry(mode string, lax, strict Verdict, command string, at int64) ProfileEntry {
	if runes := []rune(command); len(runes) > maxProfileCommand {
		command = string(runes[:maxProfileCommand-1]) + "…"
	}
	return ProfileEntry{at, mode, lax, strict, command}
}

// NowMillis is the current time in milliseconds.
func NowMillis() int64 { return time.Now().UnixMilli() }

// Profile is the bounded log of guard answers.
type Profile struct {
	path    string
	mu      sync.Mutex
	state   pathState
	cached  []ProfileEntry
	isValid bool
}

// OpenProfile uses the log in the state directory.
func OpenProfile(stateDir string) *Profile {
	return &Profile{path: joinPath(stateDir, "approval-profile.jsonl")}
}

// Path is the log file.
func (p *Profile) Path() string { return p.path }

func profileText(entries []ProfileEntry) (string, error) {
	var text strings.Builder
	for _, entry := range entries {
		line, err := json.Marshal(entry)
		if err != nil {
			return "", err
		}
		text.Write(line)
		text.WriteByte('\n')
	}
	return text.String(), nil
}

func openPrivate(path string, flags int) (*os.File, error) {
	return os.OpenFile(path, flags|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0o600)
}

func (p *Profile) store(state pathState, entries []ProfileEntry) {
	p.state, p.cached, p.isValid = state, entries, true
}

// readAll reads the end of the file, so the newest entries are never lost.
func (p *Profile) readAll() (entries []ProfileEntry) {
	file, err := openPrivate(p.path, os.O_RDONLY)
	if err != nil {
		return nil
	}
	defer func() {
		if err := file.Close(); err != nil {
			entries = nil
		}
	}()
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() {
		return nil
	}
	if _, err := file.Seek(max(0, info.Size()-maxProfileRead), io.SeekStart); err != nil {
		return nil
	}
	data, err := io.ReadAll(io.LimitReader(file, maxProfileRead))
	if err != nil {
		return nil
	}
	for line := range strings.SplitSeq(strings.ToValidUTF8(string(data), "\uFFFD"), "\n") {
		var saved struct {
			At      *int64   `json:"at"`
			Mode    *string  `json:"mode"`
			Lax     *Verdict `json:"lax"`
			Strict  *Verdict `json:"strict"`
			Command *string  `json:"command"`
		}
		if json.Unmarshal([]byte(line), &saved) != nil || saved.At == nil || saved.Mode == nil ||
			saved.Command == nil || !knownVerdict(saved.Lax) || !knownVerdict(saved.Strict) {
			continue
		}
		entries = append(entries, ProfileEntry{*saved.At, *saved.Mode, *saved.Lax, *saved.Strict, *saved.Command})
	}
	return entries
}

func knownVerdict(v *Verdict) bool {
	return v != nil && (*v == VerdictPass || *v == VerdictAsk || *v == VerdictBlock)
}

func (p *Profile) entries() []ProfileEntry {
	state, err := readPathState(p.path)
	if err != nil {
		return nil
	}
	if p.isValid && p.state == state {
		return p.cached
	}
	entries := p.readAll()
	if now, err := readPathState(p.path); err == nil && now == state {
		p.store(state, entries)
	}
	return entries
}

// Entries returns the newest entries, oldest first.
func (p *Profile) Entries() []ProfileEntry {
	p.mu.Lock()
	defer p.mu.Unlock()
	entries := p.entries()
	return slices.Clone(entries[max(0, len(entries)-maxProfileEntries):])
}

// Record appends an entry. The log is advisory, so errors are not returned.
func (p *Profile) Record(entry ProfileEntry) {
	p.mu.Lock()
	defer p.mu.Unlock()
	line, err := profileText([]ProfileEntry{entry})
	if err != nil {
		return
	}
	before, beforeErr := readPathState(p.path)
	known := beforeErr == nil && p.isValid && p.state == before
	file, err := openPrivate(p.path, os.O_WRONLY|os.O_APPEND|os.O_CREATE)
	if err != nil {
		p.isValid = false
		return
	}
	_, err = file.WriteString(line)
	if closeErr := file.Close(); err != nil || closeErr != nil {
		p.isValid = false
		return
	}
	after, err := readPathState(p.path)
	if err != nil {
		p.isValid = false
		return
	}
	// The cache stays valid when the file grew by exactly this line.
	var entries []ProfileEntry
	if known && after.size == before.size+int64(len(line)) &&
		(!before.present || (after.dev == before.dev && after.ino == before.ino)) {
		entries = append(p.cached, entry)
		p.store(after, entries)
	} else {
		p.isValid = false
		entries = p.entries()
	}
	if after.size <= maxProfileBytes && len(entries) <= maxProfileEntries {
		return
	}
	kept := slices.Clone(entries[max(0, len(entries)-maxProfileEntries):])
	text, err := profileText(kept)
	if err != nil || p.replace(text) != nil {
		return
	}
	p.isValid = false
	if now, err := readPathState(p.path); err == nil && now.size == int64(len(text)) {
		p.store(now, kept)
	}
}

func (p *Profile) replace(text string) (err error) {
	temporary := fmt.Sprintf("%s.%d.tmp", p.path, os.Getpid())
	file, err := openPrivate(temporary, os.O_WRONLY|os.O_CREATE|os.O_TRUNC)
	if err != nil {
		return err
	}
	defer func() {
		if closeErr := file.Close(); closeErr != nil {
			err = errors.Join(err, closeErr)
		}
	}()
	if _, err := file.WriteString(text); err != nil {
		return err
	}
	if err := file.Sync(); err != nil {
		return err
	}
	return os.Rename(temporary, p.path)
}
