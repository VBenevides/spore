package documents

// XLS workbooks: binary records in a compound file. The rules are those of
// calamine 0.40.0. A short record can panic, which fails the worker as the
// Rust release did. All record slices end at their length for this reason.

import (
	"math"
	"slices"
	"strconv"
	"strings"
)

// Record versions before BIFF8 have narrower fields.
const (
	biff5 = iota
	biff8
)

// xlsDense is the largest total of the rectangles of all sheets.
const xlsDense = 100_000_000

type xlsRecord struct {
	kind      uint16
	data      []byte
	continued [][]byte
}

// next moves to the next continuation part.
func (r *xlsRecord) next() bool {
	if len(r.continued) == 0 {
		return false
	}
	r.data, r.continued = r.continued[0], r.continued[1:]
	return true
}

// nextRecord reads one record and its continuations. ok is false at the end.
func nextRecord(stream *[]byte) (r xlsRecord, ok bool, err error) {
	take := func() ([]byte, error) {
		s := *stream
		end := 4 + int(le.Uint16(s[2:]))
		if len(s) < end {
			return nil, ErrInvalidSpreadsheet
		}
		*stream = s[end:]
		return s[4:end:end], nil
	}
	if len(*stream) < 4 {
		if len(*stream) == 0 {
			return r, false, nil
		}
		return r, false, ErrInvalidSpreadsheet
	}
	r.kind = le.Uint16(*stream)
	if r.data, err = take(); err != nil {
		return r, false, err
	}
	for len(*stream) > 4 && le.Uint16(*stream) == 0x003c {
		part, err := take()
		if err != nil {
			return r, false, err
		}
		r.continued = append(r.continued, part)
	}
	return r, true, nil
}

type xlsBook struct {
	page     codePage
	biff     int
	date1904 bool
	formats  []int
	strings  []string
	sheets   []string // quoted names for formulas
	names    []string
	xtis     []int16 // first sheet of each external reference
}

func (b *xlsBook) number(v float64, format int) cellValue {
	kind := formatOther
	if format < len(b.formats) {
		kind = b.formats[format]
	}
	return numberValue(v, kind, b.date1904)
}

// shortString reads a string with a one byte length.
func (b *xlsBook) shortString(data []byte) (string, error) {
	if len(data) == 0 || len(data) < 2 && b.biff == biff8 {
		return "", ErrInvalidSpreadsheet
	}
	count := int(data[0])
	data = data[1:]
	var wide *bool
	if b.biff == biff8 {
		flag := data[0]&1 != 0
		wide, data = &flag, data[1:]
	}
	var out strings.Builder
	b.page.read(&out, data, count, wide)
	return out.String(), nil
}

// longString reads a string with a two byte length.
func (b *xlsBook) longString(data []byte) (string, error) {
	start := 2
	if b.biff == biff8 {
		start = 3
	}
	if len(data) < start {
		if len(data) == 2 && le.Uint16(data) == 0 {
			return "", nil
		}
		return "", ErrInvalidSpreadsheet
	}
	var wide *bool
	if b.biff == biff8 {
		flag := data[2]&1 != 0
		wide = &flag
	}
	var out strings.Builder
	b.page.read(&out, data[start:], int(le.Uint16(data)), wide)
	return out.String(), nil
}

// countedString reads a flag byte and then count characters.
func (b *xlsBook) countedString(data []byte, count int) (string, int, bool) {
	if len(data) == 0 {
		return "", 1, false
	}
	wide := data[0]&1 != 0
	used := 1 + count
	if wide {
		used += count
	}
	if len(data) < used {
		return "", used, false
	}
	var out strings.Builder
	b.page.read(&out, data[1:used], count, &wide)
	return out.String(), used, true
}

// richString reads one shared string, which can cross records.
func (b *xlsBook) richString(r *xlsRecord) (string, error) {
	if len(r.data) == 0 {
		return "", nil
	}
	if len(r.data) < 3 {
		return "", ErrInvalidSpreadsheet
	}
	count, flags := int(le.Uint16(r.data)), r.data[2]
	r.data = r.data[3:]
	wide := flags&1 != 0
	runs, extra := uint64(0), uint64(0)
	if flags&8 != 0 {
		runs, r.data = uint64(le.Uint16(r.data)), r.data[2:]
	}
	if flags&4 != 0 {
		extra, r.data = uint64(int64(int32(le.Uint32(r.data)))), r.data[4:]
	}
	var out strings.Builder
	for count > 0 {
		n, used := b.page.read(&out, r.data, count, &wide)
		r.data = r.data[used:]
		if count -= n; count > 0 {
			if !r.next() {
				return "", ErrInvalidSpreadsheet
			}
			wide, r.data = r.data[0]&1 != 0, r.data[1:]
		}
	}
	for _, length := range []uint64{4 * runs, extra} {
		for length > 0 {
			if len(r.data) == 0 && !r.next() {
				return "", ErrInvalidSpreadsheet
			}
			n := min(length, uint64(len(r.data)))
			r.data, length = r.data[n:], length-n
		}
	}
	return out.String(), nil
}

// definedName reads a name. Its definition is only checked.
func (b *xlsBook) definedName(data []byte) error {
	if len(data) < 14 {
		return ErrInvalidSpreadsheet
	}
	count, size := int(data[3]), int(le.Uint16(data[4:]))
	var name string
	used := 0
	if b.biff == biff8 {
		var ok bool
		if name, used, ok = b.countedString(data[14:], count); !ok {
			return ErrInvalidSpreadsheet
		}
	} else {
		var out strings.Builder
		_, used = b.page.read(&out, data[14:], count, nil)
		name = out.String()
	}
	start := 14 + used
	if start+size > len(data) {
		return ErrInvalidSpreadsheet
	}
	if tokens := data[start : start+size]; len(tokens) > 0 {
		old, wide := 0, 0
		switch tokens[0] {
		case 0x3a, 0x5a, 0x7a:
			old, wide = 18, 7
		case 0x3b, 0x5b, 0x7b:
			old, wide = 21, 11
		case 0x3c, 0x5c, 0x7c, 0x3d, 0x5d, 0x7d:
			old, wide = 13, 3
		}
		if b.biff == biff8 {
			old = wide
		}
		if len(tokens) < old {
			return ErrInvalidSpreadsheet
		}
	}
	b.names = append(b.names, name)
	return nil
}

func (b *xlsBook) sheetName(index uint16) string {
	if int(index) < len(b.xtis) {
		if at := int(b.xtis[index]); at >= 0 && at < len(b.sheets) {
			return b.sheets[at]
		}
	}
	return "#REF"
}

// anchored reads a reference that counts from the anchor cell.
func (b *xlsBook) anchored(data []byte, anchor position) (uint32, uint16) {
	var row, column uint32
	var flags uint16
	var rowOffset int32
	bits := 16
	if b.biff == biff5 {
		field := le.Uint16(data)
		row, column, flags, bits = uint32(field&0x3fff), uint32(data[2]), field&(rowRelative|columnRelative), 14
		rowOffset = int32(row<<18) >> 18
	} else {
		field := le.Uint16(data[2:])
		row, column, flags = uint32(le.Uint16(data)), uint32(field&0xff), field&(rowRelative|columnRelative)
		rowOffset = int32(int16(row))
	}
	if flags&rowRelative != 0 {
		row = anchor.row + uint32(rowOffset)
	}
	if flags&columnRelative != 0 {
		column = anchor.column + uint32(int32(int8(column)))
	}
	return row & (1<<bits - 1), uint16(column&0xff) | flags
}

// The error texts appear in the output, so they are the Rust debug forms.
func lengthError(kind string, expected, found int) string {
	return "Len { expected: " + strconv.Itoa(expected) + ", found: " + strconv.Itoa(found) + `, typ: "` + kind + `" }`
}

func unknownError(kind string, value byte) string {
	return `Unrecognized { typ: "` + kind + `", val: ` + strconv.Itoa(int(value)) + " }"
}

// formula writes the postfix tokens of an XLS formula as text. A formula that
// cannot be read gives a reason.
func (b *xlsBook) formula(data []byte, anchor position) (text, reason string) {
	if len(data) < 2 {
		return "", lengthError("formula", 2, len(data))
	}
	size := int(le.Uint16(data))
	if 2+size > len(data) {
		return "", lengthError("formula", 2+size, len(data))
	}
	data = data[2 : 2+size : 2+size]
	old := b.biff == biff5
	var out []byte
	var starts []int
	work := 0
	push := func() { starts = append(starts, len(out)) }
	write := func(parts ...string) {
		for _, p := range parts {
			out = append(out, p...)
		}
	}
	// need checks the operand bytes of the current token.
	need := func(kind string, n int) bool {
		if len(data) >= n {
			return true
		}
		reason = lengthError(kind, n, len(data))
		return false
	}
	// top gives the start of the last operand and counts the bytes to move.
	top := func() (int, bool) {
		if len(starts) == 0 {
			reason = "StackLen"
			return 0, false
		}
		at := starts[len(starts)-1]
		if work += len(out) - at; work > MaxExpandedBytes {
			reason = "StackLen"
			return 0, false
		}
		return at, true
	}
	pick := func(a, b int) int {
		if old {
			return a
		}
		return b
	}
	sheet := func(kind string, n int) bool {
		if !need(kind, n) {
			return false
		}
		push()
		write(b.sheetName(le.Uint16(data)), "!")
		return true
	}
	cellAt := func(row, column []byte) string { return cellName(uint32(le.Uint16(row)), le.Uint16(column)) }
	for len(data) > 0 {
		token := data[0]
		data = data[1:]
		switch token {
		case 0x3a, 0x5a, 0x7a:
			if !sheet("PtgRef3d", 6) {
				return "", reason
			}
			write(cellAt(data[2:], data[4:]))
			data = data[6:]
		case 0x3b, 0x5b, 0x7b:
			if !sheet("PtgArea3d", 10) {
				return "", reason
			}
			write(cellAt(data[2:], data[6:]), ":", cellAt(data[4:], data[8:]))
			data = data[10:]
		case 0x3c, 0x5c, 0x7c:
			if !sheet("PtgRefErr3d", 6) {
				return "", reason
			}
			write("#REF!")
			data = data[6:]
		case 0x3d, 0x5d, 0x7d:
			if !sheet("PtgAreaErr3d", 10) {
				return "", reason
			}
			write("#REF!")
			data = data[10:]
		case 0x01:
			push()
			if !need("PtgExp", 4) {
				return "", reason
			}
			data = data[4:]
		case 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f, 0x10, 0x11:
			at, ok := top()
			if !ok {
				return "", reason
			}
			starts = starts[:len(starts)-1]
			out = slices.Insert(out, at, []byte(binaryOperators[token-0x03])...)
		case 0x12, 0x13, 0x15:
			at, ok := top()
			if !ok {
				return "", reason
			}
			out = slices.Insert(out, at, map[byte]byte{0x12: '+', 0x13: '-', 0x15: '('}[token])
			if token == 0x15 {
				write(")")
			}
		case 0x14:
			write("%")
		case 0x16:
			push()
		case 0x17:
			push()
			write(`"`)
			if len(data) == 0 {
				return "", lengthError("PtgStr", 1, 0)
			}
			count := int(data[0])
			if old {
				if !need("PtgStr", 1+count) {
					return "", reason
				}
				var s strings.Builder
				b.page.read(&s, data[1:1+count], count, nil)
				write(s.String(), `"`)
				data = data[1+count:]
			} else {
				s, used, ok := b.countedString(data[1:], count)
				if !ok {
					if len(data) == 1 {
						return "", lengthError("XLUnicodeStringNoCch", 1, 0)
					}
					return "", lengthError("XLUnicodeStringNoCch", used, len(data)-1)
				}
				write(s, `"`)
				data = data[1+used:]
			}
		case 0x18:
			if !need("PtgExtended", 5) {
				return "", reason
			}
			data = data[5:]
		case 0x19:
			if !need("PtgAttr", 1) {
				return "", reason
			}
			kind := data[0]
			data = data[1:]
			switch kind {
			case 0x01, 0x02, 0x08, 0x20, 0x21:
				if !need("PtgAttr", 2) {
					return "", reason
				}
				data = data[2:]
			case 0x04:
				if !need("PtgAttrChoose", 2) {
					return "", reason
				}
				n := 2 * (int(le.Uint16(data)) + 1)
				data = data[2:]
				if !need("PtgAttrChoose", n) {
					return "", reason
				}
				data = data[n:]
			case 0x10:
				if !need("PtgAttr", 2) {
					return "", reason
				}
				data = data[2:]
				at, ok := top()
				if !ok {
					return "", reason
				}
				out = slices.Insert(out, at, []byte("SUM(")...)
				write(")")
			case 0x40, 0x41:
				if !need("PtgAttrSpace", 2) {
					return "", reason
				}
				at, ok := top()
				if !ok {
					return "", reason
				}
				space := byte(' ')
				switch data[0] {
				case 0, 2, 4, 6:
				case 1, 3, 5:
					space = '\r'
				default:
					return "", unknownError("PtgAttrSpaceType", data[0])
				}
				count := int(data[1])
				if work += count * (len(out) - at); work > MaxExpandedBytes {
					return "", "StackLen"
				}
				out = slices.Insert(out, at, []byte(strings.Repeat(string(space), count))...)
				data = data[2:]
			default:
				return "", "Etpg(" + strconv.Itoa(int(kind)) + ")"
			}
		case 0x1c:
			if !need("PtgErr", 1) {
				return "", reason
			}
			push()
			text, ok := cellErrorText(data[0])
			if !ok {
				return "", unknownError("BErr", data[0])
			}
			if data[0] == 0x2b {
				text = "#GETTING_DATA"
			}
			write(text)
			data = data[1:]
		case 0x1d:
			if !need("PtgBool", 1) {
				return "", reason
			}
			push()
			if data[0] == 0 {
				write("FALSE")
			} else {
				write("TRUE")
			}
			data = data[1:]
		case 0x1e:
			if !need("PtgInt", 2) {
				return "", reason
			}
			push()
			write(strconv.Itoa(int(le.Uint16(data))))
			data = data[2:]
		case 0x1f:
			if !need("PtgNum", 8) {
				return "", reason
			}
			push()
			write(formatNumber(math.Float64frombits(le.Uint64(data))))
			data = data[8:]
		case 0x20, 0x40, 0x60:
			if !need("PtgArray", 7) {
				return "", reason
			}
			push()
			write("{PtgArray}")
			data = data[7:]
		case 0x21, 0x22, 0x41, 0x42, 0x61, 0x62:
			index, count := 0, 0
			if token&0x1f == 0x02 {
				if !need("PtgFuncVar", 3) {
					return "", reason
				}
				count, index = int(data[0]), int(le.Uint16(data[1:]))
				data = data[3:]
			} else {
				if !need("PtgFunc", 2) {
					return "", reason
				}
				if index = int(le.Uint16(data)); index >= len(functionNames) {
					return "", "IfTab(" + strconv.Itoa(index) + ")"
				}
				data = data[2:]
				count = int(functionArguments[index])
			}
			if len(starts) < count {
				return "", "StackLen"
			}
			var arguments []int
			var operands []byte
			from := len(out)
			if count > 0 {
				arguments = slices.Clone(starts[len(starts)-count:])
				starts = starts[:len(starts)-count]
				from = arguments[0]
				if work += len(out) - from; work > MaxExpandedBytes {
					return "", "StackLen"
				}
				operands = slices.Clone(out[from:])
				arguments = append(arguments, len(out))
				out = out[:from]
			}
			push()
			if index >= len(functionNames) {
				return "", "IfTab(" + strconv.Itoa(index) + ")"
			}
			write(functionNames[index], "(")
			for i := range count {
				if i > 0 {
					write(",")
				}
				out = append(out, operands[arguments[i]-from:arguments[i+1]-from]...)
			}
			write(")")
		case 0x23, 0x43, 0x63:
			if !need("PtgName", 4) {
				return "", reason
			}
			push()
			if index := le.Uint32(data); index > 0 && uint64(index) <= uint64(len(b.names)) {
				write(b.names[index-1])
			} else {
				write("#REF!")
			}
			data = data[4:]
		case 0x2c, 0x4c, 0x6c:
			n := pick(3, 4)
			if !need("PtgRefN", n) {
				return "", reason
			}
			push()
			write(cellName(b.anchored(data, anchor)))
			data = data[n:]
		case 0x2d, 0x4d, 0x6d:
			n := pick(6, 8)
			if !need("PtgAreaN", n) {
				return "", reason
			}
			first, second := []byte{data[0], data[1], data[4], 0}, []byte{data[2], data[3], 0, 0}
			if old {
				second[2] = data[5]
			} else {
				first[3], second[2], second[3] = data[5], data[6], data[7]
			}
			push()
			write(cellName(b.anchored(first, anchor)), ":", cellName(b.anchored(second, anchor)))
			data = data[n:]
		case 0x24, 0x44, 0x64:
			n := pick(3, 4)
			if !need("PtgRef", n) {
				return "", reason
			}
			push()
			if old {
				field := le.Uint16(data)
				if field&columnRelative == 0 {
					write("$")
				}
				write(columnName(uint32(data[2])))
				if field&rowRelative == 0 {
					write("$")
				}
				write(strconv.Itoa(int(field&0x3fff) + 1))
			} else {
				write(cellAt(data, data[2:]))
			}
			data = data[n:]
		case 0x25, 0x45, 0x65:
			n := pick(6, 8)
			if !need("PtgArea", n) {
				return "", reason
			}
			push()
			if old {
				row := func(at int) string { return strconv.Itoa(int(le.Uint16(data[at:])&0x3fff) + 1) }
				write("$", columnName(uint32(data[4])), "$", row(0), ":$", columnName(uint32(data[5])), "$", row(2))
			} else {
				write(cellAt(data, data[4:]), ":", cellAt(data[2:], data[6:]))
			}
			data = data[n:]
		case 0x2a, 0x4a, 0x6a, 0x2b, 0x4b, 0x6b:
			kind, n := "PtgRefErr", pick(3, 4)
			if token&0x1f == 0x0b {
				kind, n = "PtgAreaErr", pick(6, 8)
			}
			if !need(kind, n) {
				return "", reason
			}
			push()
			write("#REF!")
			data = data[n:]
		case 0x39, 0x59:
			if !need("PtgNameX", 6) {
				return "", reason
			}
			push()
			write("[PtgNameX]")
			data = data[6:]
		default:
			return "", unknownError("ptg", token)
		}
		if len(out) > MaxExpandedBytes {
			return "", "StackLen"
		}
	}
	if len(starts) != 1 {
		return "", "InvalidFormula { stack_size: " + strconv.Itoa(len(starts)) + " }"
	}
	return string(out), ""
}

// formulaValue reads the cached result of a formula. The value of a text
// result is in the next string record.
func (b *xlsBook) formulaValue(data []byte, format int) (cellValue, error) {
	if data[6] != 0xff || data[7] != 0xff {
		return b.number(math.Float64frombits(le.Uint64(data)), format), nil
	}
	switch data[0] {
	case 0:
		return cellValue{}, nil
	case 1:
		return cellValue{kind: cellBool, flag: data[2] != 0}, nil
	case 2:
		text, ok := cellErrorText(data[2])
		if !ok {
			return cellValue{}, ErrInvalidSpreadsheet
		}
		return cellValue{kind: cellError, text: text}, nil
	case 3:
		return cellValue{kind: cellString}, nil
	}
	return cellValue{}, ErrInvalidSpreadsheet
}

// numberRecord reads the value of an RK field: a format and a short number.
func (b *xlsBook) numberRecord(data []byte) cellValue {
	format := int(le.Uint16(data))
	bits := le.Uint32(data[2:])
	hundredths, integer := bits&1 != 0, bits&2 != 0
	bits &^= 3
	if !integer {
		v := math.Float64frombits(uint64(bits) << 32)
		if hundredths {
			v /= 100
		}
		return b.number(v, format)
	}
	v := int64(int32(bits) >> 2)
	if hundredths {
		if v%100 != 0 {
			return b.number(float64(v)/100, format)
		}
		v /= 100
	}
	if value := b.number(float64(v), format); value.kind != cellFloat {
		return value
	}
	return cellValue{kind: cellInt, integer: v}
}

// bounds is the rectangle of the records of a sheet.
type bounds struct {
	area cellRange
	used bool
}

func (b *bounds) add(p position) {
	if !b.used {
		b.area, b.used = cellRange{p, p}, true
	}
	b.area.start = position{min(b.area.start.row, p.row), min(b.area.start.column, p.column)}
	b.area.end = position{max(b.area.end.row, p.row), max(b.area.end.column, p.column)}
}

func (b bounds) size() uint64 {
	if !b.used {
		return 0
	}
	return uint64(b.area.end.row-b.area.start.row+1) * uint64(b.area.end.column-b.area.start.column+1)
}

type xlsShared struct {
	area   cellRange
	tokens []byte
}

type xlsSheet struct {
	cells  map[position]cell
	merges []cellRange
	dense  uint64
}

// sheet reads the records of one sheet. total counts the text of all sheets.
func (b *xlsBook) sheet(stream []byte, total *int) (*xlsSheet, error) {
	out := &xlsSheet{cells: map[position]cell{}}
	values := map[position]cellValue{}
	formulas := map[position]string{}
	var areas [2]bounds
	var shared []xlsShared
	var pending []position
	var formulaAt position
	set := func(at position, v cellValue) {
		areas[0].add(at)
		values[at] = v
	}
	begun, depth := false, 0
	for {
		r, ok, err := nextRecord(&stream)
		if err != nil {
			return nil, err
		}
		if !ok {
			break
		}
		if depth > 0 {
			switch r.kind {
			case 0x0809:
				depth++
			case 0x000a:
				depth--
			}
			continue
		}
		if r.kind == 0x000a {
			break
		}
		data := r.data
		at := func() position { return position{uint32(le.Uint16(data)), uint32(le.Uint16(data[2:]))} }
		short := func(n int) bool { return len(data) < n }
		switch r.kind {
		case 0x0809:
			if begun {
				depth++
			}
			begun = true
		case 0x0200:
			if len(data) != 10 && len(data) != 14 && len(data) != 16 {
				return nil, ErrInvalidSpreadsheet
			}
		case 0x0203:
			if short(14) {
				return nil, ErrInvalidSpreadsheet
			}
			set(at(), b.number(math.Float64frombits(le.Uint64(data[6:])), int(le.Uint16(data[4:]))))
		case 0x0204, 0x00d6:
			if short(6) {
				return nil, ErrInvalidSpreadsheet
			}
			text, err := b.longString(data[6:])
			if err != nil {
				return nil, err
			}
			set(at(), cellValue{kind: cellString, text: text})
		case 0x0205:
			if short(8) {
				return nil, ErrInvalidSpreadsheet
			}
			switch data[7] {
			case 0:
				set(at(), cellValue{kind: cellBool, flag: data[6] != 0})
			case 1:
				text, ok := cellErrorText(data[6])
				if !ok {
					return nil, ErrInvalidSpreadsheet
				}
				set(at(), cellValue{kind: cellError, text: text})
			default:
				return nil, ErrInvalidSpreadsheet
			}
		case 0x0207:
			text, err := b.longString(data)
			if err != nil {
				return nil, err
			}
			set(formulaAt, cellValue{kind: cellString, text: text})
		case 0x027e:
			if short(10) {
				return nil, ErrInvalidSpreadsheet
			}
			set(at(), b.numberRecord(data[4:10]))
		case 0x00fd:
			if short(10) {
				return nil, ErrInvalidSpreadsheet
			}
			if i := le.Uint32(data[6:]); uint64(i) < uint64(len(b.strings)) {
				set(at(), cellValue{kind: cellString, text: b.strings[i]})
			}
		case 0x00bd:
			if short(6) {
				return nil, ErrInvalidSpreadsheet
			}
			first, last := le.Uint16(data[2:]), le.Uint16(data[len(data)-2:])
			if len(data) != 6+6*int(last-first+1) {
				return nil, ErrInvalidSpreadsheet
			}
			for i := range (len(data) - 6) / 6 {
				set(position{uint32(le.Uint16(data)), uint32(first) + uint32(i)}, b.numberRecord(data[4+6*i:10+6*i]))
			}
		case 0x00e5:
			for i := range int(le.Uint16(data)) {
				m := data[2+8*i:]
				field := func(at int) uint32 { return uint32(le.Uint16(m[at:])) }
				out.merges = append(out.merges, cellRange{
					position{field(0), field(4)}, position{field(2), field(6)}})
				if len(out.merges) > MaxExpandedBytes/64 {
					return nil, ErrOutputBudget
				}
			}
		case 0x0006:
			if short(20) {
				return nil, ErrInvalidSpreadsheet
			}
			formulaAt = at()
			value, err := b.formulaValue(data[6:14], int(le.Uint16(data[4:])))
			if err != nil {
				return nil, err
			}
			if value.kind != cellEmpty {
				set(formulaAt, value)
			}
			tokens := data[20:]
			text := ""
			if len(tokens) >= 3 && le.Uint16(tokens) > 0 && len(tokens) >= 2+int(le.Uint16(tokens)) && tokens[2] == 0x01 {
				pending = append(pending, formulaAt)
			} else {
				reason := ""
				if text, reason = b.formula(tokens, formulaAt); reason != "" {
					text = "Unrecognised formula for cell (" + strconv.Itoa(int(formulaAt.row)) + ", " +
						strconv.Itoa(int(formulaAt.column)) + "): " + reason
				}
			}
			if *total += len(text); *total > MaxExpandedBytes {
				return nil, ErrOutputBudget
			}
			areas[1].add(formulaAt)
			formulas[formulaAt] = text
		case 0x04bc, 0x0221:
			offset := 8
			if r.kind == 0x0221 {
				offset = 12
			}
			if len(data) >= 6 && len(data) > offset {
				shared = append(shared, xlsShared{cellRange{
					position{uint32(le.Uint16(data)), uint32(data[4])},
					position{uint32(le.Uint16(data[2:])), uint32(data[5])},
				}, data[offset:]})
			}
		}
	}
	// A cell uses the last range that contains it, by first row in its column.
	columns := map[uint32][]xlsShared{}
	var wide []xlsShared
	for _, s := range shared {
		if s.area.end.column >= s.area.start.column && s.area.end.column-s.area.start.column >= 64 {
			wide = append(wide, s)
			continue
		}
		for column := s.area.start.column; column <= s.area.end.column; column++ {
			columns[column] = append(columns[column], s)
		}
	}
	for _, spans := range columns {
		slices.SortStableFunc(spans, func(a, b xlsShared) int {
			if a.area.start.row != b.area.start.row {
				return int(a.area.start.row) - int(b.area.start.row)
			}
			return int(a.area.end.row) - int(b.area.end.row)
		})
	}
	work := 0
	for _, at := range pending {
		var found []byte
		spans := columns[at.column]
		i, _ := slices.BinarySearchFunc(spans, at.row, func(s xlsShared, row uint32) int {
			if s.area.start.row <= row {
				return -1
			}
			return 1
		})
		if i > 0 && at.row <= spans[i-1].area.end.row {
			found = spans[i-1].tokens
		} else {
			for _, s := range slices.Backward(wide) {
				if work++; work > MaxExpandedBytes {
					return nil, ErrOutputBudget
				}
				if s.area.contains(at) {
					found = s.tokens
					break
				}
			}
		}
		if found == nil {
			continue
		}
		if work += len(found); work > MaxExpandedBytes {
			return nil, ErrOutputBudget
		}
		if text, reason := b.formula(found, at); reason == "" {
			if *total += len(text); *total > MaxExpandedBytes {
				return nil, ErrOutputBudget
			}
			formulas[at] = text
		}
	}
	out.dense = areas[0].size() + areas[1].size()
	for at, v := range values {
		out.cells[at] = cell{value: v}
	}
	for at, text := range formulas {
		if text != "" {
			c := out.cells[at]
			c.formula, c.hasFormula = text, true
			out.cells[at] = c
		}
	}
	return out, nil
}

// workbook reads the global records and then every sheet.
func (b *xlsBook) workbook(stream []byte) ([]sheet, error) {
	formats := map[uint16]int{}
	var xfs []uint16
	var sheets []sheet
	var offsets []uint32
	rest := stream
	text := 0
globals:
	for {
		r, ok, err := nextRecord(&rest)
		if err != nil {
			return nil, err
		}
		if !ok {
			break
		}
		data := r.data
		short := func(n int) bool { return len(data) < n }
		switch r.kind {
		case 0x002f:
			if short(2) || le.Uint16(data) != 0 {
				return nil, ErrInvalidSpreadsheet
			}
		case 0x0042:
			if short(2) {
				return nil, ErrInvalidSpreadsheet
			}
			page, ok := codePages[le.Uint16(data)]
			if !ok {
				return nil, ErrInvalidSpreadsheet
			}
			page.failed = b.page.failed
			b.page = page
		case 0x0022:
			if short(2) {
				return nil, ErrInvalidSpreadsheet
			}
			b.date1904 = b.date1904 || le.Uint16(data) == 1
		case 0x041e:
			if !short(2) {
				if format, err := b.longString(data[2:]); err == nil {
					formats[le.Uint16(data)] = customFormat(format)
				}
			}
		case 0x00e0:
			if short(4) {
				return nil, ErrInvalidSpreadsheet
			}
			xfs = append(xfs, le.Uint16(data[2:]))
		case 0x0085:
			if short(6) {
				return nil, ErrInvalidSpreadsheet
			}
			s := sheet{}
			switch data[4] & 0x3f {
			case 0:
				s.visibility = "visible"
			case 1:
				s.visibility = "hidden"
			case 2:
				s.visibility = "veryHidden"
			default:
				return nil, ErrInvalidSpreadsheet
			}
			switch data[5] {
			case 0:
				s.kind = worksheet
			case 1:
				s.kind = "MacroSheet"
			case 2:
				s.kind = "ChartSheet"
			case 6:
				s.kind = "Vba"
			default:
				return nil, ErrInvalidSpreadsheet
			}
			name, err := b.shortString(data[6:])
			if err != nil {
				return nil, err
			}
			s.name = strings.ReplaceAll(name, "\x00", "")
			if len(sheets) >= MaxMembers {
				return nil, ErrInvalidSpreadsheet
			}
			sheets = append(sheets, s)
			offsets = append(offsets, le.Uint32(data))
		case 0x0809:
			if short(2) {
				return nil, ErrInvalidSpreadsheet
			}
			switch version := le.Uint16(data); {
			case version == 0x0002, version == 0x0007, version == 0x0200, version == 0x0300, version == 0x0400,
				version == 0x0500, version == 0 && len(data) >= 4 && le.Uint16(data[2:]) == 0x1000:
				b.biff = biff5
			default:
				b.biff = biff8
			}
		case 0x0018:
			if err := b.definedName(data); err != nil {
				return nil, err
			}
			if text += len(b.names[len(b.names)-1]); text > MaxExpandedBytes {
				return nil, ErrExpansionBudget
			}
		case 0x0017:
			if short(2) {
				return nil, ErrInvalidSpreadsheet
			}
			if b.biff == biff8 {
				count := int(le.Uint16(data))
				for i := 0; i < count && 8+6*i <= len(data); i++ {
					b.xtis = append(b.xtis, int16(le.Uint16(data[4+6*i:])))
				}
				if len(b.xtis) > MaxInputBytes/6 {
					return nil, ErrExpansionBudget
				}
			}
		case 0x00fc:
			if short(8) {
				return nil, ErrInvalidSpreadsheet
			}
			r.data = r.data[8:]
			b.strings = nil
			for size := 0; len(r.data) > 0 || r.next(); {
				s, err := b.richString(&r)
				if err != nil {
					return nil, err
				}
				if size += len(s); size > MaxExpandedBytes {
					return nil, ErrExpansionBudget
				}
				b.strings = append(b.strings, s)
			}
		case 0x000a:
			break globals
		}
	}
	if b.biff == biff5 && len(b.xtis) == 0 {
		for i := range sheets {
			b.xtis = append(b.xtis, int16(i))
		}
	}
	for _, id := range xfs {
		format, ok := formats[id]
		if !ok {
			format = builtinFormat(int(id))
		}
		b.formats = append(b.formats, format)
	}
	for _, s := range sheets {
		b.sheets = append(b.sheets, quoteSheet(s.name))
	}
	// The last sheet of a repeated name is shown.
	read := map[string]*xlsSheet{}
	dense, total, work := uint64(0), 0, 0
	for i, s := range sheets {
		if uint64(offsets[i]) > uint64(len(stream)) {
			return nil, ErrInvalidSpreadsheet
		}
		// Sheets can share records, so the work has a limit.
		if work += len(stream) - int(offsets[i]); work > 8*MaxExpandedBytes {
			return nil, ErrExpansionBudget
		}
		got, err := b.sheet(stream[offsets[i]:], &total)
		if err != nil {
			return nil, err
		}
		if dense += got.dense; dense > xlsDense {
			return nil, ErrInvalidSpreadsheet
		}
		read[s.name] = got
	}
	for i := range sheets {
		got := read[sheets[i].name]
		sheets[i].read = func() (map[position]cell, []cellRange, error) { return got.cells, got.merges, nil }
	}
	return sheets, nil
}

func extractXLS(data []byte) (*Lines, error) {
	file, err := openCompound(data)
	if err != nil {
		return nil, ErrInvalidSpreadsheet
	}
	name := "Workbook"
	if !file.has(name) {
		name = "Book"
	}
	stream, err := file.stream(name)
	if err != nil {
		return nil, ErrInvalidSpreadsheet
	}
	book := &xlsBook{page: codePages[1200], biff: biff8}
	sheets, err := book.workbook(stream[:len(stream):len(stream)])
	if err == nil && book.page.failed {
		err = ErrInvalidSpreadsheet
	}
	if err != nil {
		return nil, err
	}
	return renderWorkbook(sheets, "")
}
