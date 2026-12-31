package documents

import (
	"bytes"
	"encoding/xml"
	"io"
	"strconv"
	"strings"
	"unicode/utf8"
)

// sheetXML reads raw tags. End names are not checked, as in the Rust reader.
type sheetXML struct {
	decoder *xml.Decoder
	data    []byte
}

func newSheetXML(data []byte) sheetXML {
	decoder := xml.NewDecoder(bytes.NewReader(data))
	decoder.CharsetReader = func(_ string, r io.Reader) (io.Reader, error) { return r, nil }
	return sheetXML{decoder, data}
}

// token gives the next token and its source bytes.
func (x sheetXML) token() (xml.Token, []byte, error) {
	from := x.decoder.InputOffset()
	token, err := x.decoder.RawToken()
	return token, x.data[from:x.decoder.InputOffset()], err
}

func isCDATA(raw []byte) bool { return bytes.HasPrefix(raw, []byte("<![CDATA[")) }

// next gives the next token. The end of the data is an error.
func (x sheetXML) next() (xml.Token, error) {
	token, err := x.decoder.RawToken()
	if err != nil {
		return nil, ErrInvalidSpreadsheet
	}
	return token, nil
}

// start moves past the next start tag with this local name. It reports false
// at the end tag named stop.
func (x sheetXML) start(name, stop string) (xml.StartElement, bool, error) {
	for {
		token, err := x.next()
		if err != nil {
			return xml.StartElement{}, false, err
		}
		switch v := token.(type) {
		case xml.StartElement:
			if v.Name.Local == name {
				return v, true, nil
			}
		case xml.EndElement:
			if v.Name.Local == stop {
				return xml.StartElement{}, false, nil
			}
		}
	}
}

// text joins the character data up to the end of the element. CDATA sections
// count only when cdata is set.
func (x sheetXML) text(element xml.StartElement, cdata bool) (string, error) {
	var out strings.Builder
	for {
		token, raw, err := x.token()
		if err != nil {
			return "", ErrInvalidSpreadsheet
		}
		switch v := token.(type) {
		case xml.CharData:
			if cdata || !isCDATA(raw) {
				out.Write(v)
			}
		case xml.EndElement:
			if v.Name == element.Name {
				return out.String(), nil
			}
		}
	}
}

func (x sheetXML) skip(element xml.StartElement) error {
	_, err := x.text(element, false)
	return err
}

// attribute gives an attribute without a prefix.
func attribute(element xml.StartElement, name string) (string, bool) {
	for _, a := range element.Attr {
		if a.Name.Space == "" && a.Name.Local == name {
			return a.Value, true
		}
	}
	return "", false
}

// unescapeExcel decodes _xHHHH_ UTF-16 units.
func unescapeExcel(text string) string {
	unit := func(at int) (rune, bool) {
		if at+7 > len(text) || text[at] != '_' || text[at+1] != 'x' || text[at+6] != '_' {
			return 0, false
		}
		v, err := strconv.ParseUint(text[at+2:at+6], 16, 16)
		return rune(v), err == nil
	}
	var out strings.Builder
	for i := 0; i < len(text); {
		u, ok := unit(i)
		if !ok {
			out.WriteByte(text[i])
			i++
			continue
		}
		i += 7
		if u >= 0xd800 && u <= 0xdbff {
			if low, ok := unit(i); ok && low >= 0xdc00 && low <= 0xdfff {
				u = 0x10000 + (u-0xd800)<<10 + (low - 0xdc00)
				i += 7
			}
		}
		if !utf8.ValidRune(u) {
			u = utf8.RuneError
		}
		out.WriteRune(u)
	}
	return out.String()
}

// richString reads a shared or inline string. Phonetic text is left out.
func (x sheetXML) richString(closing xml.StartElement) (string, error) {
	var out strings.Builder
	phonetic := false
	for {
		token, err := x.next()
		if err != nil {
			return "", err
		}
		switch v := token.(type) {
		case xml.StartElement:
			if v.Name.Local == "rPh" {
				phonetic = true
			} else if v.Name.Local == "t" && !phonetic {
				space := ""
				for _, a := range v.Attr {
					if a.Name.Space == "xml" && a.Name.Local == "space" {
						space = a.Value
					}
				}
				text, err := x.text(v, true)
				if err != nil {
					return "", err
				}
				if space != "preserve" {
					text = strings.Trim(text, " \t\r\n")
				}
				if out.Len()+len(text) > MaxExpandedBytes {
					return "", ErrOutputBudget
				}
				out.WriteString(unescapeExcel(text))
			}
		case xml.EndElement:
			if v.Name == closing.Name {
				return out.String(), nil
			}
			if v.Name.Local == "rPh" {
				phonetic = false
			}
		}
	}
}

// cellReference reads A1 notation.
func cellReference(text string) (position, error) {
	var row, column uint32
	i := 0
	for ; i < len(text); i++ {
		c := text[i] | 0x20
		if c < 'a' || c > 'z' {
			break
		}
		if column = column*26 + uint32(c-'a') + 1; column > 16384 {
			return position{}, ErrInvalidSpreadsheet
		}
	}
	for ; i < len(text); i++ {
		if !isDigit(text[i]) {
			return position{}, ErrInvalidSpreadsheet
		}
		if row = row*10 + uint32(text[i]-'0'); row > 1_048_576 {
			return position{}, ErrInvalidSpreadsheet
		}
	}
	if row == 0 || column == 0 {
		return position{}, ErrInvalidSpreadsheet
	}
	return position{row - 1, column - 1}, nil
}

func dimension(text string) (cellRange, error) {
	parts := strings.Split(text, ":")
	if len(parts) > 2 {
		return cellRange{}, ErrInvalidSpreadsheet
	}
	start, err := cellReference(parts[0])
	if err != nil {
		return cellRange{}, err
	}
	end, err := cellReference(parts[len(parts)-1])
	if err != nil {
		return cellRange{}, err
	}
	return cellRange{
		position{min(start.row, end.row), min(start.column, end.column)},
		position{max(start.row, end.row), max(start.column, end.column)},
	}, nil
}

type xlsxBook struct {
	parts    map[string][]byte // lower case names
	strings  []string
	formats  []int
	date1904 bool
}

func partName(name string) string {
	return strings.Map(func(r rune) rune {
		if r == '\\' {
			return '/'
		}
		if r >= 'A' && r <= 'Z' {
			return r + 32
		}
		return r
	}, name)
}

func (b *xlsxBook) open(path string) (sheetXML, bool) {
	data, ok := b.parts[partName(path)]
	if !ok {
		return sheetXML{}, false
	}
	return newSheetXML(data), true
}

// workbookPath reads the package relationships.
func (b *xlsxBook) workbookPath() (directory, name string, err error) {
	x, ok := b.open("_rels/.rels")
	if !ok {
		return "", "", ErrInvalidSpreadsheet
	}
	if _, _, err := x.start("Relationships", ""); err != nil {
		return "", "", err
	}
	target, found := "", false
	for {
		element, more, err := x.start("Relationship", "Relationships")
		if err != nil {
			return "", "", err
		}
		if !more {
			break
		}
		kind, _ := attribute(element, "Type")
		if value, ok := attribute(element, "Target"); ok && strings.HasSuffix(kind, "/relationships/officeDocument") {
			target, found = value, true
		}
	}
	if !found {
		return "", "", ErrInvalidSpreadsheet
	}
	at := strings.LastIndexByte(target, '/') + 1
	directory, name = strings.TrimPrefix(target[:at], "/"), target[at:]
	if name == "" {
		name = "workbook.xml"
	}
	return directory, name, nil
}

func (b *xlsxBook) readStrings(path string) error {
	x, ok := b.open(path)
	if !ok {
		return nil
	}
	if _, _, err := x.start("sst", ""); err != nil {
		return err
	}
	size := 0
	for {
		element, more, err := x.start("si", "sst")
		if err != nil || !more {
			return err
		}
		text, err := x.richString(element)
		if err != nil {
			return err
		}
		if size += len(text) + 16; size > MaxExpandedBytes {
			return ErrOutputBudget
		}
		b.strings = append(b.strings, text)
	}
}

func (b *xlsxBook) readStyles(path string) error {
	x, ok := b.open(path)
	if !ok {
		return nil
	}
	codes := map[string]string{}
	for {
		token, err := x.next()
		if err != nil {
			return err
		}
		switch v := token.(type) {
		case xml.StartElement:
			switch v.Name.Local {
			case "numFmts":
				for {
					element, more, err := x.start("numFmt", "numFmts")
					if err != nil {
						return err
					}
					if !more {
						break
					}
					id, a := attribute(element, "numFmtId")
					code, c := attribute(element, "formatCode")
					if a && c {
						codes[id] = code
					}
				}
			case "cellXfs":
				for {
					element, more, err := x.start("xf", "cellXfs")
					if err != nil {
						return err
					}
					if !more {
						break
					}
					kind := formatOther
					if id, ok := attribute(element, "numFmtId"); ok {
						if code, custom := codes[id]; custom {
							kind = customFormat(code)
						} else if n, err := strconv.Atoi(id); err == nil && strconv.Itoa(n) == id {
							kind = builtinFormat(n)
						}
					}
					b.formats = append(b.formats, kind)
					if err := x.skip(element); err != nil {
						return err
					}
				}
			}
		case xml.EndElement:
			if v.Name.Local == "styleSheet" {
				return nil
			}
		}
	}
}

func (b *xlsxBook) relationships(path string) (map[string][2]string, error) {
	x, ok := b.open(path)
	if !ok {
		return nil, ErrInvalidSpreadsheet
	}
	out := map[string][2]string{}
	for {
		element, more, err := x.start("Relationship", "Relationships")
		if err != nil || !more {
			return out, err
		}
		if id, ok := attribute(element, "Id"); ok {
			target, _ := attribute(element, "Target")
			kind, _ := attribute(element, "Type")
			out[id] = [2]string{target, kind}
		}
	}
}

func (b *xlsxBook) readWorkbook(directory, name string, relationships map[string][2]string) ([]sheet, error) {
	x, ok := b.open(directory + name)
	if !ok {
		return nil, nil
	}
	var sheets []sheet
	paths := map[string]string{}
	for {
		token, err := x.next()
		if err != nil {
			return nil, err
		}
		if end, ok := token.(xml.EndElement); ok && end.Name.Local == "workbook" {
			break
		}
		element, ok := token.(xml.StartElement)
		if !ok {
			continue
		}
		switch element.Name.Local {
		case "workbookPr":
			if v, ok := attribute(element, "date1904"); ok {
				b.date1904 = v == "1" || v == "true"
			}
		case "sheet":
			s := sheet{visibility: "visible"}
			id := ""
			for _, a := range element.Attr {
				switch {
				case a.Name.Space == "" && a.Name.Local == "name":
					s.name = a.Value
				case a.Name.Space == "" && a.Name.Local == "state":
					if a.Value != "visible" && a.Value != "hidden" && a.Value != "veryHidden" {
						return nil, ErrInvalidSpreadsheet
					}
					s.visibility = a.Value
				case a.Name.Local == "id":
					id = a.Value
				}
			}
			relation, ok := relationships[id]
			if !ok || len(sheets) >= MaxMembers {
				return nil, ErrInvalidSpreadsheet
			}
			path, absolute := strings.CutPrefix(relation[0], "/")
			if !absolute {
				path = directory + relation[0]
			}
			switch relation[1][strings.LastIndexByte(relation[1], '/')+1:] {
			case "worksheet":
				s.kind = worksheet
			case "chartsheet":
				s.kind = "ChartSheet"
			case "dialogsheet":
				s.kind = "DialogSheet"
			case "xlMacrosheet", "xlIntlMacrosheet":
				s.kind = "MacroSheet"
			default:
				return nil, ErrInvalidSpreadsheet
			}
			// The first sheet of a repeated name is read.
			if _, ok := paths[s.name]; !ok {
				paths[s.name] = path
			}
			sheets = append(sheets, s)
		}
	}
	// Repeated parts must not repeat the work without a limit.
	work := 0
	for i := range sheets {
		path := paths[sheets[i].name]
		sheets[i].read = func() (map[position]cell, []cellRange, error) {
			if work += len(b.parts[partName(path)]); work > MaxExpandedBytes {
				return nil, nil, ErrExpansionBudget
			}
			cells, err := b.cells(path)
			if err != nil {
				return nil, nil, err
			}
			merges, err := b.merges(path)
			return cells, merges, err
		}
	}
	return sheets, nil
}

type sharedFormula struct {
	formula string
	area    cellRange
}

type xlsxSheet struct {
	book   *xlsxBook
	x      sheetXML
	shared map[uint64]sharedFormula
	arrays []sharedFormula
	size   int // bytes of the values that were read
}

func (b *xlsxBook) cells(path string) (map[position]cell, error) {
	x, ok := b.open(path)
	if !ok {
		return nil, ErrInvalidSpreadsheet
	}
	for {
		token, err := x.next()
		if err != nil {
			return nil, err
		}
		element, ok := token.(xml.StartElement)
		if !ok {
			continue
		}
		if element.Name.Local == "sheetData" {
			break
		}
		if element.Name.Local == "dimension" {
			ref, ok := attribute(element, "ref")
			if _, err := dimension(ref); !ok || err != nil {
				return nil, ErrInvalidSpreadsheet
			}
		}
	}
	s := &xlsxSheet{book: b, x: x, shared: map[uint64]sharedFormula{}}
	cells := map[position]cell{}
	var next position
	for {
		token, err := x.next()
		if err != nil {
			return nil, err
		}
		switch v := token.(type) {
		case xml.EndElement:
			switch v.Name.Local {
			case "row":
				next = position{next.row + 1, 0}
			case "sheetData":
				return cells, nil
			}
		case xml.StartElement:
			switch v.Name.Local {
			case "row":
				if r, ok := attribute(v, "r"); ok {
					// The number can have column letters before it.
					at, err := cellReference(r)
					if err != nil && r != "" && isDigit(r[0]) {
						at, err = cellReference("A" + r)
					}
					if err != nil {
						return nil, err
					}
					next.row = at.row
				}
			case "c":
				at := next
				if r, ok := attribute(v, "r"); ok {
					if at, err = cellReference(r); err != nil {
						return nil, err
					}
					next.column = at.column
				}
				c, err := s.cell(v, at)
				if err != nil {
					return nil, err
				}
				next.column++
				cells[at] = c
			}
		}
	}
}

func (s *xlsxSheet) cell(element xml.StartElement, at position) (cell, error) {
	var out cell
	style, styled := attribute(element, "s")
	kind, typed := attribute(element, "t")
	for {
		token, err := s.x.next()
		if err != nil {
			return out, err
		}
		if end, ok := token.(xml.EndElement); ok && end.Name.Local == "c" {
			break
		}
		child, ok := token.(xml.StartElement)
		if !ok {
			continue
		}
		switch child.Name.Local {
		case "f":
			out.formula, out.hasFormula, err = s.formula(child, at)
		case "is":
			var text string
			text, err = s.x.richString(child)
			out.value = cellValue{kind: cellString, text: text}
		case "v":
			out.value, err = s.value(child, style, styled, kind, typed)
		default:
			err = ErrInvalidSpreadsheet
		}
		if err != nil {
			return out, err
		}
		if s.size += len(out.formula) + len(out.value.text); s.size > MaxExpandedBytes {
			return out, ErrOutputBudget
		}
	}
	if !out.hasFormula && len(s.arrays) > 0 {
		kept := s.arrays[:0]
		for _, a := range s.arrays {
			if a.area.end.row >= at.row {
				kept = append(kept, a)
			}
		}
		s.arrays = kept
		for _, a := range s.arrays {
			if a.area.contains(at) {
				out.formula, out.hasFormula = a.formula, true
				break
			}
		}
	}
	return out, nil
}

func (s *xlsxSheet) formula(element xml.StartElement, at position) (string, bool, error) {
	text, err := s.x.text(element, false)
	if err != nil {
		return "", false, err
	}
	kind, _ := attribute(element, "t")
	ref, hasRef := attribute(element, "ref")
	if kind == "shared" {
		index, ok := attribute(element, "si")
		n, err := strconv.ParseUint(index, 10, 64)
		if !ok || err != nil {
			return "", false, ErrInvalidSpreadsheet
		}
		if hasRef {
			area, err := dimension(ref)
			if err != nil {
				return "", false, err
			}
			s.shared[n] = sharedFormula{text, area}
			return text, true, nil
		}
		template, ok := s.shared[n]
		if !ok {
			return "", false, nil
		}
		return shiftFormula(template.formula, int64(at.row)-int64(template.area.start.row),
			int64(at.column)-int64(template.area.start.column)), true, nil
	}
	if kind == "array" && hasRef {
		area, err := dimension(ref)
		if err != nil {
			return "", false, err
		}
		if len(s.arrays) >= 4096 {
			return "", false, ErrOutputBudget
		}
		s.arrays = append(s.arrays, sharedFormula{text, area})
	}
	return text, true, nil
}

func (s *xlsxSheet) value(element xml.StartElement, style string, styled bool, kind string, typed bool) (cellValue, error) {
	var text string
	switch {
	case kind == "inlineStr" || kind == "is":
		return cellValue{}, s.x.skip(element)
	case !typed || kind == "n" || kind == "s" || kind == "b":
		token, raw, err := s.x.token()
		if err != nil {
			return cellValue{}, ErrInvalidSpreadsheet
		}
		data, ok := token.(xml.CharData)
		if !ok {
			if end, ok := token.(xml.EndElement); ok && end.Name == element.Name {
				return cellValue{}, nil
			}
			return cellValue{}, s.x.skip(element)
		}
		// Only the text before the first reference is a number.
		if isCDATA(raw) || bytes.HasPrefix(raw, []byte("&")) {
			return cellValue{}, s.x.skip(element)
		}
		text = string(data)
		if i := bytes.IndexByte(raw, '&'); i >= 0 {
			text = strings.ReplaceAll(string(raw[:i]), "\r\n", "\n")
		}
		if err := s.x.skip(element); err != nil {
			return cellValue{}, err
		}
	default:
		var err error
		if text, err = s.x.text(element, false); err != nil {
			return cellValue{}, err
		}
	}
	format := formatOther
	if styled {
		n, err := strconv.ParseUint(style, 10, 64)
		if err != nil {
			n = 0
		}
		if n < uint64(len(s.book.formats)) {
			format = s.book.formats[n]
		}
	}
	switch kind {
	case "s":
		if text == "" {
			return cellValue{}, nil
		}
		n, err := strconv.ParseUint(strings.Trim(text, " \t\r\n\x0c"), 10, 64)
		if err != nil {
			n = 0
		}
		if n >= uint64(len(s.book.strings)) {
			return cellValue{}, ErrInvalidSpreadsheet
		}
		return cellValue{kind: cellString, text: s.book.strings[n]}, nil
	case "b":
		switch v := strings.TrimSpace(text); {
		case v == "":
			return cellValue{}, nil
		case v == "0" || strings.EqualFold(v, "false"):
			return cellValue{kind: cellBool}, nil
		case v == "1" || strings.EqualFold(v, "true"):
			return cellValue{kind: cellBool, flag: true}, nil
		}
		return cellValue{}, ErrInvalidSpreadsheet
	case "d":
		return cellValue{kind: cellDateTimeISO, text: text}, nil
	case "e":
		if text == "#GETTING_DATA" {
			text = "#DATA!"
		}
		return cellValue{kind: cellError, text: text}, nil
	case "str":
		return cellValue{kind: cellString, text: unescapeExcel(text)}, nil
	case "n", "":
		if typed && kind == "" {
			break
		}
		if text == "" {
			return cellValue{}, nil
		}
		if n, ok := parseNumber(strings.Trim(text, " \t\r\n\x0c")); ok {
			return numberValue(n, format, s.book.date1904), nil
		}
		if !typed {
			return cellValue{kind: cellString, text: text}, nil
		}
	}
	return cellValue{}, ErrInvalidSpreadsheet
}

// parseNumber accepts decimal numbers, infinity and NaN.
func parseNumber(text string) (float64, bool) {
	if strings.ContainsAny(text, "xX_") {
		return 0, false
	}
	n, err := strconv.ParseFloat(text, 64)
	// An overflow gives an infinite value.
	return n, err == nil || err.(*strconv.NumError).Err == strconv.ErrRange
}

// shiftFormula moves the relative references of a shared formula.
func shiftFormula(formula string, rows, columns int64) string {
	var out strings.Builder
	start, end := 0, 0
	quote := false
	flush := func(call bool) {
		if start < end {
			token := formula[start:end]
			if shifted, ok := shiftRange(token, rows, columns); ok && !call {
				token = shifted
			}
			out.WriteString(token)
		}
	}
	for i := range len(formula) {
		c := formula[i]
		if !quote && (isDigit(c) || c|0x20 >= 'a' && c|0x20 <= 'z' || strings.IndexByte(`\._$:`, c) >= 0) {
			end = i + 1
		} else {
			flush(c == '(')
			out.WriteByte(c)
			start, end = i+1, i+1
			if c == '"' {
				quote = !quote
			}
		}
		if out.Len() > 64<<10 {
			break
		}
	}
	flush(false)
	return out.String()
}

type formulaReference struct {
	row, column                 uint32
	hasRow, hasColumn           bool
	absoluteRow, absoluteColumn bool
}

func (r formulaReference) valid() bool { return r.column < 16384 && r.row < 1_048_576 }

func parseReference(name string) (formulaReference, bool) {
	var r formulaReference
	var row, column uint32
	for i := 0; i < len(name); i++ {
		c := name[i]
		letter := c|0x20 >= 'a' && c|0x20 <= 'z'
		switch {
		case c == '$' && i+1 < len(name) && name[i+1]|0x20 >= 'a' && name[i+1]|0x20 <= 'z':
			if row > 0 || column > 0 {
				return r, false
			}
			r.absoluteColumn = true
		case c == '$' && i+1 < len(name) && isDigit(name[i+1]):
			if row > 0 {
				return r, false
			}
			r.absoluteRow = true
		case letter && row == 0:
			column = column*26 + uint32(c|0x20-'a') + 1
		case isDigit(c):
			row = row*10 + uint32(c-'0')
		default:
			return r, false
		}
	}
	r.hasRow, r.hasColumn = row > 0, column > 0
	if r.hasRow {
		r.row = row - 1
	}
	if r.hasColumn {
		r.column = column - 1
	}
	return r, (r.hasRow || r.hasColumn) && r.valid()
}

func (r formulaReference) shift(rows, columns int64) (string, bool) {
	out := ""
	if r.hasColumn {
		if r.absoluteColumn {
			out = "$"
		} else {
			r.column = uint32(int64(r.column) + columns)
		}
	}
	if r.hasRow && !r.absoluteRow {
		r.row = uint32(int64(r.row) + rows)
	}
	if !r.valid() {
		return "", false
	}
	if r.hasColumn {
		out += strings.TrimRight(coordinate(position{0, r.column}), "1")
	}
	if r.hasRow {
		if r.absoluteRow {
			out += "$"
		}
		out += strconv.FormatUint(uint64(r.row)+1, 10)
	}
	return out, true
}

// shiftRange moves one cell, or a range of two references of one kind.
func shiftRange(token string, rows, columns int64) (string, bool) {
	first, second, isRange := strings.Cut(token, ":")
	a, ok := parseReference(first)
	if !ok {
		return "", false
	}
	if !isRange {
		if !a.hasRow || !a.hasColumn {
			return "", false
		}
		return a.shift(rows, columns)
	}
	b, ok := parseReference(second)
	if !ok || a.hasRow != b.hasRow || a.hasColumn != b.hasColumn {
		return "", false
	}
	x, one := a.shift(rows, columns)
	y, two := b.shift(rows, columns)
	return x + ":" + y, one && two
}

func (b *xlsxBook) merges(path string) ([]cellRange, error) {
	x, ok := b.open(path)
	if !ok {
		return nil, ErrInvalidSpreadsheet
	}
	for {
		token, err := x.decoder.RawToken()
		if err == io.EOF {
			return nil, nil
		} else if err != nil {
			return nil, ErrInvalidSpreadsheet
		}
		if element, ok := token.(xml.StartElement); ok && element.Name.Local == "mergeCells" {
			break
		}
	}
	var out []cellRange
	for {
		element, more, err := x.start("mergeCell", "mergeCells")
		if err != nil || !more {
			return out, err
		}
		if ref, ok := attribute(element, "ref"); ok {
			area, err := dimension(ref)
			if err != nil || len(out) >= 1<<16 {
				return nil, ErrInvalidSpreadsheet
			}
			out = append(out, area)
		}
	}
}

func extractXLSX(data []byte) (*Lines, error) {
	members, err := openPackage(data, zipLimits)
	if err != nil {
		return nil, err
	}
	book := &xlsxBook{parts: map[string][]byte{}}
	for name, content := range members {
		book.parts[partName(name)] = content
	}
	directory, name, err := book.workbookPath()
	if err != nil {
		return nil, err
	}
	if err := book.readStrings(directory + "sharedStrings.xml"); err != nil {
		return nil, err
	}
	if err := book.readStyles(directory + "styles.xml"); err != nil {
		return nil, err
	}
	relationships, err := book.relationships(directory + "_rels/" + name + ".rels")
	if err != nil {
		return nil, err
	}
	sheets, err := book.readWorkbook(directory, name, relationships)
	if err != nil {
		return nil, err
	}
	return renderWorkbook(sheets, "")
}
