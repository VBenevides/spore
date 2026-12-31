package protocol

import (
	"bytes"
	"encoding/json/jsontext"
	"slices"
	"strings"
	"unsafe"
)

// member is one object member in the output.
type member struct {
	name       string
	start, end int
}

// orderer rewrites the output of json.Marshal into the wire form. That input is
// valid and compact, and its strings have the wire form already. Only the member
// order and some numbers differ, so no second parse is necessary.
type orderer struct {
	in, out, scratch []byte
	at               int
	members          []member
}

// stringEnd returns the position after the string that starts at the cursor.
func (o *orderer) stringEnd() int {
	for from := o.at + 1; ; {
		quote := from + bytes.IndexByte(o.in[from:], '"')
		escapes := 0
		for o.in[quote-1-escapes] == '\\' {
			escapes++
		}
		if escapes%2 == 0 {
			return quote + 1
		}
		from = quote + 1
	}
}

func (o *orderer) value(depth int) (err error) {
	switch kind := o.in[o.at]; kind {
	case '"':
		end := o.stringEnd()
		o.out = append(o.out, o.in[o.at:end]...)
		o.at = end
		return nil
	case 'n', 't', 'f':
		end := o.at + 4
		if kind == 'f' {
			end++
		}
		o.out = append(o.out, o.in[o.at:end]...)
		o.at = end
		return nil
	case '{', '[':
		if depth >= maxDepth {
			return errDepth
		}
		if kind == '{' {
			return o.object(depth)
		}
		o.out = append(o.out, '[')
		for o.at++; o.in[o.at] != ']'; {
			if o.in[o.at] == ',' {
				o.out = append(o.out, ',')
				o.at++
			}
			if err := o.value(depth + 1); err != nil {
				return err
			}
		}
		o.out = append(o.out, ']')
		o.at++
		return nil
	}
	end := o.at + 1
	for end < len(o.in) && o.in[end] != ',' && o.in[end] != ']' && o.in[end] != '}' {
		end++
	}
	o.out, err = appendNumber(o.out, string(o.in[o.at:end]))
	o.at = end
	return err
}

func (o *orderer) object(depth int) error {
	o.out = append(o.out, '{')
	body, base, ordered := len(o.out), len(o.members), true
	for o.at++; o.in[o.at] != '}'; {
		if o.in[o.at] == ',' {
			o.out = append(o.out, ',')
			o.at++
		}
		start, end := len(o.out), o.stringEnd()
		// The input does not change, so a name without escapes needs no copy.
		var name string
		if raw := o.in[o.at+1 : end-1]; bytes.IndexByte(raw, '\\') < 0 {
			name = unsafe.String(unsafe.SliceData(raw), len(raw))
		} else {
			unquoted, err := jsontext.AppendUnquote(nil, o.in[o.at:end])
			if err != nil {
				return err
			}
			name = string(unquoted)
		}
		o.out = append(append(o.out, o.in[o.at:end]...), ':')
		o.at = end + 1
		if err := o.value(depth + 1); err != nil {
			return err
		}
		if len(o.members) > base && o.members[len(o.members)-1].name > name {
			ordered = false
		}
		o.members = append(o.members, member{name, start, len(o.out)})
	}
	o.at++
	if !ordered {
		members := o.members[base:]
		slices.SortFunc(members, func(a, b member) int { return strings.Compare(a.name, b.name) })
		o.scratch = append(o.scratch[:0], o.out[body:]...)
		o.out = o.out[:body]
		for i, m := range members {
			if i > 0 {
				o.out = append(o.out, ',')
			}
			o.out = append(o.out, o.scratch[m.start-body:m.end-body]...)
		}
	}
	o.members = o.members[:base]
	o.out = append(o.out, '}')
	return nil
}

// order rewrites the output of json.Marshal into the wire form.
func order(data []byte) ([]byte, error) { return orderAt(data, 0) }

// orderAt is order for a value that depth containers enclose.
func orderAt(data []byte, depth int) ([]byte, error) {
	o := orderer{in: data, out: make([]byte, 0, len(data))}
	if err := o.value(depth); err != nil {
		return nil, err
	}
	return o.out, nil
}
