package documents

import (
	"crypto/sha256"
	"encoding/json/jsontext"
	"fmt"
	"strings"
	"unicode/utf8"
)

// Lines is the extracted text, with bounded rows. Contexts holds the headings
// that a window repeats when it starts at or after a row.
type Lines struct {
	Rows     []string         `json:"rows"`
	Size     int              `json:"size"`
	Contexts map[int][]string `json:"contexts"`
	Current  []string         `json:"current"`
}

func (l *Lines) context(rows ...string) {
	if l.Contexts == nil {
		l.Contexts = map[int][]string{}
	}
	l.Contexts[len(l.Rows)] = rows
}

// section starts a source section.
func (l *Lines) section(heading string) error {
	if len(heading) > 4096 {
		return ErrOutputBudget
	}
	l.context()
	if err := l.push("", heading); err != nil {
		return err
	}
	l.Current = []string{heading}
	l.context(heading)
	return nil
}

func (l *Lines) tableHeader(header, separator string) error {
	l.context(l.Current...)
	if err := l.row(header); err != nil {
		return err
	}
	rows := append(append([]string(nil), l.Current...), header)
	l.context(rows...)
	if err := l.row(separator); err != nil {
		return err
	}
	l.context(append(rows[:len(rows):len(rows)], separator)...)
	return nil
}

// row adds one row that is never split.
func (l *Lines) row(row string) error {
	if len(row) > 24<<10 || strings.ContainsAny(row, "\r\n") {
		return ErrOutputBudget
	}
	if l.Size += len(row) + 1; l.Size > MaxExpandedBytes {
		return ErrOutputBudget
	}
	l.Rows = append(l.Rows, row)
	return nil
}

// textLines splits at line ends and drops the empty end.
func textLines(text string) []string {
	if text == "" {
		return nil
	}
	lines := strings.Split(strings.TrimSuffix(text, "\n"), "\n")
	for i, line := range lines {
		if i < len(lines)-1 || strings.HasSuffix(text, "\n") {
			lines[i] = strings.TrimSuffix(line, "\r")
		}
	}
	return lines
}

// push adds text and puts the source reference on each row.
func (l *Lines) push(reference, text string) error {
	if len(reference) > 1024 {
		return ErrOutputBudget
	}
	for _, rest := range textLines(text) {
		for {
			end := min(len(rest), 4096-len(reference))
			for end < len(rest) && !utf8.RuneStart(rest[end]) {
				end--
			}
			if err := l.row(reference + rest[:end]); err != nil {
				return err
			}
			if rest = rest[end:]; rest == "" {
				break
			}
		}
	}
	return nil
}

// Output is one window of a document.
type Output struct {
	Stdout    string `json:"stdout"`
	Truncated bool   `json:"truncated"`
}

// Room for the fixed metadata and continuation fields within 50 KiB.
const bodyBudget = 50<<10 - 1024

func checkRange(offset, limit int) error {
	if offset < 1 || limit < 1 || limit > 2000 {
		return ErrInvalidRange
	}
	return nil
}

// render returns the rows from offset, counted from one.
func render(format Format, data []byte, lines *Lines, offset, limit int) (Output, error) {
	if err := checkRange(offset, limit); err != nil {
		return Output{}, err
	}
	start := offset - 1
	var body strings.Builder
	if start < len(lines.Rows) {
		best := -1
		for at := range lines.Contexts {
			if at <= start && at > best {
				best = at
			}
		}
		for _, row := range lines.Contexts[best] {
			body.WriteString(row + "\n")
		}
	}
	end := start
	for i := start; i < len(lines.Rows) && i-start < limit; i++ {
		if body.Len()+len(lines.Rows[i])+1 > bodyBudget {
			break
		}
		body.WriteString(lines.Rows[i] + "\n")
		end = i + 1
	}
	truncated := end < len(lines.Rows)
	window := "empty"
	if end != start {
		window = fmt.Sprintf("%d-%d", offset, end)
	}
	stdout := fmt.Sprintf("Document-Format: %s\nSource-SHA256: %x\nExtracted-Range: %s\nExtracted-Lines: %d\n%s",
		format, sha256.Sum256(data), window, len(lines.Rows), body.String())
	if truncated {
		stdout += fmt.Sprintf("Next-Offset: %d\n", end+1)
	}
	return Output{stdout, truncated}, nil
}

// quoted is the JSON form of a text.
func quoted(text string) string {
	result, err := jsontext.AppendQuote(nil, strings.ToValidUTF8(text, "\ufffd"))
	if err != nil {
		return ""
	}
	return string(result)
}
