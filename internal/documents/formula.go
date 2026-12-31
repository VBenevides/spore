package documents

// The binary formulas of XLSB and XLS workbooks, as calamine 0.40.0 writes
// them as text.

import (
	"encoding/binary"
	"math"
	"slices"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf16"
)

const (
	rowRelative    = 0x8000
	columnRelative = 0x4000
	columnMask     = 0x3fff
)

var le = binary.LittleEndian

func utf16Text(data []byte) string {
	units := make([]uint16, len(data)/2)
	for i := range units {
		units[i] = le.Uint16(data[2*i:])
	}
	return string(utf16.Decode(units))
}

func cellErrorText(code byte) (string, bool) {
	text, ok := map[byte]string{0x00: "#NULL!", 0x07: "#DIV/0!", 0x0f: "#VALUE!", 0x17: "#REF!",
		0x1d: "#NAME?", 0x24: "#NUM!", 0x2a: "#N/A", 0x2b: "#DATA!"}[code]
	return text, ok
}

func columnName(column uint32) string {
	return strings.TrimRight(coordinate(position{0, column}), "1")
}

func cellName(row uint32, column uint16) string {
	out := ""
	if column&columnRelative == 0 {
		out = "$"
	}
	out += columnName(uint32(column & columnMask))
	if column&rowRelative == 0 {
		out += "$"
	}
	return out + strconv.FormatUint(uint64(row+1), 10)
}

func isEmoji(r rune) bool {
	return slices.ContainsFunc(emojiRanges[:], func(pair [2]rune) bool { return r >= pair[0] && r <= pair[1] })
}

// sheetNeedsQuotes follows the rules of the application for sheet names.
func sheetNeedsQuotes(name string) bool {
	if name == "" || strings.ContainsFunc(name, func(r rune) bool {
		return !unicode.IsLetter(r) && !unicode.IsNumber(r) && !unicode.Is(unicode.Other_Alphabetic, r) &&
			r != '_' && r != '.' && !isEmoji(r)
	}) {
		return true
	}
	if first := []rune(name)[0]; isDigit(name[0]) || first == '.' || isEmoji(first) {
		return true
	}
	upper := func(s string) string {
		return strings.Map(func(r rune) rune {
			if r >= 'a' && r <= 'z' {
				return r - 32
			}
			return r
		}, s)
	}
	at := strings.IndexFunc(name, func(r rune) bool { return r >= '0' && r <= '9' })
	if at < 0 {
		u := upper(name)
		return u == "TRUE" || u == "FALSE" || u == "R" || u == "C" || u == "RC"
	}
	letters, number := upper(name[:at]), name[at:]
	if strings.ContainsFunc(letters, func(r rune) bool { return r < 'A' || r > 'Z' }) {
		return false
	}
	digits := 0
	for digits < len(number) && isDigit(number[digits]) {
		digits++
	}
	value, err := strconv.ParseUint(number[:digits], 10, 64)
	if err != nil {
		value = 0
	}
	if len(letters) <= 3 && digits == len(number) {
		column := 0
		for _, b := range []byte(letters) {
			column = column*26 + int(b-'A') + 1
		}
		if value >= 1 && value <= 1_048_576 && column <= 16384 {
			return true
		}
	}
	switch letters {
	case "R":
		return value >= 1 && value <= 1_048_576
	case "C", "RC":
		return value >= 1 && value <= 16384
	}
	return false
}

func quoteSheet(name string) string {
	if sheetNeedsQuotes(name) {
		return "'" + strings.ReplaceAll(name, "'", "''") + "'"
	}
	return name
}

func quoteExternalSheet(book int, name string) string {
	prefix := "[" + strconv.Itoa(book) + "]"
	if sheetNeedsQuotes(name) {
		return "'" + prefix + strings.ReplaceAll(name, "'", "''") + "'"
	}
	return prefix + name
}

// relativeReference reads a reference that counts from the anchor cell.
func relativeReference(data []byte, anchor position) (uint32, uint16) {
	row, field := le.Uint32(data), le.Uint16(data[4:])
	flags := field & (rowRelative | columnRelative)
	if flags&rowRelative != 0 {
		row += anchor.row
	}
	column := uint32(field & columnMask)
	if flags&columnRelative != 0 {
		column = anchor.column + uint32(int32(int16(field<<2)>>2))
	}
	return row & 0xfffff, uint16(column)&columnMask | flags
}

var binaryOperators = [...]string{"+", "-", "*", "/", "^", "&", "<", "<=", "=", ">=", ">", "<>", " ", ",", ":"}

type formulaContext struct {
	sheets []string // names by external sheet index
	names  []string // defined names
}

// formula writes the postfix tokens of an XLSB formula as text. The starts
// stack holds the position of each operand in the text.
func (f *formulaContext) formula(data []byte, anchor position) (string, error) {
	if len(data) == 0 {
		return "", nil
	}
	var out []byte
	var starts []int
	size := 0 // bytes copied, to limit repeated work
	push := func() { starts = append(starts, len(out)) }
	write := func(parts ...string) {
		for _, p := range parts {
			out = append(out, p...)
		}
	}
	short := false
	// take gives the next operand bytes of a token.
	take := func(n int) []byte {
		if short || n > len(data) {
			short, data = true, nil
			return make([]byte, max(n, 0))
		}
		operand := data[:n]
		data = data[n:]
		return operand
	}
	sheet := func(index uint16) bool {
		if int(index) >= len(f.sheets) {
			return false
		}
		write(f.sheets[index], "!")
		return true
	}
	for len(data) > 0 {
		token := data[0]
		data = data[1:]
		switch {
		case token >= 0x03 && token <= 0x11:
			if len(starts) == 0 {
				return "", ErrInvalidSpreadsheet
			}
			at := starts[len(starts)-1]
			starts = starts[:len(starts)-1]
			if size += len(out) - at; size > MaxExpandedBytes {
				return "", ErrExpansionBudget
			}
			out = slices.Insert(out, at, []byte(binaryOperators[token-0x03])...)
		case token == 0x12, token == 0x13, token == 0x15:
			if len(starts) == 0 {
				return "", ErrInvalidSpreadsheet
			}
			at := starts[len(starts)-1]
			if size += len(out) - at; size > MaxExpandedBytes {
				return "", ErrExpansionBudget
			}
			out = slices.Insert(out, at, map[byte]byte{0x12: '+', 0x13: '-', 0x15: '('}[token])
			if token == 0x15 {
				write(")")
			}
		case token == 0x14:
			write("%")
		case token == 0x16:
			push()
		case token == 0x01:
			push()
			take(4)
		case token == 0x17:
			push()
			count := int(le.Uint16(take(2)))
			write(`"`, utf16Text(take(2*count)), `"`)
		case token == 0x18:
			push()
			switch take(1)[0] {
			case 0x19:
				take(12)
			case 0x1d:
				take(4)
			default:
				return "", ErrInvalidSpreadsheet
			}
		case token == 0x19:
			switch take(1)[0] {
			case 0x01, 0x02, 0x08, 0x20, 0x21, 0x40, 0x41, 0x80:
				take(2)
			case 0x04:
				take(10)
			case 0x10:
				take(2)
				if len(starts) == 0 {
					return "", ErrInvalidSpreadsheet
				}
				at := starts[len(starts)-1]
				if size += len(out) - at; size > MaxExpandedBytes {
					return "", ErrExpansionBudget
				}
				out = slices.Insert(out, at, []byte("SUM(")...)
				write(")")
			default:
				return "", ErrInvalidSpreadsheet
			}
		case token == 0x1c:
			push()
			code := take(1)[0]
			text, ok := cellErrorText(code)
			if code == 0x2b {
				text = "#GETTING_DATA"
			}
			if !ok {
				return "", ErrInvalidSpreadsheet
			}
			write(text)
		case token == 0x1d:
			push()
			if take(1)[0] == 0 {
				write("FALSE")
			} else {
				write("TRUE")
			}
		case token == 0x1e:
			push()
			write(strconv.Itoa(int(le.Uint16(take(2)))))
		case token == 0x1f:
			push()
			write(formatNumber(math.Float64frombits(le.Uint64(take(8)))))
		case token < 0x20 || token > 0x7f:
			return "", ErrInvalidSpreadsheet
		default:
			// Each operand token has three classes.
			switch (token-0x20)%0x20 + 0x20 {
			case 0x20:
				push()
				take(14)
			case 0x21, 0x22:
				index, count := 0, 0
				if (token-0x20)%0x20 == 2 {
					operand := take(3)
					count, index = int(operand[0]), int(le.Uint16(operand[1:]))
					if index >= len(functionNames) {
						return "", ErrInvalidSpreadsheet
					}
				} else {
					index = int(le.Uint16(take(2)))
					if index >= len(functionNames) {
						return "", ErrInvalidSpreadsheet
					}
					count = int(functionArguments[index])
				}
				if short || len(starts) < count {
					return "", ErrInvalidSpreadsheet
				}
				if count == 0 {
					push()
					write(functionNames[index], "()")
					break
				}
				arguments := slices.Clone(starts[len(starts)-count:])
				starts = starts[:len(starts)-count]
				from := arguments[0]
				if size += len(out) - from; size > MaxExpandedBytes {
					return "", ErrExpansionBudget
				}
				text := slices.Clone(out[from:])
				arguments = append(arguments, len(out))
				out = out[:from]
				push()
				write(functionNames[index], "(")
				for i := range count {
					if i > 0 {
						write(",")
					}
					out = append(out, text[arguments[i]-from:arguments[i+1]-from]...)
				}
				write(")")
			case 0x23:
				index := le.Uint32(take(4))
				push()
				if index > 0 && int(index) <= len(f.names) {
					write(f.names[index-1])
				}
			case 0x24:
				push()
				operand := take(6)
				write(cellName(le.Uint32(operand), le.Uint16(operand[4:])))
			case 0x25:
				push()
				operand := take(12)
				write(cellName(le.Uint32(operand), le.Uint16(operand[8:])), ":",
					cellName(le.Uint32(operand[4:]), le.Uint16(operand[10:])))
			case 0x26, 0x27, 0x28, 0x29:
				if (token-0x20)%0x20 != 9 {
					take(4)
				}
				count := int(le.Uint16(take(2)))
				inner := take(count)
				if short {
					return "", ErrInvalidSpreadsheet
				}
				text, err := f.formula(inner, anchor)
				if err != nil {
					return "", err
				}
				push()
				write(text)
			case 0x2a:
				push()
				take(6)
				write("#REF!")
			case 0x2b:
				push()
				take(12)
				write("#REF!")
			case 0x2c:
				operand := take(6)
				push()
				write(cellName(relativeReference(operand, anchor)))
			case 0x2d:
				operand := take(12)
				push()
				first := []byte{operand[0], operand[1], operand[2], operand[3], operand[8], operand[9]}
				second := []byte{operand[4], operand[5], operand[6], operand[7], operand[10], operand[11]}
				write(cellName(relativeReference(first, anchor)), ":", cellName(relativeReference(second, anchor)))
			case 0x39:
				push()
				take(6)
				write("EXTERNAL_WB_NAME")
			case 0x3a:
				operand := take(8)
				push()
				if short || !sheet(le.Uint16(operand)) {
					return "", ErrInvalidSpreadsheet
				}
				write(cellName(le.Uint32(operand[2:]), le.Uint16(operand[6:])))
			case 0x3b:
				operand := take(14)
				push()
				if short || !sheet(le.Uint16(operand)) {
					return "", ErrInvalidSpreadsheet
				}
				write(cellName(le.Uint32(operand[2:]), le.Uint16(operand[10:])), ":",
					cellName(le.Uint32(operand[6:]), le.Uint16(operand[12:])))
			case 0x3c, 0x3d:
				operand := take(8)
				if (token-0x20)%0x20 == 0x1d {
					take(6)
				}
				push()
				if short || !sheet(le.Uint16(operand)) {
					return "", ErrInvalidSpreadsheet
				}
				write("#REF!")
			default:
				return "", ErrInvalidSpreadsheet
			}
		}
		if short || len(out) > MaxExpandedBytes {
			return "", ErrInvalidSpreadsheet
		}
	}
	if len(starts) != 1 {
		return "", ErrInvalidSpreadsheet
	}
	return string(out), nil
}
