package documents

// Text of legacy workbooks. The code page table is that of codepage 0.1.3,
// and the decoders follow the WHATWG rules of encoding_rs.

import (
	"strings"
	"unicode/utf8"

	textencoding "golang.org/x/text/encoding"
	"golang.org/x/text/encoding/charmap"
	"golang.org/x/text/encoding/japanese"
	"golang.org/x/text/encoding/korean"
	"golang.org/x/text/encoding/simplifiedchinese"
	"golang.org/x/text/encoding/traditionalchinese"
	"golang.org/x/text/encoding/unicode"
)

type codePage struct {
	decoder  textencoding.Encoding // nil is the replacement encoding
	wide     bool                  // UTF-16, where one byte is one character
	controls bool                  // undefined C1 bytes keep their value
	strict   bool                  // a replacement character is an error
	ascii    bool                  // only ASCII text is certain
	failed   bool                  // uncertain text was read
}

var codePages = func() map[uint16]codePage {
	out := map[uint16]codePage{}
	add := func(decoder textencoding.Encoding, ids ...uint16) {
		for _, id := range ids {
			out[id] = codePage{decoder: decoder}
		}
	}
	add(unicode.UTF8, 65001)
	for id, decoder := range map[uint16]textencoding.Encoding{
		1250: charmap.Windows1250, 1251: charmap.Windows1251, 1252: charmap.Windows1252,
		1253: charmap.Windows1253, 1254: charmap.Windows1254, 1255: charmap.Windows1255,
		1256: charmap.Windows1256, 1257: charmap.Windows1257, 1258: charmap.Windows1258,
		874: charmap.Windows874, 28591: charmap.Windows1252, 28599: charmap.Windows1254, 28601: charmap.Windows874,
	} {
		out[id] = codePage{decoder: decoder, controls: true}
	}
	add(simplifiedchinese.GBK, 936, 20936, 51936)
	add(japanese.ShiftJIS, 932)
	add(korean.EUCKR, 949, 20949, 51949)
	add(traditionalchinese.Big5, 950, 951)
	add(japanese.EUCJP, 20932)
	for id, decoder := range map[uint16]textencoding.Encoding{
		28592: charmap.ISO8859_2,
		28593: charmap.ISO8859_3,
		28594: charmap.ISO8859_4,
		28595: charmap.ISO8859_5,
		28596: charmap.ISO8859_6,
		28597: charmap.ISO8859_7,
		28598: charmap.ISO8859_8,
		38598: charmap.ISO8859_8I,
		28600: charmap.ISO8859_10,
		28603: charmap.ISO8859_13,
		28604: charmap.ISO8859_14,
		28605: charmap.ISO8859_15,
		28606: charmap.ISO8859_16,
	} {
		out[id] = codePage{decoder: decoder, controls: true}
	}
	add(charmap.KOI8R, 20866)
	add(charmap.KOI8U, 21866)
	add(simplifiedchinese.GB18030, 54936)
	add(japanese.ISO2022JP, 50220, 50221, 50222)
	add(charmap.CodePage866, 866)
	add(charmap.Macintosh, 10000)
	add(charmap.MacintoshCyrillic, 10007, 10017)
	add(nil, 50225, 50227, 52936)
	out[1200] = codePage{decoder: unicode.UTF16(unicode.LittleEndian, unicode.IgnoreBOM), wide: true}
	out[21010] = out[1200]
	out[1201] = codePage{decoder: unicode.UTF16(unicode.BigEndian, unicode.IgnoreBOM), wide: true}
	// These decoders do not agree with the Rust release on all bytes.
	for _, id := range []uint16{936, 20936, 51936, 932, 949, 20949, 51949, 950, 951, 20932, 54936, 50220, 50221, 50222, 1200, 21010, 1201} {
		page := out[id]
		page.strict = true
		out[id] = page
	}
	for _, id := range []uint16{54936, 50220, 50221, 50222} {
		page := out[id]
		page.ascii = true
		out[id] = page
	}
	return out
}()

func (p codePage) decode(data []byte) string {
	switch {
	case len(data) == 0:
		return ""
	case p.decoder == nil:
		return string(utf8.RuneError)
	}
	text, err := p.decoder.NewDecoder().Bytes(data)
	if err != nil {
		return strings.ToValidUTF8(string(data), string(utf8.RuneError))
	}
	if !p.controls {
		return string(text)
	}
	// These pages have one byte for each character.
	at := 0
	return strings.Map(func(r rune) rune {
		if b := data[at]; r == utf8.RuneError && b >= 0x80 && b <= 0x9f {
			r = rune(b)
		}
		at++
		return r
	}, string(text))
}

// uncertain reports text that this release may not decode as the Rust release
// did. Such text must not be shown.
func (p codePage) uncertain(text string) bool {
	// The shift and escape controls of ISO-2022 are not certain.
	if p.ascii && strings.ContainsFunc(text, func(r rune) bool { return r > '~' || r == 0x0e || r == 0x0f || r == 0x1b }) {
		return true
	}
	return p.strict && strings.ContainsRune(text, utf8.RuneError)
}

// read appends up to count characters and gives the characters and bytes used.
// wide is nil for the records that have no character width flag.
func (p *codePage) read(out *strings.Builder, data []byte, count int, wide *bool) (int, int) {
	switch {
	case wide == nil && !p.wide:
		n := min(len(data), count)
		text := p.decode(data[:n])
		p.failed = p.failed || p.uncertain(text)
		out.WriteString(text)
		return n, n
	case wide == nil || !*wide:
		n := min(len(data), count)
		for _, b := range data[:n] {
			out.WriteRune(rune(b))
		}
		return n, n
	}
	n := min(len(data)/2, count)
	out.WriteString(utf16Text(data[:2*n]))
	return n, 2 * n
}
