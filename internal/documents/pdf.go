package documents

import (
	"bytes"
	"compress/flate"
	"compress/lzw"
	"compress/zlib"
	"context"
	"encoding/ascii85"
	"fmt"
	"io"
	"math"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"sync"
	"unicode/utf16"

	"github.com/pdfcpu/pdfcpu/pkg/pdfcpu"
	"github.com/pdfcpu/pdfcpu/pkg/pdfcpu/model"
	"github.com/pdfcpu/pdfcpu/pkg/pdfcpu/types"
	tifflzw "golang.org/x/image/tiff/lzw"
)

// pdfcpu loads the objects. It must not read or write a configuration
// directory.
var noPDFConfig = sync.OnceFunc(func() { model.ConfigPath = "disable" })

type pdfDocument struct {
	*model.Context
	file []byte
}

const referenceLimit = 128

// resolve follows references. A missing object gives false.
func (d pdfDocument) resolve(object types.Object) (types.Object, bool) {
	for range referenceLimit + 1 {
		var reference types.IndirectRef
		switch v := object.(type) {
		case types.IndirectRef:
			reference = v
		case *types.IndirectRef:
			reference = *v
		default:
			return object, true
		}
		entry, ok := d.Table[reference.ObjectNumber.Value()]
		if !ok || entry.Free || entry.Generation != nil && *entry.Generation != reference.GenerationNumber.Value() {
			return nil, false
		}
		if object, ok = loaded(entry.Object); !ok {
			return nil, false
		}
	}
	return nil, false
}

// loaded parses an object that is still in its object stream.
func loaded(object types.Object) (types.Object, bool) {
	lazy, ok := object.(types.LazyObjectStreamObject)
	if !ok {
		return object, true
	}
	decoded, err := lazy.DecodedObject(context.Background())
	return decoded, err == nil
}

// dictionary gives a dictionary value. A stream is not one.
func (d pdfDocument) dictionary(object types.Object) (types.Dict, bool) {
	object, _ = d.resolve(object)
	dict, ok := object.(types.Dict)
	return dict, ok
}

func (d pdfDocument) stream(object types.Object) (types.StreamDict, bool) {
	object, _ = d.resolve(object)
	switch v := object.(type) {
	case types.StreamDict:
		v.Raw = d.recover(v)
		return v, true
	case *types.StreamDict:
		copied := *v
		copied.Raw = d.recover(copied)
		return copied, true
	}
	return types.StreamDict{}, false
}

var objectHeader = regexp.MustCompile(`[0-9][ \t\r\n]+[0-9]+[ \t\r\n]+obj\b`)

// hasLength reports a usable /Length before the stream data at an offset. The
// Rust parser read a stream without one as empty. pdfcpu replaces the value in
// its dictionary, so it is read from the file.
func (d pdfDocument) hasLength(start int) bool {
	header := d.file[max(0, start-1<<16):start]
	if found := objectHeader.FindAllIndex(header, -1); found != nil {
		header = header[found[len(found)-1][1]:]
	}
	for {
		at := bytes.LastIndex(header, []byte("/Length"))
		if at < 0 {
			return false
		}
		s := &scanner{data: header, at: at + len("/Length")}
		header = header[:at]
		if c := s.peek(); !isPDFSpace(c) && c != '/' && c != '>' {
			continue // another name, such as /Length1
		}
		s.space()
		value, ok := s.number()
		if !ok {
			return false
		}
		if number, integer := value.(int64); integer {
			s.space()
			if generation, ok := s.number(); ok {
				s.space()
				if g, ok := generation.(int64); ok && s.tag("R") {
					if number < 0 || number > math.MaxInt || g < 0 || g > math.MaxInt {
						return false
					}
					value = nil
					length, _ := d.resolve(*types.NewIndirectRef(int(number), int(g)))
					switch v := length.(type) {
					case types.Integer:
						return true
					case types.Float:
						value = float64(v)
					}
				}
			}
		}
		switch v := value.(type) {
		case int64:
			return true
		case float64:
			return v == math.Trunc(v)
		}
		return false
	}
}

// recover finds the data of a stream that has a wrong /Length, as Rust did.
func (d pdfDocument) recover(stream types.StreamDict) []byte {
	start, end := stream.StreamOffset, stream.StreamOffset+int64(len(stream.Raw))
	if start <= 0 || end > int64(len(d.file)) || !bytes.Equal(d.file[start:end], stream.Raw) {
		return stream.Raw
	}
	if !d.hasLength(int(start)) {
		return nil
	}
	trimEOL := func(data []byte) ([]byte, bool) {
		for _, eol := range []string{"\r\n", "\n", "\r"} {
			if rest, ok := bytes.CutSuffix(data, []byte(eol)); ok {
				return rest, true
			}
		}
		return data, false
	}
	after := &scanner{data: d.file, at: int(end)}
	after.eol()
	if after.tag("endstream") {
		return stream.Raw
	}
	rest := d.file[start:]
	for at := 0; ; {
		i := bytes.Index(rest[at:], []byte("endstream"))
		if i < 0 {
			return stream.Raw
		}
		at += i
		data, framed := trimEOL(rest[:at])
		at += len("endstream")
		next := &scanner{data: rest, at: at}
		next.space()
		if framed && next.tag("endobj") {
			return data
		}
	}
}

func nameOf(object types.Object) (string, bool) {
	name, ok := object.(types.Name)
	return string(name), ok
}

// pages walks the page tree. A kid that cannot be read keeps its place.
func (d pdfDocument) pages() []types.IndirectRef {
	if d.Root == nil {
		return nil
	}
	catalog, _ := d.dictionary(*d.Root)
	root, ok := catalog["Pages"].(types.IndirectRef)
	if !ok {
		return nil
	}
	kidsOf := func(reference types.IndirectRef) types.Array {
		node, _ := d.dictionary(reference)
		object, _ := d.resolve(node["Kids"])
		kids, _ := object.(types.Array)
		return kids
	}
	var pages []types.IndirectRef
	var stack []types.Array
	kids := kidsOf(root)
	for limit := len(d.Table); ; {
		for len(kids) > 0 {
			if limit == 0 {
				return pages
			}
			limit--
			kid, rest := kids[0], kids[1:]
			kids = rest
			reference, ok := kid.(types.IndirectRef)
			if !ok {
				continue
			}
			node, ok := d.dictionary(reference)
			kind, named := nameOf(node["Type"])
			if !named && node["Linearized"] != nil {
				kind, named = "Linearized", true
			}
			switch {
			case !ok || !named || kind == "Page":
				pages = append(pages, reference)
			case kind == "Pages" && len(stack) < 256:
				if len(kids) > 0 {
					stack = append(stack, kids)
				}
				kids = kidsOf(reference)
			}
		}
		if len(stack) == 0 {
			return pages
		}
		kids, stack = stack[len(stack)-1], stack[:len(stack)-1]
	}
}

// fonts gives the fonts of a page and of its ancestors.
func (d pdfDocument) fonts(page types.IndirectRef) (map[string]types.Dict, error) {
	var direct types.Dict
	var referenced []types.IndirectRef
	node, ok := d.dictionary(page)
	seen := map[int]bool{}
	for ok {
		switch resources := node["Resources"].(type) {
		case types.IndirectRef:
			referenced = append(referenced, resources)
		case types.Dict:
			if direct == nil && len(referenced) == 0 {
				direct = resources
			}
		}
		parent, found := node["Parent"].(types.IndirectRef)
		if !found {
			break
		}
		if seen[parent.ObjectNumber.Value()] || len(seen) >= pdfNesting {
			return nil, ErrInvalidPDF
		}
		seen[parent.ObjectNumber.Value()] = true
		if node, ok = d.dictionary(parent); !ok {
			return nil, ErrInvalidPDF
		}
	}
	fonts := map[string]types.Dict{}
	collect := func(resources types.Dict) {
		set, _ := d.dictionary(resources["Font"])
		for name, value := range set {
			if font, ok := d.dictionary(value); ok && fonts[name] == nil {
				fonts[name] = font
			}
		}
	}
	collect(direct)
	for _, reference := range referenced {
		if resources, ok := d.dictionary(reference); ok {
			collect(resources)
		}
	}
	return fonts, nil
}

// content joins the content streams of a page.
func (d pdfDocument) content(page types.IndirectRef) ([]byte, error) {
	node, _ := d.dictionary(page)
	var streams []types.Object
	contents := node["Contents"]
	for range referenceLimit {
		if reference, ok := contents.(types.IndirectRef); ok {
			entry, found := d.Table[reference.ObjectNumber.Value()]
			if found && !entry.Free {
				if object, ok := loaded(entry.Object); ok {
					if _, isStream := d.stream(object); !isStream {
						contents = object
						continue
					}
				}
			}
			streams = append(streams, reference)
		} else if list, ok := contents.(types.Array); ok {
			for _, item := range list {
				if reference, ok := item.(types.IndirectRef); ok {
					streams = append(streams, reference)
				}
			}
		}
		break
	}
	var content []byte
	for _, reference := range streams {
		stream, ok := d.stream(reference)
		if !ok {
			continue
		}
		data, err := decodeStream(stream, MaxExpandedBytes-len(content))
		if err == errStreamFilter {
			data = stream.Raw
		} else if err != nil {
			return nil, err
		}
		if len(data) > MaxExpandedBytes-len(content) {
			return nil, ErrInvalidPDF
		}
		content = append(append(content, data...), '\n')
	}
	return content, nil
}

// errStreamFilter is a damaged or unknown filter. Page content then stays raw.
var errStreamFilter = fmt.Errorf("stream filter failed")

func decodeStream(stream types.StreamDict, limit int) ([]byte, error) {
	var names []string
	switch filter := stream.Dict["Filter"].(type) {
	case types.Name:
		names = []string{string(filter)}
	case types.Array:
		for _, item := range filter {
			name, ok := nameOf(item)
			if !ok {
				names = nil
				break
			}
			names = append(names, name)
		}
	}
	data := stream.Raw
	// An empty filter list gives no data.
	if list, ok := stream.Dict["Filter"].(types.Array); ok && len(list) == 0 {
		return nil, nil
	}
	if len(names) > 16 {
		return nil, errStreamFilter
	}
	for i, name := range names {
		var parameters types.Dict
		switch v := stream.Dict["DecodeParms"].(type) {
		case types.Dict:
			parameters = v
		case types.Array:
			if i < len(v) {
				parameters, _ = v[i].(types.Dict)
			}
		}
		var err error
		switch name {
		case "FlateDecode", "Fl":
			if data, err = inflate(data, limit); err == nil {
				data, err = predict(data, parameters)
			}
		case "ASCII85Decode", "A85":
			data, err = decodeASCII85(data, limit)
		case "ASCIIHexDecode", "AHx":
			data, err = decodeASCIIHex(data)
		case "RunLengthDecode", "RL":
			data, err = decodeRunLength(data, limit)
		case "LZWDecode", "LZW":
			if data, err = decodeLZW(data, parameters, limit); err == nil {
				data, err = predict(data, parameters)
			}
		case "BrotliDecode":
			// Not ported. Refuse it instead of losing text.
			return nil, ErrInvalidPDF
		default:
			return nil, errStreamFilter
		}
		if err != nil {
			return nil, err
		}
		if len(data) > limit {
			return nil, ErrInvalidPDF
		}
	}
	return data, nil
}

// decodeLZW keeps the output of a damaged stream.
func decodeLZW(data []byte, parameters types.Dict, limit int) ([]byte, error) {
	var reader io.Reader = tifflzw.NewReader(bytes.NewReader(data), tifflzw.MSB, 8)
	if v, ok := parameters["EarlyChange"].(types.Integer); ok && v == 0 {
		reader = lzw.NewReader(bytes.NewReader(data), lzw.MSB, 8)
	}
	var out bytes.Buffer
	// Discarded on purpose: a read error leaves the decoded prefix, which is the result.
	_, _ = out.ReadFrom(io.LimitReader(reader, int64(limit)+1))
	return out.Bytes(), nil
}

// inflate keeps the output of a damaged stream, and tries raw deflate.
func inflate(data []byte, limit int) ([]byte, error) {
	var out bytes.Buffer
	if len(data) == 0 {
		return nil, nil
	}
	reader, err := zlib.NewReader(bytes.NewReader(data))
	if err == nil {
		_, err = out.ReadFrom(io.LimitReader(reader, int64(limit)+1))
	}
	if err != nil && out.Len() == 0 && len(data) > 2 {
		// Discarded on purpose: the raw deflate retry keeps what it can decode.
		_, _ = out.ReadFrom(io.LimitReader(flate.NewReader(bytes.NewReader(data[2:])), int64(limit)+1))
	}
	return out.Bytes(), nil
}

func predict(data []byte, parameters types.Dict) ([]byte, error) {
	if parameters == nil {
		return data, nil
	}
	number := func(key string, fallback int) int {
		if v, ok := parameters[key].(types.Integer); ok {
			return int(v)
		}
		return fallback
	}
	columns, colors, bits := max(1, number("Columns", 1)), max(1, number("Colors", 1)), max(1, number("BitsPerComponent", 8))
	predictor := number("Predictor", 1)
	if predictor != 2 && (predictor < 10 || predictor > 15) || len(data) == 0 {
		return data, nil
	}
	if columns > MaxMemberBytes || colors > 64 || bits > 16 || columns*colors*bits > 8*MaxMemberBytes {
		return nil, errStreamFilter
	}
	width, step := (columns*colors*bits+7)/8, (colors*bits+7)/8
	if predictor == 2 {
		if bits != 8 {
			return nil, ErrInvalidPDF
		}
		for start := 0; start < len(data); start += width {
			row := data[start:min(start+width, len(data))]
			for i := colors; i < len(row); i++ {
				row[i] += row[i-colors]
			}
		}
		return data, nil
	}
	previous := make([]byte, width)
	var out []byte
	for at := 0; at < len(data); at += width + 1 {
		filter := data[at]
		if filter > 4 || at+1+width > len(data) {
			return nil, errStreamFilter
		}
		row := slices.Clone(data[at+1 : at+1+width])
		for i := range row {
			var left, corner byte
			if i >= step {
				left, corner = row[i-step], previous[i-step]
			}
			up := previous[i]
			switch filter {
			case 1:
				row[i] += left
			case 2:
				row[i] += up
			case 3:
				row[i] += byte((int(left) + int(up)) / 2)
			case 4:
				estimate := int(left) + int(up) - int(corner)
				a, b, c := abs(estimate-int(left)), abs(estimate-int(up)), abs(estimate-int(corner))
				switch {
				case a <= b && a <= c:
					row[i] += left
				case b <= c:
					row[i] += up
				default:
					row[i] += corner
				}
			}
		}
		out, previous = append(out, row...), row
	}
	return out, nil
}

func abs(v int) int { return max(v, -v) }

func decodeASCII85(data []byte, limit int) ([]byte, error) {
	data = bytes.TrimSuffix(data, []byte("~>"))
	// The data ends at the first byte that is not part of it.
	if i := bytes.IndexFunc(data, func(r rune) bool {
		return (r < '!' || r > 'u') && r != 'z' && !strings.ContainsRune(" \t\n\r\x0c", r)
	}); i >= 0 {
		data = data[:i]
	}
	out, err := io.ReadAll(io.LimitReader(ascii85.NewDecoder(bytes.NewReader(data)), int64(limit)+1))
	if err != nil {
		return nil, errStreamFilter
	}
	return out, nil
}

func decodeASCIIHex(data []byte) ([]byte, error) {
	var digits []byte
	for _, c := range data {
		if c == '>' {
			break
		}
		if strings.IndexByte(" \t\n\r\x0c", c) >= 0 {
			continue
		}
		if _, ok := unhex(c); !ok {
			return nil, errStreamFilter
		}
		digits = append(digits, c)
	}
	if len(digits)%2 != 0 {
		digits = append(digits, '0')
	}
	s := &scanner{data: digits}
	out := make([]byte, 0, len(digits)/2)
	for range len(digits) / 2 {
		b, _ := s.hexByte()
		out = append(out, b)
	}
	return out, nil
}

func decodeRunLength(data []byte, limit int) ([]byte, error) {
	var out []byte
	for i := 0; i < len(data) && len(out) <= limit; {
		length := int(data[i])
		i++
		if length == 128 {
			break
		}
		if length < 128 {
			end := min(i+length+1, len(data))
			out, i = append(out, data[i:end]...), end
		} else if i < len(data) {
			out = append(out, bytes.Repeat(data[i:i+1], 257-length)...)
			i++
		}
	}
	return out, nil
}

// encoding maps the string bytes of one font to text.
type encoding struct {
	table       *[256]uint16
	named       string // a predefined CMap or an unknown name
	unicode     *cmap
	differences map[byte]uint16
	base        *encoding
}

var standard = encoding{table: &standardEncoding}

var glyphCodes = sync.OnceValue(func() map[string]uint16 {
	codes := map[string]uint16{}
	for _, pair := range strings.Fields(glyphNames) {
		name, hex, _ := strings.Cut(pair, "=")
		value, _ := strconv.ParseUint(hex, 16, 16)
		codes[name] = uint16(value)
	}
	return codes
})

// The predefined CMaps whose codes are UTF-16.
var unicodeCMaps = strings.Fields(`UniGB-UCS2-H UniGB-UCS2-V UniGB-UTF16-H UniGB-UTF16-V UniCNS-UCS2-H
	UniCNS-UCS2-V UniCNS-UTF16-H UniCNS-UTF16-V UniJIS-UCS2-H UniJIS-UCS2-V UniJIS-UCS2-HW-H
	UniJIS-UCS2-HW-V UniJIS-UTF16-H UniJIS-UTF16-V UniKS-UCS2-H UniKS-UCS2-V UniKS-UTF16-H UniKS-UTF16-V`)

func (e *encoding) decode(data string, out *strings.Builder) error {
	unit := func(u uint16) {
		// A lone surrogate and a missing glyph give nothing.
		if u != 0 && !utf16.IsSurrogate(rune(u)) {
			out.WriteRune(rune(u))
		}
	}
	switch {
	case e.unicode != nil:
		e.unicode.decode(data, out)
	case e.base != nil:
		for i := range len(data) {
			if glyph, ok := e.differences[data[i]]; ok {
				unit(glyph)
			} else if err := e.base.decode(data[i:i+1], out); err != nil {
				return err
			}
		}
	case e.table != nil:
		for i := range len(data) {
			unit(e.table[data[i]])
		}
	case slices.Contains(unicodeCMaps, e.named):
		units := make([]uint16, len(data)/2)
		for i := range units {
			units[i] = uint16(data[2*i])<<8 | uint16(data[2*i+1])
		}
		if len(units) > 0 && units[0] == 0xfeff {
			units = units[1:]
		}
		out.WriteString(string(utf16.Decode(units)))
		if len(data)%2 != 0 {
			out.WriteRune('\ufffd')
		}
	default:
		return ErrInvalidPDF
	}
	return nil
}

func (d pdfDocument) toUnicode(font types.Dict) (*encoding, bool) {
	stream, ok := d.stream(font["ToUnicode"])
	if !ok {
		return nil, false
	}
	data := stream.Raw
	list, isList := stream.Dict["Filter"].(types.Array)
	if stream.Dict["Filter"] != nil && (!isList || len(list) != 0) {
		var err error
		if data, err = decodeStream(stream, MaxExpandedBytes); err != nil {
			return nil, false
		}
	}
	c, ok := parseCMap(data)
	return &encoding{unicode: c}, ok
}

func (d pdfDocument) namedEncoding(font types.Dict, name string) (*encoding, bool) {
	tables := map[string]*[256]uint16{"StandardEncoding": &standardEncoding, "MacRomanEncoding": &macRomanEncoding,
		"MacExpertEncoding": &macExpertEncoding, "WinAnsiEncoding": &winAnsiEncoding, "PDFDocEncoding": &pdfDocEncoding}
	if table := tables[name]; table != nil {
		return &encoding{table: table}, true
	}
	if name == "Identity-H" || name == "Identity-V" {
		return d.toUnicode(font)
	}
	return &encoding{named: name}, true
}

// declared reads the /Encoding entry.
func (d pdfDocument) declared(font types.Dict) (*encoding, bool) {
	object, ok := d.resolve(font["Encoding"])
	if !ok {
		return nil, false
	}
	switch v := object.(type) {
	case types.Name:
		return d.namedEncoding(font, string(v))
	case types.Dict:
		if kind, ok := nameOf(v["Type"]); ok && kind != "Encoding" {
			return nil, false
		}
		base := &standard
		if name, ok := nameOf(v["BaseEncoding"]); ok {
			if base, ok = d.namedEncoding(font, name); !ok {
				return nil, false
			}
		}
		differences, present := v["Differences"]
		if !present {
			return base, true
		}
		list, ok := differences.(types.Array)
		if !ok {
			return nil, false
		}
		codes := map[byte]uint16{}
		var code byte
		for _, item := range list {
			switch entry := item.(type) {
			case types.Integer:
				if entry < 0 || entry > 255 {
					return nil, false
				}
				code = byte(entry)
			case types.Name:
				glyph, ok := glyphCodes()[string(entry)]
				if !ok {
					return nil, false
				}
				codes[code] = glyph
				code++
			default:
				return nil, false
			}
		}
		return &encoding{differences: codes, base: base}, true
	}
	return nil, false
}

// encodingOf selects the encoding of a font. ToUnicode comes first.
func (d pdfDocument) encodingOf(font types.Dict) (*encoding, error) {
	if kind, _ := nameOf(font["Type"]); kind != "Font" {
		return nil, ErrInvalidPDF
	}
	subtype, _ := nameOf(font["Subtype"])
	if found, ok := d.toUnicode(font); ok {
		name, _ := nameOf(font["Encoding"])
		switch {
		case slices.Contains([]string{"Type1", "MMType1", "TrueType", "Type3"}, subtype):
			return d.simpleUnicode(font, found.unicode), nil
		case subtype == "Type0" && (name == "Identity-H" || name == "Identity-V"):
			found.unicode.spaces = []codeSpace{{0, 0xffff, 2}}
		}
		return found, nil
	}
	if font["Encoding"] != nil {
		if found, ok := d.declared(font); ok {
			return found, nil
		}
	}
	return &standard, nil
}

// simpleUnicode fills the codes that a CMap of a one-byte font leaves out.
func (d pdfDocument) simpleUnicode(font types.Dict, from *cmap) *encoding {
	var fallback *encoding
	if font["Encoding"] != nil {
		var ok bool
		if fallback, ok = d.declared(font); !ok {
			fallback = &standard
		}
	}
	out := &cmap{spaces: []codeSpace{{0, 0xff, 1}}}
	for code := range uint32(256) {
		text, ok := from.get(code, 1)
		if !ok {
			text, ok = from.get(code, 2)
		}
		if !ok && fallback != nil {
			var built strings.Builder
			if fallback.decode(string([]byte{byte(code)}), &built) == nil {
				text, ok = utf16.Encode([]rune(built.String())), true
			}
		}
		if !ok {
			continue
		}
		r := cmapRange{low: code, high: code}
		switch len(text) {
		case 0:
			r.empty = true
		case 1:
			r.offset = uint32(text[0]) - code
		default:
			r.text = text
		}
		out.insert(1, r)
	}
	return &encoding{unicode: out}
}

// pageText extracts the text of one page. A new font starts a new chunk, and
// line ends are added within a chunk only.
func (d pdfDocument) pageText(page types.IndirectRef, budget *int) (string, error) {
	fonts, err := d.fonts(page)
	if err != nil {
		return "", err
	}
	encodings := map[string]*encoding{}
	for name, font := range fonts {
		if encodings[name], err = d.encodingOf(font); err != nil {
			return "", err
		}
	}
	content, err := d.content(page)
	if err != nil {
		return "", err
	}
	var all, chunk strings.Builder
	var current *encoding
	newline := func() {
		if !strings.HasSuffix(chunk.String(), "\n") {
			chunk.WriteByte('\n')
		}
	}
	var show func(operands []any) error
	show = func(operands []any) error {
		for _, operand := range operands {
			switch v := operand.(type) {
			case string:
				if err := current.decode(v, &chunk); err != nil {
					return err
				}
			case []any:
				if err := show(v); err != nil {
					return err
				}
				chunk.WriteByte(' ')
			case int64:
				if v < -100 {
					chunk.WriteByte(' ')
				}
			}
			if all.Len()+chunk.Len() > *budget {
				return ErrOutputBudget
			}
		}
		return nil
	}
	err = operations(content, func(op operation) error {
		switch op.operator {
		case "Tf":
			if len(op.operands) == 0 {
				return ErrInvalidPDF
			}
			name, ok := op.operands[0].(pdfName)
			if !ok {
				return ErrInvalidPDF
			}
			current = encodings[string(name)]
			all.WriteString(chunk.String())
			chunk.Reset()
		case "Tj", "TJ":
			if current != nil {
				return show(op.operands)
			}
		case "'", `"`:
			if current != nil {
				newline()
				if op.operator == "'" {
					return show(op.operands)
				}
				if len(op.operands) > 2 {
					return show(op.operands[2:3])
				}
			}
		case "T*", "ET":
			newline()
		}
		return nil
	})
	all.WriteString(chunk.String())
	*budget -= all.Len()
	return all.String(), err
}

// declaresPDFEncryption checks raw trailers too. pdfcpu retains only indirect
// encryption references and can ignore an invalid direct encryption value.
func declaresPDFEncryption(data []byte) bool {
	marker := bytes.LastIndex(data, []byte("startxref"))
	if marker < 0 {
		return false
	}
	s := &scanner{data: data, at: marker + len("startxref")}
	s.space()
	value, _ := s.number()
	offset, ok := value.(int64)
	seen := map[int64]bool{}
	for range referenceLimit {
		if !ok || offset < 0 || offset > math.MaxInt || offset >= int64(len(data)) || seen[offset] {
			return false
		}
		seen[offset] = true
		s = &scanner{data: data, at: int(offset)}
		s.space()
		var text string
		if s.tag("xref") {
			// Cross-reference rows contain only numbers and n/f markers.
			for {
				s.space()
				if s.tag("trailer") {
					text = string(data[s.at:])
					break
				}
				if _, number := s.number(); number || s.tag("n") || s.tag("f") {
					continue
				}
				return false
			}
		} else {
			// An xref stream stores its trailer fields in the object dictionary.
			text = string(data[s.at:])
			if _, _, err := model.ParseObjectAttributes(&text); err != nil {
				return false
			}
		}
		object, err := model.ParseObject(context.Background(), &text, 0, 256)
		dict, dictionary := object.(types.Dict)
		if err != nil || !dictionary {
			return false
		}
		if _, declared := dict["Encrypt"]; declared {
			return true
		}
		previous, exists := dict["Prev"].(types.Integer)
		offset, ok = int64(previous), exists
	}
	return false
}

// extractPDF reads each page in order. OCR is not available.
func extractPDF(data []byte) (lines *Lines, err error) {
	// A parser fault is a malformed file, not a worker failure.
	defer func() {
		if recover() != nil {
			lines, err = nil, ErrInvalidPDF
		}
	}()
	noPDFConfig()
	configuration := model.NewDefaultConfiguration()
	configuration.ValidationMode = model.ValidationRelaxed
	loaded, err := pdfcpu.Read(context.Background(), bytes.NewReader(data), configuration)
	if err != nil || loaded.Encrypt != nil || declaresPDFEncryption(data) {
		return nil, ErrInvalidPDF
	}
	document := pdfDocument{loaded, data}
	pages := document.pages()
	if len(pages) == 0 {
		return nil, ErrInvalidPDF
	}
	lines = &Lines{}
	if err := lines.push("", "Warning: PDF content order does not reproduce visual layout. OCR is disabled."); err != nil {
		return nil, err
	}
	// Pages can share one stream, so the total text has a budget too.
	budget := MaxMemberBytes
	for i, page := range pages {
		text, err := document.pageText(page, &budget)
		if err != nil {
			return nil, err
		}
		if err := lines.section(fmt.Sprintf("--- Page %d ---", i+1)); err != nil {
			return nil, err
		}
		if strings.TrimSpace(text) == "" {
			text = "No extractable text. OCR is disabled."
		} else {
			text = strings.Trim(text, "\r\n")
		}
		for _, part := range []string{"\n", text, "\n"} {
			if err := lines.push("", part); err != nil {
				return nil, err
			}
		}
	}
	return lines, nil
}
