package harness

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	"errors"
	"io"
	"math"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	maxBranches    = 64
	maxBranchPages = 128
	maxScanBytes   = 256 * 1024
	maxPreview     = 80
)

func branchInvalid(message string) error { return errors.New(message) }

func createBranchSession(state string) (string, *Session, error) {
	directory := SessionsDir(state)
	if err := EnsurePrivateDir(directory); err != nil {
		return "", nil, err
	}
	name, session, err := CreateNamedSession(directory)
	if err != nil {
		return "", nil, err
	}
	return name, session, nil
}

func writeBranch(state, sessionID string, branch *Session, records []jsontext.Value, ready jsontext.Value) error {
	written := branch.AppendBatch(records)
	if written == nil {
		written = branch.Append(ready)
	}
	if written == nil {
		written = branch.RequireCompleteCalls()
	}
	if written != nil {
		cleanup.Close(branch)
		_ = os.Remove(filepath.Join(SessionsDir(state), sessionID+".jsonl"))
		return written
	}
	cleanup.Close(branch)
	return nil
}

func sanitizeText(text string, limit int) string {
	var out []rune
	for _, character := range text {
		if len(out) >= limit {
			break
		}
		if unicode.IsControl(character) {
			out = append(out, ' ')
		} else {
			out = append(out, character)
		}
	}
	return strings.TrimSpace(string(out))
}

// BranchLabel returns the display label of a branch header.
func BranchLabel(records []jsontext.Value) *string {
	if len(records) == 0 {
		return nil
	}
	label, ok := recordString(records[0], "branch_label")
	if !ok {
		return nil
	}
	clean := sanitizeText(label, 80)
	if clean == "" {
		return nil
	}
	return &clean
}

func branchLabelText(label *string) (*string, error) {
	if label == nil {
		return nil, nil
	}
	trimmed := strings.TrimSpace(*label)
	count := utf8.RuneCountInString(trimmed)
	if trimmed == "" || count > 80 {
		return nil, branchInvalid("invalid branch label")
	}
	for _, character := range trimmed {
		if unicode.IsControl(character) || character == '/' || character == '\\' {
			return nil, branchInvalid("invalid branch label")
		}
	}
	return &trimmed, nil
}

func branchValidate(records []jsontext.Value) error {
	if len(records) == 0 {
		return nil
	}
	header, ok := parseObject(records[0])
	if !ok {
		return nil
	}
	boundaryValue, present := header["branch_record_count"]
	if !present {
		return nil
	}
	count64, ok := valueUint(boundaryValue)
	if !ok || count64 == 0 {
		return branchInvalid("invalid branch boundary")
	}
	if count64 > math.MaxInt || count64 >= uint64(len(records)) {
		return branchInvalid("branch copy is incomplete; no effects will be replayed")
	}
	count := int(count64)
	ready, ok := parseObject(records[count])
	if !ok {
		return branchInvalid("invalid or incomplete branch provenance")
	}
	readyType, _ := objectString(ready, "type")
	headerSource, headerSourceOK := objectString(header, "branch_source_sha256")
	readySource, _ := objectString(ready, "source_sha256")
	validSource := headerSourceOK && len(headerSource) == 64
	if validSource {
		for _, b := range []byte(headerSource) {
			if (b < '0' || b > '9') && (b < 'a' || b > 'f') && (b < 'A' || b > 'F') {
				validSource = false
				break
			}
		}
	}
	lineageValid := false
	if lineage, ok := objectArray(header, "branch_lineage"); ok && len(lineage) > 0 && len(lineage) <= 16 {
		lineageValid = true
	}
	headerID := header["branch_id"]
	if headerID == nil {
		headerID = jsonNull()
	}
	readyID := ready["branch_id"]
	if readyID == nil {
		readyID = jsonNull()
	}
	if readyType != "branch_ready" || !jsonEqual(readyID, headerID) || readySource != headerSource || !validSource || !lineageValid {
		return branchInvalid("invalid or incomplete branch provenance")
	}
	return nil
}

func branchBoundary(records []jsontext.Value, page uint64) (uint64, int, error) {
	pages := IndexPages(records)
	bounds := PageBounds(records)
	if page == 0 || int(page)-1 >= len(pages) || int(page)-1 >= len(bounds) {
		return 0, 0, branchInvalid("stale page; the selected page does not exist")
	}
	index := int(page) - 1
	promptID := pages[index].PromptID
	span := bounds[index]
	if span.detached {
		return 0, 0, branchInvalid("detached pages cannot be branched; select a prompt page")
	}
	if recordKind(records[span.start]) != "message" || recordRole(records[span.start]) != "user" {
		return 0, 0, branchInvalid("page boundary is not a user prompt")
	}
	terminal := false
	for _, record := range records[span.start+1 : span.end] {
		if recordKind(record) != "interaction_timing" {
			continue
		}
		if id, ok := recordUint(record, "prompt_id"); !ok || id != promptID {
			continue
		}
		if status, ok := recordString(record, "status"); ok {
			if status == "completed" || status == "failed" || status == "cancelled" {
				terminal = true
				break
			}
		}
	}
	if !terminal {
		return 0, 0, branchInvalid("branch requires a recorded terminal interaction boundary")
	}
	uncertain, err := InspectReconciliation(records[:span.end])
	if err != nil {
		return 0, 0, err
	}
	if len(uncertain) > 0 {
		return 0, 0, branchInvalid("branch prefix has unresolved tool effects; reconcile before branching")
	}
	return promptID, span.end, nil
}

func withoutBranchBoundary(records []jsontext.Value) []jsontext.Value {
	copied := append([]jsontext.Value(nil), records...)
	if len(copied) == 0 {
		return copied
	}
	if header, ok := parseObject(copied[0]); ok {
		delete(header, "branch_record_count")
		delete(header, "branch_ready")
		copied[0] = mustJSON(header)
	}
	return copied
}

func encodeCanonicalValues(records []jsontext.Value) ([]byte, error) {
	var out []byte
	out = append(out, '[')
	for i, record := range records {
		if i > 0 {
			out = append(out, ',')
		}
		data, err := protocol.Canonical(record)
		if err != nil {
			return nil, err
		}
		out = append(out, data...)
	}
	out = append(out, ']')
	return out, nil
}

func sha256Hex(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

// Fork describes one completed branch.
type Fork struct {
	Session  string  `json:"session"`
	Source   string  `json:"source"`
	Page     uint64  `json:"page"`
	PromptID uint64  `json:"prompt_id"`
	Records  int     `json:"records"`
	Label    *string `json:"label"`
}

func forkPrefix(state, sourceID string, records []jsontext.Value, page uint64, label *string) (Fork, error) {
	if len(records) == 0 || recordKind(records[0]) != "session" {
		return Fork{}, branchInvalid("source is not a complete session")
	}
	if _, err := Restore(records); err != nil {
		return Fork{}, err
	}
	promptID, end, err := branchBoundary(records, page)
	if err != nil {
		return Fork{}, err
	}
	prefix := records[:end]
	if _, err := Restore(withoutBranchBoundary(prefix)); err != nil {
		return Fork{}, err
	}
	encoded, err := encodeCanonicalValues(prefix)
	if err != nil {
		return Fork{}, err
	}
	digest := sha256Hex(encoded)
	var lineage []jsontext.Value
	if header, ok := parseObject(records[0]); ok {
		if value, ok := objectArray(header, "branch_lineage"); ok {
			lineage = append(lineage, value...)
		}
	}
	if len(lineage) >= 16 {
		return Fork{}, branchInvalid("branch ancestry exceeds sixteen generations")
	}
	lineage = append(lineage, mustJSON(map[string]any{
		"session": sourceID, "records": end, "sha256": digest, "page": page, "prompt_id": promptID,
	}))
	cleanLabel, err := branchLabelText(label)
	if err != nil {
		return Fork{}, err
	}
	sessionID, branch, err := createBranchSession(state)
	if err != nil {
		return Fork{}, err
	}
	header, _ := parseObject(records[0])
	if header == nil {
		header = object{}
	}
	delete(header, "branch_label")
	if cleanLabel != nil {
		header["branch_label"] = mustJSON(*cleanLabel)
	}
	header["branch_id"] = mustJSON(sessionID)
	header["branch_source_sha256"] = mustJSON(digest)
	header["branch_lineage"] = mustJSON(lineage)
	var copied []jsontext.Value
	for _, record := range records[1:end] {
		if recordKind(record) != "branch_ready" {
			copied = append(copied, cloneValue(record))
		}
	}
	header["branch_record_count"] = mustJSON(len(copied) + 1)
	batch := make([]jsontext.Value, 0, len(copied)+1)
	batch = append(batch, mustJSON(header))
	batch = append(batch, copied...)
	ready := mustJSON(map[string]any{"type": "branch_ready", "branch_id": sessionID, "source_sha256": digest})
	if err := writeBranch(state, sessionID, branch, batch, ready); err != nil {
		return Fork{}, err
	}
	return Fork{Session: sessionID, Source: sourceID, Page: page, PromptID: promptID, Records: end, Label: cleanLabel}, nil
}

// BranchCreate forks the complete current journal.
func BranchCreate(state, sourceID string, expectedRecords uint64) (string, error) {
	path, err := RecoveryPath(state, sourceID)
	if err != nil {
		return "", err
	}
	source, err := OpenSessionComplete(path)
	if err != nil {
		return "", err
	}
	defer cleanup.Close(source)
	if err := source.RequireCompleteCalls(); err != nil {
		return "", err
	}
	records := source.Records()
	if uint64(len(records)) != expectedRecords || len(records) == 0 || recordKind(records[0]) != "session" {
		return "", branchInvalid("source boundary changed or is not a complete session")
	}
	var page *uint64
	pages := IndexPages(records)
	for i := len(pages) - 1; i >= 0; i-- {
		if !pages[i].Detached {
			value := uint64(pages[i].Index) + 1
			page = &value
			break
		}
	}
	if page != nil {
		fork, err := forkPrefix(state, sourceID, records, *page, nil)
		if err != nil {
			return "", err
		}
		return fork.Session, nil
	}
	encoded, err := encodeCanonicalValues(records)
	if err != nil {
		return "", err
	}
	digest := sha256Hex(encoded)
	sessionID, branch, err := createBranchSession(state)
	if err != nil {
		return "", err
	}
	header, ok := parseObject(records[0])
	if !ok {
		cleanup.Close(branch)
		return "", branchInvalid("source is not a complete session")
	}
	header = cloneObject(header)
	header["branch_id"] = mustJSON(sessionID)
	header["branch_record_count"] = mustJSON(len(records))
	header["branch_source_sha256"] = mustJSON(digest)
	header["branch_lineage"] = mustJSON([]any{map[string]any{
		"session": sourceID, "records": len(records), "sha256": digest,
	}})
	batch := []jsontext.Value{mustJSON(header)}
	for _, record := range records[1:] {
		batch = append(batch, cloneValue(record))
	}
	ready := mustJSON(map[string]any{"type": "branch_ready", "branch_id": sessionID, "source_sha256": digest})
	if err := writeBranch(state, sessionID, branch, batch, ready); err != nil {
		return "", err
	}
	return sessionID, nil
}

func cloneObject(o object) object {
	out := object{}
	for key, value := range o {
		out[key] = cloneValue(value)
	}
	return out
}

// BranchCreatePage forks at one page after checking the source boundary.
func BranchCreatePage(state, sourceID string, page, expectedRecords uint64, label *string) (Fork, error) {
	path, err := RecoveryPath(state, sourceID)
	if err != nil {
		return Fork{}, err
	}
	source, err := OpenSessionComplete(path)
	if err != nil {
		return Fork{}, err
	}
	defer cleanup.Close(source)
	if err := source.RequireCompleteCalls(); err != nil {
		return Fork{}, err
	}
	if uint64(source.RecordCount()) != expectedRecords {
		return Fork{}, branchInvalid("source boundary changed; no branch was created")
	}
	return forkPrefix(state, sourceID, source.Records(), page, label)
}

// ForkRecords forks from already validated live records.
func ForkRecords(state, sourceID string, records []jsontext.Value, page uint64, label *string) (Fork, error) {
	return forkPrefix(state, sourceID, records, page, label)
}

func accountFile(path string) (*os.File, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, rustIOError(err)
	}
	info, err := file.Stat()
	if err != nil {
		cleanup.Close(file)
		return nil, rustIOError(err)
	}
	if !info.Mode().IsRegular() {
		cleanup.Close(file)
		return nil, branchInvalid("session metadata must be a regular file")
	}
	if info.Mode().Perm()&0o077 != 0 {
		cleanup.Close(file)
		return nil, branchInvalid("session permissions must be owner-only")
	}
	return file, nil
}

func readHeader(path string) (jsontext.Value, int64, error) {
	file, err := accountFile(path)
	if err != nil {
		return nil, 0, err
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return nil, 0, rustIOError(err)
	}
	created := int64(0)
	if mod := info.ModTime(); mod.After(time.Unix(0, 0)) {
		created = mod.Unix()
	}
	reader := bufio.NewReaderSize(io.LimitReader(file, maxScanBytes), journalBufferBytes)
	line, readErr := reader.ReadBytes('\n')
	if len(line) == 0 || line[len(line)-1] != '\n' {
		if readErr != nil && readErr != io.EOF {
			return nil, 0, rustIOError(readErr)
		}
		return nil, 0, branchInvalid("session header is incomplete")
	}
	if !jsontext.Value(line).IsValid() {
		return nil, 0, errors.New("invalid JSON")
	}
	record, ok := parseObject(line)
	if !ok {
		return nil, 0, branchInvalid("invalid session header")
	}
	version, ok := objectUint(record, "version")
	if !ok || version != 1 {
		return nil, 0, branchInvalid("invalid session header")
	}
	headerValue, present := record["entry"]
	if !present {
		return nil, 0, branchInvalid("invalid session header")
	}
	header, ok := parseObject(headerValue)
	if !ok {
		return nil, 0, branchInvalid("invalid session header")
	}
	if kind, _ := objectString(header, "type"); kind != "session" {
		return nil, 0, branchInvalid("invalid session header")
	}
	return cloneValue(headerValue), created, nil
}

type branchSummary struct {
	pages     int
	model     string
	preview   string
	label     *string
	truncated bool
}

func readSummary(path string) (branchSummary, error) {
	file, err := accountFile(path)
	if err != nil {
		return branchSummary{}, err
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return branchSummary{}, rustIOError(err)
	}
	truncated := info.Size() > maxScanBytes
	data, err := io.ReadAll(io.LimitReader(file, maxScanBytes))
	if err != nil {
		return branchSummary{}, rustIOError(err)
	}
	summary := branchSummary{truncated: truncated}
	first := true
	for _, line := range splitInclusiveLines(data) {
		if !jsontext.Value(line).IsValid() {
			continue
		}
		record, ok := parseObject(line)
		if !ok {
			continue
		}
		version, ok := objectUint(record, "version")
		if !ok || version != 1 {
			continue
		}
		entryValue, present := record["entry"]
		if !present {
			continue
		}
		entry, ok := parseObject(entryValue)
		if !ok {
			continue
		}
		if first {
			first = false
			if label, ok := objectString(entry, "branch_label"); ok {
				clean := sanitizeText(label, 80)
				if clean != "" {
					summary.label = &clean
				}
			}
			continue
		}
		kind, _ := objectString(entry, "type")
		if kind == "message" {
			if message, ok := objectObject(entry, "message"); ok {
				if role, _ := objectString(message, "role"); role == "user" {
					summary.pages++
					if summary.preview == "" {
						text, _ := objectString(message, "text")
						summary.preview = sanitizeText(text, maxPreview)
					}
				}
			}
		}
		if kind == "model" {
			provider, _ := objectString(entry, "provider")
			model, _ := objectString(entry, "model")
			summary.model = sanitizeText(provider+"/"+model, 80)
		}
	}
	return summary, nil
}

func splitInclusiveLines(data []byte) [][]byte {
	var lines [][]byte
	for len(data) > 0 {
		index := strings.IndexByte(string(data), '\n')
		if index < 0 {
			break
		}
		lines = append(lines, data[:index+1])
		data = data[index+1:]
	}
	return lines
}

func rootOf(header jsontext.Value, current string) string {
	o, ok := parseObject(header)
	if !ok {
		return current
	}
	lineage, ok := objectArray(o, "branch_lineage")
	if !ok || len(lineage) == 0 {
		return current
	}
	entry, ok := parseObject(lineage[0])
	if !ok {
		return current
	}
	id, ok := objectString(entry, "session")
	if !ok || id == "" {
		return current
	}
	return id
}

func lineageIDs(header jsontext.Value) []string {
	o, ok := parseObject(header)
	if !ok {
		return nil
	}
	lineage, ok := objectArray(o, "branch_lineage")
	if !ok {
		return nil
	}
	var ids []string
	for _, item := range lineage {
		entry, ok := parseObject(item)
		if !ok {
			continue
		}
		id, ok := objectString(entry, "session")
		if ok && id != "" {
			ids = append(ids, id)
		}
	}
	return ids
}

type sessionHeader struct {
	id      string
	path    string
	header  jsontext.Value
	created int64
}

func jsonEqual(a, b jsontext.Value) bool {
	ca, errA := protocol.Canonical(a)
	cb, errB := protocol.Canonical(b)
	if errA != nil || errB != nil {
		return string(a) == string(b)
	}
	return string(ca) == string(cb)
}

func collectHeaders(state string, workspace jsontext.Value) ([]sessionHeader, bool, error) {
	var headers []sessionHeader
	seen := map[string]bool{}
	scanned := 0
	for _, directory := range SessionDirectories(state) {
		entries, err := os.ReadDir(directory)
		if err != nil {
			if errors.Is(err, os.ErrNotExist) {
				continue
			}
			return nil, false, rustIOError(err)
		}
		for _, entry := range entries {
			if scanned >= 10_000 {
				return headers, true, nil
			}
			scanned++
			info, err := entry.Info()
			if err != nil {
				return nil, false, err
			}
			if !info.Mode().IsRegular() {
				continue
			}
			path := filepath.Join(directory, entry.Name())
			if filepath.Ext(path) != ".jsonl" {
				continue
			}
			id := strings.TrimSuffix(entry.Name(), filepath.Ext(entry.Name()))
			if id == "" || len(id) > 80 || !utf8.ValidString(id) {
				continue
			}
			if seen[id] {
				continue
			}
			header, created, err := readHeader(path)
			if err != nil {
				continue
			}
			headerObj, ok := parseObject(header)
			if !ok {
				continue
			}
			headerWorkspace := headerObj["workspace"]
			if headerWorkspace == nil {
				headerWorkspace = jsonNull()
			}
			candidateWorkspace := workspace
			if candidateWorkspace == nil {
				candidateWorkspace = jsonNull()
			}
			if !jsonEqual(headerWorkspace, candidateWorkspace) {
				continue
			}
			seen[id] = true
			headers = append(headers, sessionHeader{id: id, path: path, header: header, created: created})
		}
	}
	sort.SliceStable(headers, func(i, j int) bool {
		if headers[i].created != headers[j].created {
			return headers[i].created > headers[j].created
		}
		return headers[i].id < headers[j].id
	})
	return headers, false, nil
}

func currentBranchSummary(records []jsontext.Value) branchSummary {
	summary := branchSummary{pages: len(IndexPages(records))}
	for i := len(records) - 1; i >= 0; i-- {
		if recordKind(records[i]) != "model" {
			continue
		}
		provider, _ := recordString(records[i], "provider")
		model, _ := recordString(records[i], "model")
		summary.model = sanitizeText(provider+"/"+model, 80)
		break
	}
	for _, record := range records {
		if recordKind(record) != "message" {
			continue
		}
		if role, _ := recordString(record, "role"); role != "user" && recordRole(record) != "user" {
			continue
		}
		if recordRole(record) != "user" {
			continue
		}
		o, _ := parseObject(record)
		message, _ := objectObject(o, "message")
		text, _ := objectString(message, "text")
		summary.preview = sanitizeText(text, maxPreview)
		break
	}
	summary.label = BranchLabel(records)
	return summary
}

func currentPages(records []jsontext.Value) ([]any, bool) {
	all := IndexPages(records)
	start := max(0, len(all)-maxBranchPages)
	pages := make([]any, 0, len(all)-start)
	for _, page := range all[start:] {
		preview := ""
		index := int(page.PromptID) - 1
		if index >= 0 && index < len(records) {
			o, _ := parseObject(records[index])
			message, _ := objectObject(o, "message")
			text, _ := objectString(message, "text")
			previous := ""
			if text != "" {
				previous = text
			}
			preview = sanitizeText(previous, maxPreview)
		}
		var archived any
		if page.Archived != nil {
			archived = *page.Archived
		}
		pages = append(pages, map[string]any{
			"page": uint(page.Index) + 1, "prompt_id": page.PromptID, "archived": archived,
			"favorite": page.Favorite, "detached": page.Detached,
			"current": int(page.Index)+1 == len(all), "preview": preview,
		})
	}
	return pages, start > 0
}

func branchStatus(current, active bool) string {
	if !current {
		return "saved"
	}
	if active {
		return "active"
	}
	return "idle"
}

func relatedBranch(id, current, root string, currentLineage, lineage []string) bool {
	if id == current || id == root {
		return true
	}
	for _, parent := range currentLineage {
		if parent == id {
			return true
		}
	}
	for _, parent := range lineage {
		if parent == root {
			return true
		}
	}
	return false
}

// BranchTree returns bounded page and branch metadata.
func BranchTree(state, currentID string, records []jsontext.Value, active bool) (jsontext.Value, error) {
	if len(records) == 0 || recordKind(records[0]) != "session" {
		return nil, branchInvalid("session is not initialized")
	}
	headerValue := records[0]
	header, _ := parseObject(headerValue)
	workspace := header["workspace"]
	if workspace == nil {
		workspace = jsonNull()
	}
	root := rootOf(headerValue, currentID)
	currentLineage := lineageIDs(headerValue)
	headers, truncated, err := collectHeaders(state, workspace)
	if err != nil {
		return nil, err
	}
	branches := []any{}
	pages := []any{}
	for _, item := range headers {
		lineage := lineageIDs(item.header)
		if !relatedBranch(item.id, currentID, root, currentLineage, lineage) {
			continue
		}
		if len(branches) >= maxBranches {
			truncated = true
			break
		}
		var summary branchSummary
		if item.id == currentID {
			summary = currentBranchSummary(records)
		} else {
			summary, err = readSummary(item.path)
			if err != nil {
				return nil, err
			}
		}
		truncated = truncated || summary.truncated
		if item.id == currentID {
			var cut bool
			pages, cut = currentPages(records)
			truncated = truncated || cut
		}
		var parent any
		if len(lineage) > 0 && lineage[len(lineage)-1] != item.id {
			parent = lineage[len(lineage)-1]
		}
		label := item.id
		if summary.label != nil {
			label = *summary.label
		}
		branches = append(branches, map[string]any{
			"session": item.id, "label": label, "parent": parent, "created": item.created,
			"model": summary.model, "status": branchStatus(item.id == currentID, active),
			"pages": summary.pages, "preview": summary.preview, "current": item.id == currentID,
		})
	}
	label := currentID
	if current := BranchLabel(records); current != nil {
		label = *current
	}
	return mustJSON(map[string]any{
		"current": currentID, "root": root, "label": label, "branches": branches,
		"pages": pages, "truncated": truncated, "max_branches": maxBranches, "max_pages": maxBranchPages,
	}), nil
}
