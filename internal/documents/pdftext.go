package documents

// The text rules of lopdf 0.48.0, which the Rust release used: the content
// stream grammar, ToUnicode CMaps, and font encodings.

import (
	"bytes"
	"compress/zlib"
	"io"
	"slices"
	"strconv"
	"strings"
	"unicode/utf16"
)

const pdfNesting = 100

// Operand values. int64, float64, string (a literal or hex string),
// pdfName, []any, map[string]any, bool and nil.
type pdfName string

type scanner struct {
	data []byte
	at   int
}

func isPDFSpace(c byte) bool { return strings.IndexByte(" \t\n\r\x00\x0c", c) >= 0 }

func isRegular(c byte) bool { return !isPDFSpace(c) && strings.IndexByte("()<>[]{}/%", c) < 0 }

func (s *scanner) tag(tag string) bool {
	if len(s.data)-s.at >= len(tag) && string(s.data[s.at:s.at+len(tag)]) == tag {
		s.at += len(tag)
		return true
	}
	return false
}

func (s *scanner) peek() byte {
	if s.at < len(s.data) {
		return s.data[s.at]
	}
	return 0
}

func (s *scanner) while(accept func(byte) bool) []byte {
	start := s.at
	for s.at < len(s.data) && accept(s.data[s.at]) {
		s.at++
	}
	return s.data[start:s.at]
}

func isDigit(c byte) bool { return c >= '0' && c <= '9' }

func (s *scanner) eol() bool { return s.tag("\r\n") || s.tag("\n") || s.tag("\r") }

// comment needs an end of line.
func (s *scanner) comment() bool {
	start := s.at
	if s.tag("%") {
		s.while(func(c byte) bool { return c != '\r' && c != '\n' })
		if s.eol() {
			return true
		}
	}
	s.at = start
	return false
}

// space skips white space and comments.
func (s *scanner) space() {
	for len(s.while(isPDFSpace)) > 0 || s.comment() {
	}
}

func unhex(c byte) (byte, bool) {
	v, err := strconv.ParseUint(string(rune(c)), 16, 8)
	return byte(v), err == nil
}

func (s *scanner) hexByte() (byte, bool) {
	if len(s.data)-s.at < 2 {
		return 0, false
	}
	high, a := unhex(s.data[s.at])
	low, b := unhex(s.data[s.at+1])
	if !a || !b {
		return 0, false
	}
	s.at += 2
	return high<<4 | low, true
}

func (s *scanner) name() (pdfName, bool) {
	if !s.tag("/") {
		return "", false
	}
	var out []byte
	for {
		out = append(out, s.while(func(c byte) bool { return c != '#' && isRegular(c) })...)
		start := s.at
		if s.tag("#") {
			if b, ok := s.hexByte(); ok {
				out = append(out, b)
				continue
			}
			s.at = start
		}
		return pdfName(out), true
	}
}

func (s *scanner) literal() (string, bool) {
	if !s.tag("(") {
		return "", false
	}
	var out []byte
	depth := 0
	for s.at < len(s.data) {
		c := s.data[s.at]
		s.at++
		switch c {
		case '(':
			if depth++; depth > pdfNesting {
				return "", false
			}
		case ')':
			if depth == 0 {
				return string(out), true
			}
			depth--
		case '\r':
			s.tag("\n")
			c = '\n'
		case '\\':
			if s.at >= len(s.data) {
				return "", false
			}
			if s.eol() {
				continue
			}
			c = s.data[s.at]
			s.at++
			if c >= '0' && c <= '7' {
				value := int(c - '0')
				for i := 0; i < 2 && s.peek() >= '0' && s.peek() <= '7'; i++ {
					value = value*8 + int(s.peek()-'0')
					s.at++
				}
				c = byte(value)
			} else if i := strings.IndexByte("nrtbf", c); i >= 0 {
				c = "\n\r\t\b\f"[i]
			}
		}
		out = append(out, c)
	}
	return "", false
}

func (s *scanner) hexString() (string, bool) {
	if !s.tag("<") {
		return "", false
	}
	var out []byte
	odd := false
	for {
		s.while(isPDFSpace)
		v, ok := unhex(s.peek())
		if !ok {
			return string(out), s.tag(">")
		}
		s.at++
		if odd {
			out[len(out)-1] |= v
		} else {
			out = append(out, v<<4)
		}
		odd = !odd
	}
}

func (s *scanner) number() (any, bool) {
	start := s.at
	if !s.tag("+") {
		s.tag("-")
	}
	whole := len(s.while(isDigit))
	if s.tag(".") {
		// A minus sign inside the fraction is ignored.
		fraction := s.while(func(c byte) bool { return c == '-' || isDigit(c) })
		if whole > 0 || len(fraction) > 0 && isDigit(fraction[0]) {
			text := string(s.data[start:s.at])
			value, err := strconv.ParseFloat(text[:1]+strings.ReplaceAll(text[1:], "-", ""), 64)
			if err == nil {
				return value, true
			}
		}
	} else if whole > 0 {
		if value, err := strconv.ParseInt(string(s.data[start:s.at]), 10, 64); err == nil {
			return value, true
		}
	}
	s.at = start
	return nil, false
}

// value reads one object. The position does not move on failure.
func (s *scanner) value(depth int) (any, bool) {
	start := s.at
	switch {
	case s.tag("null"):
		return nil, true
	case s.tag("true"):
		return true, true
	case s.tag("false"):
		return false, true
	}
	if v, ok := s.number(); ok {
		return v, true
	}
	switch s.peek() {
	case '/':
		return s.name()
	case '(':
		if v, ok := s.literal(); ok {
			return v, true
		}
	case '[':
		if depth > 0 {
			s.at++
			s.space()
			var list []any
			for {
				v, ok := s.value(depth - 1)
				if !ok {
					break
				}
				list = append(list, v)
				s.space()
			}
			if s.tag("]") {
				return list, true
			}
		}
	case '<':
		if s.tag("<<") {
			if depth > 0 {
				s.space()
				dict := s.dictionary(depth - 1)
				if s.tag(">>") {
					return dict, true
				}
			}
		} else if v, ok := s.hexString(); ok {
			return v, true
		}
	}
	s.at = start
	return nil, false
}

// dictionary reads name and value pairs.
func (s *scanner) dictionary(depth int) map[string]any {
	dict := map[string]any{}
	for {
		start := s.at
		key, ok := s.name()
		if !ok {
			return dict
		}
		s.space()
		value, ok := s.value(depth)
		if !ok {
			s.at = start
			return dict
		}
		s.space()
		dict[string(key)] = value
	}
}

type operation struct {
	operator string
	operands []any
}

// operations calls visit for each operation up to the first syntax error.
func operations(data []byte, visit func(operation) error) error {
	s := &scanner{data: data}
	s.while(isPDFSpace)
	for {
		for s.comment() {
			s.while(isPDFSpace)
		}
		if s.tag("BI") {
			s.while(isPDFSpace)
			if !s.inlineImage() {
				return ErrInvalidPDF
			}
			continue
		}
		var op operation
		for {
			v, ok := s.value(pdfNesting)
			if !ok {
				break
			}
			op.operands = append(op.operands, v)
			s.while(isPDFSpace)
		}
		if isDigit(s.peek()) {
			return nil
		}
		op.operator = string(s.while(func(c byte) bool {
			return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || isDigit(c) || c == '*' || c == '\'' || c == '"'
		}))
		if op.operator == "" {
			return nil
		}
		s.while(isPDFSpace)
		if err := visit(op); err != nil {
			return err
		}
	}
}

// inlineImage skips the dictionary, the data and EI of an inline image.
func (s *scanner) inlineImage() bool {
	dict := s.dictionary(pdfNesting)
	if !s.tag("ID") {
		return false
	}
	if !s.eol() && isPDFSpace(s.peek()) {
		s.at++
	}
	rest := s.data[s.at:]
	if length, ok := imageLength(dict, rest); ok && length <= len(rest) {
		after := &scanner{data: rest, at: length}
		after.while(isPDFSpace)
		if after.tag("EI") {
			after.while(isPDFSpace)
			s.at += after.at
			return true
		}
		// The data is longer than the dictionary says.
		if s.skipToEI(length) {
			return true
		}
	}
	return s.skipToEI(0)
}

// skipToEI moves past the next EI that has white space around it.
func (s *scanner) skipToEI(from int) bool {
	rest := s.data[s.at+from:]
	for i := 0; i+3 <= len(rest); i++ {
		if isPDFSpace(rest[i]) && rest[i+1] == 'E' && rest[i+2] == 'I' && (i+3 == len(rest) || isPDFSpace(rest[i+3])) {
			s.at += from + i + 3
			s.while(isPDFSpace)
			return true
		}
	}
	return false
}

func imageLength(dict map[string]any, data []byte) (int, bool) {
	get := func(short, long string) any {
		if v, ok := dict[short]; ok {
			return v
		}
		return dict[long]
	}
	filter := get("F", "Filter")
	if list, ok := filter.([]any); ok {
		filter = nil
		if len(list) > 0 {
			name, ok := list[0].(pdfName)
			if !ok {
				return 0, false
			}
			filter = name
		}
	}
	switch filter {
	case nil:
		size := func(short, long string) (int64, bool) {
			v, ok := get(short, long).(int64)
			return v, ok && v >= 0 && v <= MaxExpandedBytes
		}
		width, a := size("W", "Width")
		height, b := size("H", "Height")
		mask, _ := get("IM", "ImageMask").(bool)
		bits, c := size("BPC", "BitsPerComponent")
		if get("BPC", "BitsPerComponent") == nil && mask {
			bits, c = 1, true
		}
		components := int64(0)
		switch space := get("CS", "ColorSpace").(type) {
		case []any:
			if len(space) > 0 && (space[0] == pdfName("Indexed") || space[0] == pdfName("I")) {
				components = 1
			}
		case pdfName:
			components = map[pdfName]int64{"DeviceGray": 1, "G": 1, "DeviceRGB": 3, "RGB": 3, "DeviceCMYK": 4, "CMYK": 4}[space]
		}
		if mask {
			components = 1
		}
		if !a || !b || !c || components == 0 || bits > 64 || width > 0 && bits*components > MaxExpandedBytes/width {
			return 0, false
		}
		row := (bits*components*width + 7) / 8
		if height > 0 && row > MaxExpandedBytes/height {
			return 0, false
		}
		return int(row * height), true
	case pdfName("ASCIIHexDecode"), pdfName("AHx"):
		i := bytes.IndexByte(data, '>')
		return i + 1, i >= 0
	case pdfName("ASCII85Decode"), pdfName("A85"):
		if i := bytes.IndexByte(data, '~'); i >= 0 {
			after := &scanner{data: data, at: i + 1}
			after.while(isPDFSpace)
			return after.at + 1, after.tag(">")
		}
	case pdfName("FlateDecode"), pdfName("Fl"):
		source := bytes.NewReader(data)
		reader, err := zlib.NewReader(source)
		if err != nil {
			return 0, false
		}
		n, err := io.Copy(io.Discard, io.LimitReader(reader, MaxExpandedBytes+1))
		return len(data) - source.Len(), err == nil && n <= MaxExpandedBytes
	case pdfName("RunLengthDecode"), pdfName("RL"):
		for i := 0; i < len(data); {
			length := int(data[i])
			i++
			switch {
			case length == 128:
				return i, true
			case length < 128:
				i += length + 1
			default:
				i++
			}
		}
	case pdfName("DCTDecode"), pdfName("DCT"):
		// The end marker cannot occur inside coded JPEG data.
		if bytes.HasPrefix(data, []byte{0xff, 0xd8}) {
			i := bytes.Index(data, []byte{0xff, 0xd9})
			return i + 2, i >= 0
		}
	}
	return 0, false
}

// cmapRange maps codes to UTF-16. A single target unit is kept as an offset
// from the code, so equal neighbors merge as they did in Rust.
type cmapRange struct {
	low, high uint32
	offset    uint32
	text      []uint16   // several units; the last one counts up from low
	list      [][]uint16 // one target for each code
	empty     bool       // a code without a character
}

func (a cmapRange) same(b cmapRange) bool {
	return a.empty == b.empty && a.offset == b.offset && slices.Equal(a.text, b.text) && slices.EqualFunc(a.list, b.list, slices.Equal)
}

type cmap struct {
	ranges [4][]cmapRange // sorted, without overlap
	spaces []codeSpace
}

type codeSpace struct {
	low, high uint32
	length    int
}

// insert replaces the covered codes and merges equal neighbors.
func (c *cmap) insert(length int, r cmapRange) {
	list := c.ranges[length-1]
	first, _ := slices.BinarySearchFunc(list, r.low, func(e cmapRange, code uint32) int {
		if e.high < code {
			return -1
		}
		return 1
	})
	// Include a neighbor that only touches.
	if first > 0 && uint64(list[first-1].high)+1 == uint64(r.low) {
		first--
	}
	last := first
	var before, after []cmapRange
	for ; last < len(list) && uint64(list[last].low) <= uint64(r.high)+1; last++ {
		e := list[last]
		if e.same(r) {
			r.low, r.high = min(r.low, e.low), max(r.high, e.high)
			continue
		}
		if e.low < r.low {
			left := e
			left.high = min(e.high, r.low-1)
			before = append(before, left)
		}
		if e.high > r.high {
			right := e
			right.low = max(e.low, r.high+1)
			after = append(after, right)
		}
	}
	replacement := append(append(before, r), after...)
	c.ranges[length-1] = slices.Replace(list, first, last, replacement...)
}

func (c *cmap) get(code uint32, length int) ([]uint16, bool) {
	list := c.ranges[length-1]
	i, found := slices.BinarySearchFunc(list, code, func(e cmapRange, code uint32) int {
		switch {
		case e.high < code:
			return -1
		case e.low > code:
			return 1
		}
		return 0
	})
	if !found {
		return nil, false
	}
	switch e := list[i]; {
	case e.empty:
		return nil, true
	case e.text != nil:
		out := slices.Clone(e.text)
		out[len(out)-1] += uint16(code - e.low)
		return out, true
	case e.list != nil:
		if at := int(code - e.low); at < len(e.list) {
			return e.list[at], true
		}
		return []uint16{0xfffd}, true
	default:
		return []uint16{uint16(code + e.offset)}, true
	}
}

func (c *cmap) orReplacement(code uint32, length int) []uint16 {
	if out, ok := c.get(code, length); ok {
		return out
	}
	return []uint16{0xfffd}
}

func (c *cmap) decoding(code uint32, length int) ([]uint16, bool) {
	if len(c.spaces) == 0 {
		return c.get(code, length)
	}
	for _, space := range c.spaces {
		inside := space.length == length
		for i := 0; inside && i < length; i++ {
			b := byte(code >> (8 * i))
			inside = byte(space.low>>(8*i)) <= b && b <= byte(space.high>>(8*i))
		}
		if inside {
			return c.orReplacement(code, length), true
		}
	}
	return nil, false
}

func (c *cmap) decode(data string, out *strings.Builder) {
	var units []uint16
	var code uint32
	length := 0
	for i := range len(data) {
		if length == 4 {
			units = append(units, c.orReplacement(code, 4)...)
			code, length = 0, 0
		}
		length++
		code = code<<8 | uint32(data[i])
		if value, ok := c.decoding(code, length); ok {
			units = append(units, value...)
			code, length = 0, 0
		}
	}
	if length > 0 {
		units = append(units, c.orReplacement(code, length)...)
	}
	// The Rust decoder treats a leading byte order mark as a mark.
	if len(units) > 0 && units[0] == 0xfeff {
		units = units[1:]
	} else if len(units) > 0 && units[0] == 0xfffe {
		units = units[1:]
		for i := range units {
			units[i] = units[i]<<8 | units[i]>>8
		}
	}
	out.WriteString(string(utf16.Decode(units)))
}

func (s *scanner) blanks() bool {
	return len(s.while(func(c byte) bool { return c == ' ' || c == '\t' })) > 0
}

// lines skips blanks, ends of line and comments.
func (s *scanner) lines() bool {
	start := s.at
	for s.blanks() || s.eol() || s.comment() {
	}
	return s.at > start
}

func (s *scanner) digits() bool { return len(s.while(isDigit)) > 0 }

// words matches a line of words. "#" is a number, "_" needs blanks, "-" allows
// them, and "$" needs a line end.
func (s *scanner) words(words ...string) bool {
	start := s.at
	for _, word := range words {
		ok := true
		switch word {
		case "#":
			ok = s.digits()
		case "_":
			ok = s.blanks()
		case "-":
			s.blanks()
		case "$":
			ok = s.lines()
		default:
			ok = s.tag(word)
		}
		if !ok {
			s.at = start
			return false
		}
	}
	return true
}

// code reads <hex> of one to four bytes.
func (s *scanner) code() (uint32, int, bool) {
	if !s.tag("<") {
		return 0, 0, false
	}
	var code uint32
	length := 0
	for length < 4 {
		b, ok := s.hexByte()
		if !ok {
			break
		}
		code, length = code<<8|uint32(b), length+1
	}
	return code, length, length > 0 && s.tag(">")
}

func (s *scanner) target() ([]uint16, bool) {
	if !s.tag("<") {
		return nil, false
	}
	var out []uint16
	for len(out) < 256 {
		start := s.at
		high, a := s.hexByte()
		low, b := s.hexByte()
		if !a || !b {
			s.at = start
			break
		}
		out = append(out, uint16(high)<<8|uint16(low))
		s.lines()
	}
	return out, len(out) > 0 && s.tag(">")
}

// parseCMap reads a ToUnicode CMap. It accepts only the layout that Rust did.
func parseCMap(data []byte) (*cmap, bool) {
	s := &scanner{data: data}
	s.tag("\ufeff")
	s.lines()
	if !s.words("/CIDInit", "-") || (!s.tag("/ProcSet") && !s.tag("/Procset")) ||
		!s.words("_", "findresource", "_", "begin", "$") || !s.words("#", "_", "dict", "_", "begin", "$") ||
		!s.words("begincmap", "$") || !s.cmapMetadata() {
		return nil, false
	}
	c := &cmap{}
	sections := 0
	for ; ; sections++ {
		start := s.at
		if !s.cmapSection(c) {
			s.at = start
			break
		}
	}
	ok := sections > 0 && s.words("endcmap", "$", "CMapName", "_", "currentdict", "-", "/CMap", "_",
		"defineresource", "_", "pop", "$") && s.words("end", "$") && s.tag("end")
	return c, ok
}

func (s *scanner) cmapMetadata() bool {
	count := 0
	for ; count < 7; count++ {
		start := s.at
		ok := false
		switch {
		case s.tag("/CIDSystemInfo"):
			s.lines()
			if s.tag("<<") {
				s.space()
				s.dictionary(pdfNesting)
				ok = s.tag(">>")
				s.lines()
			} else if s.words("#", "_", "dict", "_", "dup", "_", "begin", "$") {
				for {
					before := s.at
					if _, named := s.name(); named {
						s.space()
						if _, valued := s.value(pdfNesting); valued {
							s.space()
							if s.words("def", "$") {
								continue
							}
						}
					}
					s.at = before
					break
				}
				ok = s.tag("end") && s.lines()
			}
			ok = ok && s.words("def", "$")
		case s.words("/CMapName", "-"):
			_, named := s.name()
			ok = named && s.words("_", "def", "$")
		case s.words("/CMapType", "_", "#"), s.words("/WMode", "_", "#"), s.words("/UIDOffset", "_", "#"):
			ok = s.words("_", "def", "$")
		case s.words("/CMapVersion", "_", "#"):
			s.words(".", "#")
			ok = s.words("_", "def", "$")
		case s.words("/XUID", "_", "[", "#"):
			for s.words("_", "#") {
			}
			ok = s.words("]", "_", "def", "$")
		}
		if !ok {
			s.at = start
			break
		}
	}
	return count > 0
}

func (s *scanner) codeRange() (low, high uint32, length int, ok bool) {
	low, length, ok = s.code()
	if ok {
		s.blanks()
		var other int
		high, other, ok = s.code()
		ok = ok && other == length
	}
	return
}

func (s *scanner) cmapSection(c *cmap) bool {
	if !s.words("#", "_") {
		return false
	}
	switch {
	case s.words("begincodespacerange", "$"):
		count := 0
		for ; ; count++ {
			start := s.at
			s.blanks()
			low, high, length, ok := s.codeRange()
			if !ok || !s.lines() {
				s.at = start
				break
			}
			c.spaces = append(c.spaces, codeSpace{low, high, length})
		}
		return count > 0 && s.words("endcodespacerange", "$")
	case s.words("beginbfchar", "$"):
		for {
			start := s.at
			s.blanks()
			code, length, ok := s.code()
			s.blanks()
			var text []uint16
			if ok {
				text, ok = s.target()
			}
			if !ok || !s.lines() {
				s.at = start
				break
			}
			r := cmapRange{low: code, high: code}
			if len(text) == 1 {
				r.offset = uint32(text[0]) - code
			} else {
				r.text = text
			}
			c.insert(length, r)
		}
		return s.words("endbfchar", "$")
	case s.words("beginbfrange", "$"):
		for {
			start := s.at
			s.blanks()
			low, high, length, ok := s.codeRange()
			var list [][]uint16
			if ok {
				s.blanks()
				if s.words("[", "-") {
					for {
						before := s.at
						if len(list) > 0 && !s.blanks() {
							break
						}
						text, found := s.target()
						if !found {
							s.at = before
							break
						}
						list = append(list, text)
					}
					ok = len(list) > 0 && s.words("-", "]")
				} else {
					var text []uint16
					text, ok = s.target()
					list = [][]uint16{text}
				}
			}
			if !ok || !s.lines() {
				s.at = start
				break
			}
			if high < low {
				return false
			}
			r := cmapRange{low: low, high: high}
			switch {
			case len(list) == 1 && len(list[0]) == 1:
				r.offset = uint32(list[0][0]) - low
			case len(list) == 1:
				r.text = list[0]
			default:
				r.list = list
			}
			c.insert(length, r)
		}
		return s.words("endbfrange", "$")
	}
	return false
}
