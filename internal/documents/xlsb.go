package documents

// XLSB workbooks: a zip package of binary records. The rules are those of
// calamine 0.40.0, which also reads stale bytes of its record buffer.

import (
	"encoding/xml"
	"io"
	"math"
	"strings"
)

// records reads the records of one part. The buffer only grows.
type records struct {
	data []byte
	buf  []byte // len and cap are equal
}

func (r *records) byte() (byte, error) {
	if len(r.data) == 0 {
		return 0, ErrInvalidSpreadsheet
	}
	b := r.data[0]
	r.data = r.data[1:]
	return b, nil
}

func (r *records) kind() (uint16, error) {
	b, err := r.byte()
	if err != nil || b&0x80 == 0 {
		return uint16(b), err
	}
	high, err := r.byte()
	return uint16(b&0x7f) + uint16(high&0x7f)<<7, err
}

func (r *records) grow(length int) {
	if len(r.buf) < length {
		buf := make([]byte, length)
		copy(buf, r.buf)
		r.buf = buf
	}
}

// fill reads the length and the content of a record into the buffer.
func (r *records) fill() (int, error) {
	b, err := r.byte()
	length := int(b & 0x7f)
	for i := 1; i < 4 && err == nil && b&0x80 != 0; i++ {
		b, err = r.byte()
		length += int(b&0x7f) << (7 * i)
	}
	if err != nil || length > len(r.data) {
		return 0, ErrInvalidSpreadsheet
	}
	r.grow(length)
	copy(r.buf, r.data[:length])
	r.data = r.data[length:]
	return length, nil
}

// until reads records up to the wanted kind. A block start in skip hides all
// records up to its end.
func (r *records) until(wanted uint16, skip map[uint16]uint16) (int, error) {
	for {
		kind, err := r.kind()
		if err != nil {
			return 0, err
		}
		length, err := r.fill()
		if err != nil || kind == wanted {
			return length, err
		}
		if end, ok := skip[kind]; ok {
			for {
				inner, err := r.kind()
				if err != nil {
					return 0, err
				}
				if _, err := r.fill(); err != nil {
					return 0, err
				}
				if inner == end {
					break
				}
			}
		}
	}
}

// wideString reads a counted UTF-16 string and gives its length in bytes.
func wideString(data []byte) (string, int, error) {
	if len(data) < 4 || uint64(len(data)-4) < 2*uint64(le.Uint32(data)) {
		return "", 0, ErrInvalidSpreadsheet
	}
	end := 4 + 2*int(le.Uint32(data))
	return utf16Text(data[4:end]), end, nil
}

type xlsbBook struct {
	parts    map[string][]byte // lower case names
	strings  []string
	formats  []int
	context  formulaContext
	date1904 bool
}

func (b *xlsbBook) part(path string) (*records, bool) {
	data, ok := b.parts[partName(path)]
	return &records{data: data}, ok
}

func (b *xlsbBook) readStrings() error {
	r, ok := b.part("xl/sharedStrings.bin")
	if !ok {
		return nil
	}
	if _, err := r.until(0x009f, nil); err != nil {
		return err
	}
	for range le.Uint32(r.buf[4:8]) {
		if _, err := r.until(0x0013, map[uint16]uint16{0x0023: 0x0024}); err != nil {
			return err
		}
		text, _, err := wideString(r.buf[1:])
		if err != nil {
			return err
		}
		b.strings = append(b.strings, text)
	}
	return nil
}

func (b *xlsbBook) readStyles() error {
	r, ok := b.part("xl/styles.bin")
	if !ok {
		return nil
	}
	custom := map[uint16]int{}
	for {
		// The content of other records is read as record kinds.
		kind, err := r.kind()
		if err != nil {
			return err
		}
		if kind == 0x0267 || kind == 0x0269 {
			if _, err := r.fill(); err != nil {
				return err
			}
			count := le.Uint32(r.buf)
			for range count {
				if kind == 0x0267 {
					if _, err := r.until(0x002c, nil); err != nil {
						return err
					}
					code := le.Uint16(r.buf)
					format, _, err := wideString(r.buf[2:])
					if err != nil {
						return err
					}
					custom[code] = customFormat(format)
					continue
				}
				if _, err := r.until(0x002f, nil); err != nil {
					return err
				}
				code := le.Uint16(r.buf[2:4])
				format := builtinFormat(int(code))
				if format == formatOther {
					format = custom[code]
				}
				b.formats = append(b.formats, format)
			}
			if kind == 0x0269 {
				return nil
			}
		}
		r.buf = nil
	}
}

func (b *xlsbBook) relationships() (map[string]string, error) {
	out := map[string]string{}
	data, ok := b.parts[partName("xl/_rels/workbook.bin.rels")]
	if !ok {
		return out, nil
	}
	x := newSheetXML(data)
	for {
		token, _, err := x.token()
		if err == io.EOF {
			return out, nil
		} else if err != nil {
			return nil, ErrInvalidSpreadsheet
		}
		if element, ok := token.(xml.StartElement); ok && element.Name == (xml.Name{Local: "Relationship"}) {
			id, hasID := attribute(element, "Id")
			target, hasTarget := attribute(element, "Target")
			if hasID && hasTarget {
				out[id] = target
			}
		}
	}
}

// externalNames gives the sheet names of the linked workbooks.
func (b *xlsbBook) externalNames(relationships map[string]string) map[string][]string {
	out := map[string][]string{}
	work := 0
	for id, target := range relationships {
		if !strings.HasPrefix(target, "externalLinks/") {
			continue
		}
		r, ok := b.part("xl/" + target)
		if work += len(r.data); !ok || work > MaxExpandedBytes {
			continue
		}
		length, err := r.until(0x0167, nil)
		if err != nil {
			continue
		}
		var names []string
		count, at := uint32(0), 4
		if len(r.buf) >= 4 {
			count = le.Uint32(r.buf)
		}
		for range count {
			if at > length {
				break
			}
			name, size, err := wideString(r.buf[at:length])
			if err != nil {
				break
			}
			names = append(names, name)
			at += size
		}
		out[id] = names
	}
	return out
}

type supportingBook struct {
	number int
	names  []string
	linked bool
}

func (b *xlsbBook) readWorkbook(relationships map[string]string) ([]sheet, error) {
	external := b.externalNames(relationships)
	r, ok := b.part("xl/workbook.bin")
	if !ok {
		return nil, ErrInvalidSpreadsheet
	}
	var sheets []sheet
	paths := map[string]string{}
	for {
		kind, err := r.kind()
		if err != nil {
			return nil, err
		}
		length, err := r.fill()
		if err != nil {
			return nil, err
		}
		if kind == 0x0090 {
			break
		}
		switch kind {
		case 0x0099:
			if length < 1 {
				return nil, ErrInvalidSpreadsheet
			}
			b.date1904 = r.buf[0]&1 != 0
		case 0x009c:
			if length < 12 {
				return nil, ErrInvalidSpreadsheet
			}
			count := le.Uint32(r.buf[8:length])
			if count == 0xffff_ffff {
				break
			}
			end := 12 + 2*int(count)
			if length < end || len(sheets) >= MaxMembers {
				return nil, ErrInvalidSpreadsheet
			}
			target, ok := relationships[utf16Text(r.buf[12:end])]
			if !ok {
				return nil, ErrInvalidSpreadsheet
			}
			path := "xl/" + target
			s := sheet{}
			switch le.Uint32(r.buf) {
			case 0:
				s.visibility = "visible"
			case 1:
				s.visibility = "hidden"
			case 2:
				s.visibility = "veryHidden"
			default:
				return nil, ErrInvalidSpreadsheet
			}
			switch strings.Split(path, "/")[1] {
			case "worksheets":
				s.kind = worksheet
			case "chartsheets":
				s.kind = "ChartSheet"
			case "dialogsheets":
				s.kind = "DialogSheet"
			case "macrosheets":
				s.kind = "MacroSheet"
			default:
				return nil, ErrInvalidSpreadsheet
			}
			if s.name, _, err = wideString(r.buf[end:length]); err != nil {
				return nil, err
			}
			if _, ok := paths[s.name]; !ok {
				paths[s.name] = path
			}
			sheets = append(sheets, s)
		}
		r.buf = nil
	}
	var books []*supportingBook // nil is this workbook
	externalBooks, work := 0, 0
	for {
		kind, err := r.kind()
		if err != nil {
			return nil, err
		}
		// The length of the closing record is not read.
		length := 0
		switch kind {
		case 0x009d, 0x0225, 0x018d, 0x0180, 0x009a, 0x0252, 0x0229, 0x009b, 0x0084:
		default:
			if length, err = r.fill(); err != nil {
				return nil, err
			}
		}
		switch kind {
		case 0x0163:
			var names []string
			if id, _, err := wideString(r.buf[:length]); err == nil {
				names = external[id]
				delete(external, id)
			}
			externalBooks++
			books = append(books, &supportingBook{externalBooks, names, true})
		case 0x0165, 0x0166:
			books = append(books, nil)
		case 0x029b:
			books = append(books, &supportingBook{linked: true})
		case 0x016a:
			count := int(le.Uint32(r.buf[:4]))
			rest := r.buf[4:]
			if work += len(rest); work > MaxExpandedBytes {
				return nil, ErrExpansionBudget
			}
			b.context.sheets = nil
			for i := 0; i < count && len(rest) > 0; i++ {
				xti := rest[:min(12, len(rest)):min(12, len(rest))]
				rest = rest[len(xti):]
				index := le.Uint32(xti[:4])
				var book *supportingBook
				if uint64(index) < uint64(len(books)) {
					book = books[index]
				}
				p := int(int32(le.Uint32(xti[4:8])))
				name := "#Unknown"
				switch {
				case p == -2:
					name = "#ThisWorkbook"
				case p == -1:
					name = "#InvalidWorkSheet"
				case book != nil:
					if p >= 0 && p < len(book.names) {
						name = quoteExternalSheet(book.number, book.names[p])
					}
				case p >= 0 && p < len(sheets):
					name = quoteSheet(sheets[p].name)
				}
				if work += len(name); work > MaxExpandedBytes {
					return nil, ErrExpansionBudget
				}
				b.context.sheets = append(b.context.sheets, name)
			}
		case 0x0027:
			record := r.buf[:length]
			if len(record) < 9 {
				return nil, ErrInvalidSpreadsheet
			}
			name, size, err := wideString(record[9:])
			if err != nil {
				return nil, err
			}
			start := 13 + size
			if len(record) < start || uint64(len(record)-start) < uint64(le.Uint32(record[9+size:])) {
				return nil, ErrInvalidSpreadsheet
			}
			text, err := b.context.formula(record[start:start+int(le.Uint32(record[9+size:]))], position{})
			if err != nil {
				return nil, err
			}
			// Formulas refer to the name, not to its definition.
			if work += len(name) + len(text); work > MaxExpandedBytes {
				return nil, ErrExpansionBudget
			}
			b.context.names = append(b.context.names, name)
		case 0x009d, 0x0225, 0x018d, 0x0180, 0x009a, 0x0252, 0x0229, 0x009b, 0x0084:
			read := 0
			for i := range sheets {
				path := paths[sheets[i].name]
				sheets[i].read = func() (map[position]cell, []cellRange, error) {
					// Repeated parts must not repeat the work without a limit.
					if read += len(b.parts[partName(path)]); read > MaxExpandedBytes {
						return nil, nil, ErrExpansionBudget
					}
					return b.sheet(path)
				}
			}
			return sheets, nil
		}
	}
}

// cellReader opens a worksheet and reads up to its cell data.
func (b *xlsbBook) cellReader(path string) (*records, error) {
	r, ok := b.part(path)
	if !ok {
		return nil, ErrInvalidSpreadsheet
	}
	length, err := r.until(0x0094, nil)
	if err != nil || length < 16 {
		return nil, ErrInvalidSpreadsheet
	}
	_, err = r.until(0x0091, map[uint16]uint16{0x0085: 0x0086, 0x0025: 0x0026, 0x0186: 0x0187})
	return r, err
}

func (b *xlsbBook) number(v float64, r *records) cellValue {
	style := int(le.Uint32(r.buf[4:8]) & 0xffffff)
	format := formatOther
	if style < len(b.formats) {
		format = b.formats[style]
	}
	return numberValue(v, format, b.date1904)
}

func (b *xlsbBook) values(path string, cells map[position]cell) error {
	r, err := b.cellReader(path)
	if err != nil {
		return err
	}
	row, column, seen := uint32(0), uint32(0), false
	size := 0
	for {
		kind, err := r.kind()
		if err != nil {
			return err
		}
		length, err := r.fill()
		if err != nil {
			return err
		}
		if kind >= 0x000c && kind <= 0x0012 {
			// A short record has the column after the previous one.
			next := uint32(0)
			if seen {
				next = min(column, math.MaxUint32-1) + 1
			}
			r.grow(length + 4)
			copy(r.buf[4:], r.buf[:length])
			le.PutUint32(r.buf, next)
			length += 4
			kind -= 0x000b
		}
		if kind >= 0x0001 && kind <= 0x000b && length >= 4 {
			column, seen = le.Uint32(r.buf), true
		}
		minimum := map[uint16]int{0: 4, 2: 12, 7: 12, 3: 9, 4: 9, 10: 9, 11: 9, 5: 16, 9: 16, 6: 8, 8: 8}
		if length < minimum[kind] {
			return ErrInvalidSpreadsheet
		}
		var value cellValue
		switch kind {
		case 0x0002:
			hundredths, integer := r.buf[8]&1 != 0, r.buf[8]&2 != 0
			r.buf[8] &= 0xfc
			if integer {
				v := int64(int32(le.Uint32(r.buf[8:12])) >> 2)
				if hundredths {
					value = b.number(float64(v)/100, r)
				} else if value = b.number(float64(v), r); value.kind == cellFloat {
					value = cellValue{kind: cellInt, integer: v}
				}
			} else {
				v := math.Float64frombits(uint64(le.Uint32(r.buf[8:12])) << 32)
				if hundredths {
					v /= 100
				}
				value = b.number(v, r)
			}
		case 0x0003, 0x000b:
			text, ok := cellErrorText(r.buf[8])
			if !ok {
				return ErrInvalidSpreadsheet
			}
			value = cellValue{kind: cellError, text: text}
		case 0x0004, 0x000a:
			value = cellValue{kind: cellBool, flag: r.buf[8] != 0}
		case 0x0005, 0x0009:
			value = b.number(math.Float64frombits(le.Uint64(r.buf[8:16])), r)
		case 0x0006, 0x0008:
			text, _, err := wideString(r.buf[8:length])
			if err != nil {
				return err
			}
			value = cellValue{kind: cellString, text: text}
		case 0x0007:
			index := le.Uint32(r.buf[8:12])
			if uint64(index) >= uint64(len(b.strings)) {
				return ErrInvalidSpreadsheet
			}
			value = cellValue{kind: cellString, text: b.strings[index]}
		case 0x0000:
			row, seen = le.Uint32(r.buf), false
			if row > 0x0010_0000 {
				return nil
			}
			continue
		case 0x0092:
			return nil
		default:
			continue
		}
		if size += len(value.text); size > MaxExpandedBytes {
			return ErrOutputBudget
		}
		at := position{row, le.Uint32(r.buf)}
		c := cells[at]
		c.value = value
		cells[at] = c
	}
}

// formulaBytes gives the tokens at an offset of a formula record.
func formulaBytes(record []byte, offset int) ([]byte, error) {
	if offset > len(record)-4 || uint64(len(record)-offset-4) < uint64(le.Uint32(record[offset:])) {
		return nil, ErrInvalidSpreadsheet
	}
	return record[offset+4 : offset+4+int(le.Uint32(record[offset:]))], nil
}

// formulas reads the formula of each cell. A shared formula stays empty.
func (b *xlsbBook) formulas(path string, cells map[position]cell) error {
	r, err := b.cellReader(path)
	if err != nil {
		return err
	}
	row, size := uint32(0), 0
	for {
		kind, err := r.kind()
		if err != nil {
			return err
		}
		length, err := r.fill()
		if err != nil {
			return err
		}
		record := r.buf[:length:length]
		var offset int
		switch kind {
		case 0x0008:
			if length < 12 {
				return ErrInvalidSpreadsheet
			}
			offset = 14 + 2*int(le.Uint32(record[8:]))
		case 0x0009:
			offset = 18
		case 0x000a, 0x000b:
			offset = 11
		case 0x0000:
			if length < 4 {
				return ErrInvalidSpreadsheet
			}
			if row = le.Uint32(r.buf); row > 0x0010_0000 {
				return nil
			}
			continue
		case 0x0092:
			return nil
		default:
			continue
		}
		tokens, err := formulaBytes(record, offset)
		if err != nil {
			return err
		}
		at := position{row, le.Uint32(r.buf)}
		text := ""
		if len(tokens) < 5 || tokens[0] != 0x01 {
			if text, err = b.context.formula(tokens, at); err != nil {
				return err
			}
		}
		if size += len(text); size > MaxExpandedBytes {
			return ErrOutputBudget
		}
		c := cells[at]
		c.formula, c.hasFormula = text, true
		cells[at] = c
	}
}

func (b *xlsbBook) merges(path string) ([]cellRange, error) {
	r, ok := b.part(path)
	if !ok {
		return nil, ErrInvalidSpreadsheet
	}
	var out []cellRange
	for {
		kind, err := r.kind()
		if err != nil {
			return nil, err
		}
		length, err := r.fill()
		if err != nil {
			return nil, err
		}
		switch kind {
		case 0x00b0:
			if length < 16 || len(out) >= 1<<16 {
				return nil, ErrInvalidSpreadsheet
			}
			out = append(out, cellRange{
				position{le.Uint32(r.buf), le.Uint32(r.buf[8:])},
				position{le.Uint32(r.buf[4:]), le.Uint32(r.buf[12:])},
			})
		case 0x00b2, 0x0082:
			return out, nil
		}
	}
}

func (b *xlsbBook) sheet(path string) (map[position]cell, []cellRange, error) {
	cells := map[position]cell{}
	if err := b.values(path, cells); err != nil {
		return nil, nil, err
	}
	if err := b.formulas(path, cells); err != nil {
		return nil, nil, err
	}
	merges, err := b.merges(path)
	return cells, merges, err
}

func extractXLSB(data []byte) (*Lines, error) {
	members, err := openPackage(data, zipLimits)
	if err != nil {
		return nil, err
	}
	book := &xlsbBook{parts: map[string][]byte{}}
	for name, content := range members {
		book.parts[partName(name)] = content
	}
	if err := book.readStrings(); err != nil {
		return nil, err
	}
	if err := book.readStyles(); err != nil {
		return nil, err
	}
	relationships, err := book.relationships()
	if err != nil {
		return nil, err
	}
	sheets, err := book.readWorkbook(relationships)
	if err != nil {
		return nil, err
	}
	return renderWorkbook(sheets, "")
}
