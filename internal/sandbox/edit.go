// Verified edits: exact replacements in a file that the model has read.

package sandbox

import (
	"bytes"
	"cmp"
	"context"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/documents"
)

// EditEntry is one exact replacement of a multiple edit.
type EditEntry struct {
	OldText string `json:"old_text"`
	NewText string `json:"new_text"`
}

// ReadRange is one inclusive line range of a successful read. Lines start at 1.
type ReadRange struct {
	Start int `json:"start"`
	End   int `json:"end"`
}

const (
	maxEditFiles = 16
	maxEditHunks = 64
	// previewBytes includes the headers, the lines and the omission notice.
	previewBytes = 12 * 1024
	// The hint shows hintLines lines, compares hintWidth characters of a line
	// and scans hintScanLines lines. A line is near when hintCloseness of 1000
	// of its characters match.
	hintLines     = 20
	hintWidth     = 200
	hintScanLines = 200_000
	hintCloseness = 600
)

// debugQuote quotes a string as the Debug format of Rust does.
func debugQuote(text string) string {
	var out strings.Builder
	out.WriteByte('"')
	for _, r := range text {
		switch r {
		case '\t':
			out.WriteString(`\t`)
		case '\r':
			out.WriteString(`\r`)
		case '\n':
			out.WriteString(`\n`)
		case 0:
			out.WriteString(`\0`)
		case '\\', '"':
			out.WriteByte('\\')
			out.WriteRune(r)
		default:
			if unicode.IsPrint(r) && !unicode.In(r, unicode.Mn, unicode.Me) {
				out.WriteRune(r)
			} else {
				fmt.Fprintf(&out, `\u{%x}`, r)
			}
		}
	}
	out.WriteByte('"')
	return out.String()
}

func checkEditRange(operation Operation) error {
	valid := func(start, end int) bool { return start > 0 && end >= 0 && start-1 <= end }
	expected := operation.ExpectedSHA256
	if len(expected) != 64 || strings.Trim(expected, "0123456789abcdef") != "" ||
		!valid(operation.ReadStart, operation.ReadEnd) ||
		slices.ContainsFunc(operation.ReadRanges, func(r ReadRange) bool { return !valid(r.Start, r.End) }) {
		return denied("invalid verified edit or read range")
	}
	return nil
}

// authorizedLines reports that the lines are inside one range that the model
// read.
func (o *Operation) authorizedLines(first, last int) bool {
	if len(o.ReadRanges) == 0 {
		return first >= o.ReadStart && last <= o.ReadEnd
	}
	return slices.ContainsFunc(o.ReadRanges, func(r ReadRange) bool { return first >= r.Start && last <= r.End })
}

func (o *Operation) authorizedRanges() string {
	if len(o.ReadRanges) == 0 {
		return fmt.Sprintf("Read-Range: %d-%d", o.ReadStart, o.ReadEnd)
	}
	parts := make([]string, len(o.ReadRanges))
	for i, r := range o.ReadRanges {
		parts[i] = fmt.Sprintf("%d-%d", r.Start, r.End)
	}
	label := "Read-Ranges: "
	if len(parts) == 1 {
		label = "Read-Range: "
	}
	return label + strings.Join(parts, ", ")
}

// verifiedFile is an open and locked file that has the expected version.
type verifiedFile struct {
	file     *os.File
	original string
	resolved string
	info     os.FileInfo
}

func openVerified(profile *Profile, path, expected string) (_ *verifiedFile, err error) {
	if err := validateEditPath(profile, path); err != nil {
		return nil, err
	}
	resolved, err := ResolvePath(profile, path, true)
	if err != nil {
		return nil, err
	}
	file, err := os.OpenFile(resolved, os.O_RDWR|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, err
	}
	defer func() {
		if err != nil {
			unlock(file)
		}
	}()
	if err := denyOpened(file, profile, true); err != nil {
		return nil, err
	}
	info, err := file.Stat()
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, denied("verified edit requires a regular file")
	}
	if info.Mode().Perm()&0o222 == 0 {
		return nil, denied("verified edit requires a writable file")
	}
	if syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB) != nil {
		return nil, denied("file is busy; reread before editing")
	}
	data, err := io.ReadAll(file)
	if err != nil {
		return nil, err
	}
	if !utf8.Valid(data) {
		return nil, failed("stream did not contain valid UTF-8")
	}
	if documents.LooksLikeDocument(data, path) {
		return nil, denied("extracted documents do not authorize verified edits; use an explicitly authorized whole-file write")
	}
	if digest(data) != expected {
		return nil, denied("file version changed; reread " + debugQuote(path) + " before editing")
	}
	return &verifiedFile{file, string(data), resolved, info}, nil
}

// unlock releases the lock too for a descriptor that a child inherited.
func unlock(file *os.File) {
	cleanup.Report(syscall.Flock(int(file.Fd()), syscall.LOCK_UN))
	cleanup.Close(file)
}

// recheck refuses a file that was replaced or changed after the version check.
func (v *verifiedFile) recheck() error {
	current, err := os.Lstat(v.resolved)
	if err != nil {
		return err
	}
	if !current.Mode().IsRegular() || !os.SameFile(current, v.info) {
		return denied("file identity changed; reread before editing")
	}
	data, err := io.ReadAll(io.NewSectionReader(v.file, 0, int64(len(v.original))+1))
	if err != nil {
		return err
	}
	if string(data) != v.original {
		return denied("file changed during edit validation")
	}
	return nil
}

func (v *verifiedFile) replace(content string, write func(*os.File, []byte) error) error {
	if _, err := v.file.Seek(0, io.SeekStart); err != nil {
		return err
	}
	if err := write(v.file, []byte(content)); err != nil {
		return err
	}
	if err := v.file.Truncate(int64(len(content))); err != nil {
		return err
	}
	return v.file.Sync()
}

func writeAll(file *os.File, data []byte) error {
	_, err := file.Write(data)
	return err
}

// commit writes the new body in place. A private backup next to the file keeps
// the original until the write or the verified rollback succeeds.
func (v *verifiedFile) commit(edited string, write func(*os.File, []byte) error) error {
	backup := v.writeBackup()
	err := v.replace(edited, write)
	if err != nil {
		if rollback := v.rollback(); rollback != nil {
			kept := ""
			if backup != "" {
				kept = " Recovery copy: " + backup
			}
			return failed(fmt.Sprintf("edit failed (%v) and restoring the original failed (%v).%s", err, rollback, kept))
		}
		err = failed(fmt.Sprintf("edit failed and the original file was restored: %v", err))
	}
	if backup != "" {
		cleanup.Report(os.Remove(backup))
	}
	return err
}

// rollback restores the original bytes and reads them back.
func (v *verifiedFile) rollback() error {
	if err := v.replace(v.original, writeAll); err != nil {
		return err
	}
	data, err := io.ReadAll(io.NewSectionReader(v.file, 0, int64(len(v.original))+1))
	if err == nil && !bytes.Equal(data, []byte(v.original)) {
		err = errors.New("restored bytes differ")
	}
	return err
}

// writeBackup gives "" for a directory that refuses a new file.
func (v *verifiedFile) writeBackup() string {
	path := filepath.Join(filepath.Dir(v.resolved), "."+filepath.Base(v.resolved)+".spore-edit-backup")
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL|syscall.O_NOFOLLOW, fs.FileMode(0o600))
	if err != nil {
		return ""
	}
	_, err = file.WriteString(v.original)
	if err := cmp.Or(err, file.Sync(), file.Close()); err != nil {
		cleanup.Close(file)
		cleanup.Report(os.Remove(path))
		return ""
	}
	return path
}

// lineSpan gives the first and last line of a match that is not empty.
func lineSpan(text string, index, length int) (int, int) {
	first := strings.Count(text[:index], "\n") + 1
	matched := text[index : index+length]
	last := first + strings.Count(matched, "\n")
	if strings.HasSuffix(matched, "\n") {
		last--
	}
	return first, last
}

// matchIndexes finds the matches that do not overlap, from the left.
func matchIndexes(text, old string) []int {
	var found []int
	for from := 0; ; {
		index := strings.Index(text[from:], old)
		if index < 0 {
			return found
		}
		found = append(found, from+index)
		from += index + len(old)
	}
}

func suggestedRange(first, last int) (int, int) { return max(first-5, 1), last + 5 }

func clipLine(text string) string {
	count := 0
	for index := range text {
		if count == hintWidth {
			return text[:index] + "…"
		}
		count++
	}
	return text
}

// closeness is the share, of 1000, of the characters that two trimmed lines have
// in common at their start and end.
func closeness(left []rune, line string) int {
	right := trimmedRunes(line)
	longest := max(len(left), len(right))
	if longest == 0 {
		return 0
	}
	shortest := min(len(left), len(right))
	prefix := 0
	for prefix < shortest && left[prefix] == right[prefix] {
		prefix++
	}
	suffix := 0
	for suffix < shortest-prefix && left[len(left)-1-suffix] == right[len(right)-1-suffix] {
		suffix++
	}
	return (prefix + suffix) * 1000 / longest
}

func trimmedRunes(line string) []rune {
	var out []rune
	for _, r := range strings.TrimSpace(line) {
		if len(out) == hintWidth {
			break
		}
		out = append(out, r)
	}
	return out
}

// firstDifference says why old_text does not match the file from line begin.
func firstDifference(wanted, file []string, begin int, allowed func(int) bool) string {
	for offset, line := range wanted {
		if begin+offset < len(file) && file[begin+offset] == line {
			continue
		}
		if begin+offset >= len(file) {
			return fmt.Sprintf("the file ends at line %d but old_text continues", len(file))
		}
		have := file[begin+offset]
		number := begin + offset + 1
		old, new := debugQuote(clipLine(line)), debugQuote(clipLine(have))
		switch {
		case !allowed(number):
			return fmt.Sprintf("the first difference is at line %d, outside the authorized read range", number)
		case strings.TrimSpace(have) == strings.TrimSpace(line):
			return fmt.Sprintf("first difference at line %d: only leading or trailing whitespace differs (old_text has %s, the file has %s)", number, old, new)
		}
		return fmt.Sprintf("first difference at line %d: old_text has %s but the file has %s", number, old, new)
	}
	return "every line of old_text matches; the line endings or the final newline differ"
}

// nearestTextHint describes the file text nearest to an old_text that does not
// match. It shows only lines of the authorized ranges.
func (o *Operation) nearestTextHint(original, old string) string {
	wanted := textLines(old)
	anchor := slices.IndexFunc(wanted, func(line string) bool { return strings.TrimSpace(line) != "" })
	if anchor < 0 {
		return ""
	}
	file := textLines(original)
	file = file[:min(len(file), hintScanLines)]
	allowed := func(number int) bool { return o.authorizedLines(number, number) }
	inside, outside := -1, -1
	var insideScore, outsideScore int
	want := trimmedRunes(wanted[anchor])
	for index, line := range file {
		score := closeness(want, line)
		if score < hintCloseness {
			continue
		}
		slot, best := &outside, &outsideScore
		if allowed(index + 1) {
			slot, best = &inside, &insideScore
		}
		if *slot < 0 || score > *best {
			*slot, *best = index, score
		}
	}
	if inside < 0 {
		if outside < 0 {
			return ""
		}
		from, to := suggestedRange(outside+1, outside+1)
		return fmt.Sprintf("the nearest text is at line %d, outside the authorized read range (%s); read %d-%d of %s and retry",
			outside+1, o.authorizedRanges(), from, to, debugQuote(o.Path))
	}
	begin := max(inside-anchor, 0)
	var text strings.Builder
	fmt.Fprintf(&text, "nearest text in %s:", debugQuote(o.Path))
	for number := begin; number < min(begin+min(len(wanted), hintLines), len(file)); number++ {
		if !allowed(number + 1) {
			break
		}
		fmt.Fprintf(&text, "\n%6d | %s", number+1, clipLine(file[number]))
	}
	text.WriteByte('\n')
	text.WriteString(firstDifference(wanted, file, begin, allowed))
	return text.String()
}

func notFound(hint, head string) error {
	if hint != "" {
		head += "\n" + hint
	}
	return denied(head)
}

// replacement is one change of the original: the bytes from..to become text.
type replacement struct {
	from, to, index, first, last int
	text                         string
}

type preparedEdit struct {
	verified *verifiedFile
	edited   string
	spans    [][2]int // one for each edit, in the order of the call
	preview  string
}

func (p *preparedEdit) commit() error {
	if err := p.verified.recheck(); err != nil {
		return err
	}
	return p.verified.commit(p.edited, writeAll)
}

// locateEdit finds the single match of edit number of count.
func (o *Operation) locateEdit(original string, edit EditEntry, number, count int) (replacement, error) {
	none := replacement{}
	switch found := matchIndexes(original, edit.OldText); len(found) {
	case 0:
		return none, notFound(o.nearestTextHint(original, edit.OldText),
			fmt.Sprintf("edit %d of %d old_text was not found in %s; reread the file and retry", number, count, debugQuote(o.Path)))
	case 1:
		first, last := lineSpan(original, found[0], len(edit.OldText))
		if !o.authorizedLines(first, last) {
			from, to := suggestedRange(first, last)
			return none, denied(fmt.Sprintf("edit %d of %d is outside the last authorized read range (%s; match lines %d-%d); read %d-%d of %s and retry",
				number, count, o.authorizedRanges(), first, last, from, to, debugQuote(o.Path)))
		}
		return replacement{found[0], found[0] + len(edit.OldText), number - 1, first, last, edit.NewText}, nil
	default:
		spans := make([]string, len(found))
		for i, index := range found {
			first, last := lineSpan(original, index, len(edit.OldText))
			spans[i] = fmt.Sprintf("%d-%d", first, last)
		}
		return none, denied(fmt.Sprintf("edit %d of %d old_text matches %d times in %s (lines %s); include more surrounding context and retry",
			number, count, len(found), debugQuote(o.Path), strings.Join(spans, ", ")))
	}
}

// locateSingle is locateEdit for the single edit, which can fill an empty file.
func (o *Operation) locateSingle(original string) (replacement, error) {
	old, none := o.OldText, replacement{}
	if old == "" {
		if original != "" {
			return none, denied("empty old_text requires an empty file")
		}
		if o.ReadStart != 1 || o.ReadEnd != 0 {
			return none, denied("empty old_text requires a read range of 1-0")
		}
		return replacement{first: 1, last: 1, text: o.NewText}, nil
	}
	found := matchIndexes(original, old)
	if len(found) == 0 {
		return none, notFound(o.nearestTextHint(original, old), "edit text was not found")
	}
	if len(found) > 1 {
		return none, denied("edit match must occur exactly once")
	}
	first, last := lineSpan(original, found[0], len(old))
	if !o.authorizedLines(first, last) {
		from, to := suggestedRange(first, last)
		return none, denied(fmt.Sprintf("edit is outside the last authorized read range (%s; match lines %d-%d); read %d-%d of %s and retry",
			o.authorizedRanges(), first, last, from, to, debugQuote(o.Path)))
	}
	return replacement{found[0], found[0] + len(old), 0, first, last, o.NewText}, nil
}

func checkBatchSize(edits []EditEntry) error {
	if len(edits) == 0 {
		return denied("a verified edit batch requires at least one edit")
	}
	for index, edit := range edits {
		if edit.OldText == "" {
			return denied(fmt.Sprintf("edit %d of %d has empty old_text; fill an empty file with a single verified edit", index+1, len(edits)))
		}
	}
	return nil
}

func (o *Operation) locateBatch(original string) ([]replacement, error) {
	count := len(o.Edits)
	matches := make([]replacement, 0, count)
	for i, edit := range o.Edits {
		match, err := o.locateEdit(original, edit, i+1, count)
		if err != nil {
			return nil, err
		}
		matches = append(matches, match)
	}
	slices.SortStableFunc(matches, func(a, b replacement) int { return a.from - b.from })
	for i := 1; i < len(matches); i++ {
		if left, right := matches[i-1], matches[i]; right.from < left.to {
			return nil, denied(fmt.Sprintf("edit %d of %d overlaps edit %d of %d (match lines %d-%d and %d-%d); merge the overlapping edits into one and retry",
				right.index+1, count, left.index+1, count, left.first, left.last, right.first, right.last))
		}
	}
	return matches, nil
}

// prepareEdit checks one edit operation and computes its result. The caller
// releases the file.
func prepareEdit(profile *Profile, o Operation) (_ *preparedEdit, err error) {
	defer func() { err = ioFailure(err) }()
	batch := o.Kind == OpVerifiedEditBatch
	if batch {
		if err := checkBatchSize(o.Edits); err != nil {
			return nil, err
		}
	}
	if err := checkEditRange(o); err != nil {
		return nil, err
	}
	verified, err := openVerified(profile, o.Path, o.ExpectedSHA256)
	if err != nil {
		return nil, err
	}
	original := verified.original
	var matches []replacement
	if batch {
		matches, err = o.locateBatch(original)
	} else {
		var match replacement
		match, err = o.locateSingle(original)
		matches = []replacement{match}
	}
	if err != nil {
		unlock(verified.file)
		return nil, err
	}
	var edited strings.Builder
	cursor := 0
	changed := make([][2]int, len(matches))
	spans := make([][2]int, len(matches))
	for i, match := range matches {
		edited.WriteString(original[cursor:match.from])
		begin := edited.Len()
		edited.WriteString(match.text)
		changed[i] = [2]int{begin, edited.Len()}
		spans[match.index] = [2]int{match.first, match.last}
		cursor = match.to
	}
	edited.WriteString(original[cursor:])
	result := edited.String()
	preview := changedPreview(result, changed) + o.carriedRanges(original, result, matches)
	return &preparedEdit{verified, result, spans, preview}, nil
}

// changedLines gives the changed line ranges, with adjacent ranges joined.
func changedLines(edited string, changed [][2]int) [][2]int {
	lineCount := len(textLines(edited))
	var ranges [][2]int
	for _, change := range changed {
		var first, last int
		if start, end := change[0], change[1]; start == end {
			first = min(strings.Count(edited[:start], "\n")+1, lineCount)
			last = first
		} else {
			first, last = lineSpan(edited, start, end-start)
		}
		if n := len(ranges); n > 0 && first <= ranges[n-1][1]+1 {
			ranges[n-1][1] = max(ranges[n-1][1], last)
		} else {
			ranges = append(ranges, [2]int{first, last})
		}
	}
	return ranges
}

// changedPreview shows complete lines of the changed regions.
func changedPreview(edited string, changed [][2]int) string {
	output := "Version: " + digest([]byte(edited))
	if edited == "" {
		return output + "\nChanged-Range: 1-0"
	}
	const omitted = "\nPreview omitted: remaining changed lines exceed the byte limit."
	lines := textLines(edited)
	next := 0 // the index of the next line that no range has used
	for _, r := range changedLines(edited, changed) {
		first, last := r[0], r[1]
		reserved := len(output) + len(omitted)
		var body strings.Builder
		visible, cut := 0, false
		for next < len(lines) {
			line, number := lines[next], next+1
			next++
			if number < first {
				continue
			}
			header := fmt.Sprintf("\nChanged-Range: %d-%d", first, number)
			prefix := fmt.Sprintf("\n%d: ", number)
			if reserved+len(header)+body.Len()+len(prefix)+len(line) > previewBytes {
				cut = true
				break
			}
			body.WriteString(prefix)
			body.WriteString(line)
			visible = number
			if number == last {
				break
			}
		}
		if visible != 0 {
			output += fmt.Sprintf("\nChanged-Range: %d-%d", first, visible) + body.String()
		}
		if cut {
			return output + omitted
		}
	}
	return output
}

// carriedRanges gives the complete and unchanged lines that the model read, with
// their numbers in the new version.
func (o *Operation) carriedRanges(original, edited string, matches []replacement) string {
	// bytes and lines are the shifts after each change.
	type shift struct{ from, to, bytes, lines int }
	changes := make([]shift, len(matches))
	delta, lineDelta := 0, 0
	for i, m := range matches {
		delta += len(m.text) - (m.to - m.from)
		lineDelta += strings.Count(m.text, "\n") - strings.Count(original[m.from:m.to], "\n")
		changes[i] = shift{m.from, m.to, delta, lineDelta}
	}
	var carried [][2]int
	from, number, done := 0, 0, 0
	for line := range strings.Lines(original) {
		start, end := from, from+len(line)
		from = end
		number++
		if !o.authorizedLines(number, number) {
			continue
		}
		for done < len(changes) && changes[done].to <= start {
			done++
		}
		if done < len(changes) && changes[done].from < end && changes[done].to > start {
			continue
		}
		var last shift
		if done > 0 {
			last = changes[done-1]
		}
		mapped, mappedEnd := start+last.bytes, end+last.bytes
		if mapped != 0 && edited[mapped-1] != '\n' || mappedEnd != len(edited) && edited[mappedEnd-1] != '\n' {
			continue
		}
		moved := number + last.lines
		if n := len(carried); n > 0 && moved == carried[n-1][1]+1 {
			carried[n-1][1] = moved
		} else {
			carried = append(carried, [2]int{moved, moved})
		}
	}
	var out strings.Builder
	for _, r := range carried {
		fmt.Fprintf(&out, "\nCarried-Range: %d-%d", r[0], r[1])
	}
	return out.String()
}

// verifiedEdit runs one single or multiple edit of one file.
func verifiedEdit(profile *Profile, operation Operation) (string, error) {
	prepared, err := prepareEdit(profile, operation)
	if err != nil {
		return "", err
	}
	defer unlock(prepared.verified.file)
	if err := prepared.commit(); err != nil {
		return "", err
	}
	label := "Match-Range: "
	if operation.Kind == OpVerifiedEditBatch {
		label = "Match-Ranges: "
	}
	spans := make([]string, len(prepared.spans))
	for i, span := range prepared.spans {
		spans[i] = fmt.Sprintf("%d-%d", span[0], span[1])
	}
	return "file edited with verified version and read range\n" + label + strings.Join(spans, ", ") + "\n" + prepared.preview, nil
}

// checkEditFiles checks the kinds and aliases before it takes any lock.
func checkEditFiles(profile *Profile, files []Operation) error {
	if len(files) == 0 || len(files) > maxEditFiles {
		return denied("files must contain between 1 and 16 entries")
	}
	hunks := 0
	paths := map[string]bool{}
	for _, file := range files {
		switch file.Kind {
		case OpVerifiedEdit:
			hunks++
		case OpVerifiedEditBatch:
			hunks += len(file.Edits)
		default:
			return denied("files accepts only verified edits")
		}
		if hunks > maxEditHunks {
			return denied("files exceeds 64 edit hunks")
		}
		if err := validateEditPath(profile, file.Path); err != nil {
			return ioFailure(err)
		}
		resolved, err := ResolvePath(profile, file.Path, true)
		if err != nil {
			return ioFailure(err)
		}
		if paths[resolved] {
			return denied("files contains duplicate paths")
		}
		paths[resolved] = true
	}
	return nil
}

// editFiles checks and locks all files before the first write. A later failure
// can leave earlier files written, and the output names them.
func editFiles(profile *Profile, files []Operation, cancelled func() bool) (Output, error) {
	if err := checkEditFiles(profile, files); err != nil {
		return Output{}, err
	}
	var prepared []*preparedEdit
	defer func() {
		for _, edit := range prepared {
			unlock(edit.verified.file)
		}
	}()
	preflight := func(path string, err error) error {
		return denied("Preflight failed for " + debugQuote(path) + ": " + err.Error())
	}
	for _, file := range files {
		if cancelled() {
			return Output{}, ErrCancelled
		}
		edit, err := prepareEdit(profile, file)
		if err != nil {
			return Output{}, preflight(file.Path, err)
		}
		prepared = append(prepared, edit)
	}
	for i, edit := range prepared {
		if err := ioFailure(edit.verified.recheck()); err != nil {
			return Output{}, preflight(files[i].Path, err)
		}
	}
	var stdout strings.Builder
	for i, edit := range prepared {
		path := files[i].Path
		if cancelled() {
			return Output{
				Stdout:   "Batch-Partial: true\n" + stdout.String(),
				Stderr:   "Batch cancelled before " + debugQuote(path) + ". Earlier File entries were applied. Later entries were not attempted. Reread affected paths.",
				ExitCode: 130,
			}, nil
		}
		if err := ioFailure(edit.commit()); err != nil {
			return Output{
				Stdout:   "Batch-Partial: true\n" + stdout.String(),
				Stderr:   fmt.Sprintf("Batch stopped at %s: %v. Earlier File entries were applied. Later entries were not attempted. Reread affected paths before retrying.", debugQuote(path), err),
				ExitCode: 1,
			}, nil
		}
		quoted, err := json.Marshal(path, json.Deterministic(true))
		if err != nil {
			return Output{}, failed(err.Error())
		}
		fmt.Fprintf(&stdout, "\nFile-Index: %d\nFile: %s\n%s\n", i, quoted, edit.preview)
	}
	return Output{Stdout: stdout.String()}, nil
}

// stopped reports a cancellation of either context.
func stopped(contexts ...context.Context) func() bool {
	return func() bool {
		return slices.ContainsFunc(contexts, func(ctx context.Context) bool { return ctx.Err() != nil })
	}
}
