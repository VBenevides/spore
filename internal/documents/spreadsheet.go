package documents

// Spreadsheet rendering. The cell rules are those of calamine 0.40.0, which
// the Rust release used.

import (
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
)

type cellKind int

const (
	cellEmpty cellKind = iota
	cellString
	cellInt
	cellFloat
	cellBool
	cellError
	cellDateTime
	cellDuration
	cellDateTimeISO
	cellDurationISO
)

type cellValue struct {
	kind     cellKind
	text     string // strings, errors and ISO values
	number   float64
	integer  int64
	flag     bool
	date1904 bool
}

type cell struct {
	value      cellValue
	formula    string
	hasFormula bool
}

// position is a row and a column, counted from zero.
type position struct{ row, column uint32 }

type cellRange struct{ start, end position }

func (r cellRange) contains(p position) bool {
	return p.row >= r.start.row && p.row <= r.end.row && p.column >= r.start.column && p.column <= r.end.column
}

type sheet struct {
	name, visibility, kind string
	// read gives the cells and merged ranges of a worksheet.
	read func() (map[position]cell, []cellRange, error)
}

const worksheet = "WorkSheet"

// renderWorkbook writes each sheet in workbook order.
func renderWorkbook(sheets []sheet, note string) (*Lines, error) {
	lines := &Lines{}
	if err := lines.push("", "Warning: formulas and cached values are not recalculated. External links and macros remain inactive."); err != nil {
		return nil, err
	}
	if len(sheets) == 0 {
		if err := lines.push("", "No worksheets."); err != nil {
			return nil, err
		}
	}
	for _, s := range sheets {
		if err := lines.section("## Sheet: " + escapeName(s.name) + " | visibility: " + s.visibility + " | type: " + s.kind); err != nil {
			return nil, err
		}
		if s.kind != worksheet {
			if err := lines.push("", "Not extracted: "+s.kind+" has no worksheet cells. Macros and VBA code are not read."); err != nil {
				return nil, err
			}
			continue
		}
		cells, merges, err := s.read()
		if err != nil {
			return nil, err
		}
		if note != "" {
			if err := lines.push("", note); err != nil {
				return nil, err
			}
		}
		for _, m := range merges {
			if err := lines.push("", "Merged range: "+coordinate(m.start)+":"+coordinate(m.end)); err != nil {
				return nil, err
			}
		}
		if err := renderCells(cells, lines); err != nil {
			return nil, err
		}
	}
	return lines, nil
}

// renderCells writes occupied rows in bands of eight columns. A long value
// continues in rows with the same source row.
func renderCells(cells map[position]cell, lines *Lines) error {
	type band = map[uint32]map[uint32][]string
	bands := map[uint32]band{}
	// The chunks count against the output budget before they are built.
	size := 0
	for at, c := range cells {
		if c.value.kind == cellEmpty && !c.hasFormula {
			continue
		}
		text := c.text()
		if size += len(text); size > MaxExpandedBytes {
			return ErrOutputBudget
		}
		key := at.column / 8
		if bands[key] == nil {
			bands[key] = band{}
		}
		if bands[key][at.row] == nil {
			bands[key][at.row] = map[uint32][]string{}
		}
		bands[key][at.row][at.column] = chunks(text)
	}
	if len(bands) == 0 {
		return lines.push("", "Empty sheet: no populated cells.")
	}
	for _, key := range slices.Sorted(maps.Keys(bands)) {
		if err := renderBand(bands[key], lines); err != nil {
			return err
		}
	}
	return nil
}

func renderBand(rows map[uint32]map[uint32][]string, lines *Lines) error {
	first, last := uint32(math.MaxUint32), uint32(0)
	for _, columns := range rows {
		for column := range columns {
			first, last = min(first, column), max(last, column)
		}
	}
	header, separator := "| Row |", "| --- |"
	for column := first; column <= last; column++ {
		header += " " + strings.TrimRight(coordinate(position{0, column}), "1") + " |"
		separator += " --- |"
	}
	if err := lines.push("", " "); err != nil {
		return err
	}
	if err := lines.tableHeader(header, separator); err != nil {
		return err
	}
	for _, row := range slices.Sorted(maps.Keys(rows)) {
		columns := rows[row]
		height := 0
		for _, parts := range columns {
			height = max(height, len(parts))
		}
		for part := range height {
			var out strings.Builder
			out.WriteString("| " + strconv.FormatUint(uint64(row)+1, 10))
			if part > 0 {
				out.WriteString(" (cont. " + strconv.Itoa(part+1) + ")")
			}
			out.WriteString(" |")
			for column := first; column <= last; column++ {
				value := ""
				if part < len(columns[column]) {
					value = columns[column][part]
				}
				out.WriteString(" " + value + " |")
			}
			if err := lines.row(out.String()); err != nil {
				return err
			}
		}
	}
	return nil
}

func (c cell) text() string {
	if !c.hasFormula {
		return c.value.display()
	}
	cache := "unavailable"
	if c.value.kind != cellEmpty {
		cache = c.value.display()
	}
	return "formula: =" + c.formula + "\ncached value (not recalculated): " + cache
}

// formatNumber is the Rust display form: no exponent.
func formatNumber(v float64) string {
	switch {
	case math.IsInf(v, 1):
		return "inf"
	case math.IsInf(v, -1):
		return "-inf"
	case math.IsNaN(v):
		return "NaN"
	}
	return strconv.FormatFloat(v, 'f', -1, 64)
}

func (v cellValue) display() string {
	switch v.kind {
	case cellString, cellError:
		return v.text
	case cellInt:
		return strconv.FormatInt(v.integer, 10)
	case cellFloat:
		return formatNumber(v.number)
	case cellBool:
		return strconv.FormatBool(v.flag)
	case cellDuration:
		return "duration (days): " + formatNumber(v.number)
	case cellDateTime:
		return "datetime: " + excelDateTime(v.number, v.date1904) + " | Excel serial: " + formatNumber(v.number)
	case cellDateTimeISO:
		return "datetime: " + escapeName(v.text)
	case cellDurationISO:
		return "duration: " + escapeName(v.text)
	}
	return "empty"
}

// excelDateTime converts a serial day. Excel counts 1900-02-29, which did not
// exist.
func excelDateTime(serial float64, date1904 bool) string {
	limit := 2_958_465.0
	if date1904 {
		limit = 2_957_003
	}
	days := 0
	if serial > 0 {
		days = int(min(math.Floor(serial), limit))
	}
	fraction := serial - math.Trunc(serial)
	if math.IsNaN(fraction) || math.IsInf(serial, 0) {
		fraction = 0
	}
	seconds := fraction * 86400
	milli := int(math.Round(max(0, seconds-math.Trunc(seconds)) * 1000))
	second := int(max(0, seconds))
	if milli == 1000 {
		second, milli = second+1, 0
	}
	if second == 86400 {
		return excelDateTime(math.Floor(serial)+1, date1904)
	}
	var date string
	switch {
	case date1904:
		date = time.Date(1904, 1, 1+days, 0, 0, 0, 0, time.UTC).Format("2006-01-02")
	case days >= 1 && days <= 365:
		// Use a leap year for the calendar of 1900.
		date = "1900" + time.Date(2000, 1, days, 0, 0, 0, 0, time.UTC).Format("-01-02")
	case days == 0:
		date = "1899-12-31"
	default:
		date = time.Date(1899, 12, 30+days, 0, 0, 0, 0, time.UTC).Format("2006-01-02")
	}
	clock := time.Date(2000, 1, 1, 0, 0, second, milli*1e6, time.UTC)
	return date + "T" + clock.Format("15:04:05.000")
}

var tableEscaper = strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;", `\`, "&#92;", "|", "&#124;",
	"`", "&#96;", "\r\n", "<br>", "\r", "<br>", "\n", "<br>", "\t", "&#9;")

// chunks splits a value into escaped pieces of at most 256 source bytes.
func chunks(text string) []string {
	var out []string
	for {
		end := min(len(text), 256)
		for end < len(text) && !utf8.RuneStart(text[end]) {
			end--
		}
		out = append(out, tableEscaper.Replace(text[:end]))
		if text = text[end:]; text == "" {
			return out
		}
	}
}

func escapeName(text string) string {
	return strings.ReplaceAll(strings.ReplaceAll(quoted(text), "|", `\|`), "`", "\\`")
}

func coordinate(p position) string {
	var letters []byte
	for column := uint64(p.column) + 1; column > 0; column /= 26 {
		column--
		letters = append(letters, byte('A'+column%26))
	}
	slices.Reverse(letters)
	return string(letters) + strconv.FormatUint(uint64(p.row)+1, 10)
}

// Number format kinds.
const (
	formatOther = iota
	formatDateTime
	formatDuration
)

// customFormat reports a date or duration format code.
func customFormat(format string) int {
	escaped, quote, ap, hms := false, false, false, false
	brackets, aRun, skip := 0, 0, 0
	previous := ' '
	for i, s := range format {
		if skip > 0 {
			skip--
			continue
		}
		if !escaped && !quote && brackets == 0 && (s == 'a' || s == 'A') {
			if aRun++; aRun == 3 {
				return formatDateTime
			}
		} else {
			aRun = 0
		}
		plain := !ap && brackets == 0
		switch {
		case escaped:
			escaped = false
		case s == '"' && quote:
			quote = false
		case quote:
		case s == '_' || s == '\\' || s == '*':
			escaped = true
		case s == '"':
			quote = true
		case s == ';':
			return formatOther
		case s == '[':
			brackets++
		case s == ']' && brackets == 1 && hms:
			return formatDuration
		case s == ']':
			brackets = max(0, brackets-1)
		case (s == 'a' || s == 'A') && plain:
			ap = true
		case strings.ContainsRune("pm/PM", s) && ap && brackets == 0:
			return formatDateTime
		case strings.ContainsRune("dmhysbDMHYSB", s) && plain:
			return formatDateTime
		case (s == 'g' || s == 'G') && brackets == 0 && i+7 <= len(format) && strings.EqualFold(format[i:i+7], "general"):
			skip = 6
		case (s == 'e' || s == 'E') && plain && !strings.HasPrefix(format[i+1:], "+") && !strings.HasPrefix(format[i+1:], "-"):
			return formatDateTime
		case (s == 'g' || s == 'G') && plain:
			return formatDateTime
		case hms && strings.EqualFold(string(s), string(previous)):
		default:
			hms = previous == '[' && strings.ContainsRune("mhsMHS", s)
		}
		previous = s
	}
	return formatOther
}

// builtinFormat classifies a format number of the application.
func builtinFormat(id int) int {
	switch {
	case id == 46:
		return formatDuration
	case id >= 14 && id <= 22, id >= 27 && id <= 36, id == 45, id == 47, id >= 50 && id <= 58:
		return formatDateTime
	}
	return formatOther
}

// numberValue applies a format kind to a number.
func numberValue(v float64, kind int, date1904 bool) cellValue {
	switch kind {
	case formatDateTime:
		return cellValue{kind: cellDateTime, number: v, date1904: date1904}
	case formatDuration:
		return cellValue{kind: cellDuration, number: v, date1904: date1904}
	}
	return cellValue{kind: cellFloat, number: v}
}
