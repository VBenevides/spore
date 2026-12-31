package documents

// A reader of compound files (MS-CFB), which hold legacy XLS workbooks.

import (
	"encoding/binary"
	"strings"
	"unicode/utf16"
)

const (
	endOfChain = 0xfffffffe
	maxRegular = 0xfffffffa
)

type compoundEntry struct {
	start uint32
	size  uint64
}

type compound struct {
	data, mini   []byte
	sector       int
	fat, miniFat []uint32
	streams      map[string]compoundEntry // Root streams by upper case name.
}

func (c *compound) sectorAt(id uint32) ([]byte, error) {
	start := (int64(id) + 1) * int64(c.sector)
	if id > maxRegular || start >= int64(len(c.data)) {
		return nil, ErrInvalidPackage
	}
	return c.data[start:min(start+int64(c.sector), int64(len(c.data)))], nil
}

// chain joins the sectors of one stream. The table length bounds a loop.
func chain(start uint32, table []uint32, read func(uint32) ([]byte, error)) ([]byte, error) {
	var out []byte
	for id, steps := start, 0; id != endOfChain; id, steps = table[id], steps+1 {
		if int64(id) >= int64(len(table)) || steps >= len(table) || len(out) > MaxInputBytes {
			return nil, ErrInvalidPackage
		}
		part, err := read(id)
		if err != nil {
			return nil, err
		}
		out = append(out, part...)
	}
	return out, nil
}

func words(data []byte) []uint32 {
	out := make([]uint32, len(data)/4)
	for i := range out {
		out[i] = binary.LittleEndian.Uint32(data[i*4:])
	}
	return out
}

func openCompound(data []byte) (*compound, error) {
	if len(data) < 512 || string(data[:8]) != compoundMagic {
		return nil, ErrInvalidPackage
	}
	u32 := func(at int) uint32 { return binary.LittleEndian.Uint32(data[at:]) }
	shift := binary.LittleEndian.Uint16(data[30:])
	if shift != 9 && shift != 12 {
		return nil, ErrInvalidPackage
	}
	c := &compound{data: data, sector: 1 << shift, streams: map[string]compoundEntry{}}
	// The header and the DIFAT chain name the FAT sectors.
	ids := words(data[76:512])
	for next, steps := u32(68), 0; next <= maxRegular; steps++ {
		part, err := c.sectorAt(next)
		if err != nil || len(part) < c.sector || steps > len(data)/c.sector {
			return nil, ErrInvalidPackage
		}
		entries := words(part)
		ids, next = append(ids, entries[:len(entries)-1]...), entries[len(entries)-1]
	}
	for _, id := range ids {
		if id > maxRegular {
			continue
		}
		part, err := c.sectorAt(id)
		if err != nil || len(c.fat) > len(data)/4 {
			return nil, ErrInvalidPackage
		}
		c.fat = append(c.fat, words(part)...)
	}
	directory, err := chain(u32(48), c.fat, c.sectorAt)
	if err != nil || len(directory) < 128 {
		return nil, ErrInvalidPackage
	}
	type node struct {
		name               string
		kind               byte
		left, right, child uint32
		entry              compoundEntry
	}
	var nodes []node
	for at := 0; at+128 <= len(directory); at += 128 {
		raw := directory[at : at+128]
		length := min(int(binary.LittleEndian.Uint16(raw[64:])), 64)
		var name []uint16
		for i := 0; i+2 < length; i += 2 {
			name = append(name, binary.LittleEndian.Uint16(raw[i:]))
		}
		size := binary.LittleEndian.Uint64(raw[120:])
		if shift == 9 {
			size &= 0xffffffff
		}
		word := func(i int) uint32 { return binary.LittleEndian.Uint32(raw[i:]) }
		nodes = append(nodes, node{string(utf16.Decode(name)), raw[66], word(68), word(72), word(76),
			compoundEntry{word(116), size}})
	}
	if nodes[0].kind != 5 {
		return nil, ErrInvalidPackage
	}
	seen := make([]bool, len(nodes))
	pending := []uint32{nodes[0].child}
	for len(pending) > 0 {
		id := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if int64(id) >= int64(len(nodes)) || seen[id] {
			continue
		}
		seen[id] = true
		n := nodes[id]
		pending = append(pending, n.left, n.right)
		if n.kind == 2 {
			c.streams[strings.ToUpper(n.name)] = n.entry
		}
	}
	if start := u32(60); start <= maxRegular {
		table, err := chain(start, c.fat, c.sectorAt)
		if err != nil {
			return nil, err
		}
		c.miniFat = words(table)
	}
	if root := nodes[0].entry; root.start <= maxRegular {
		if c.mini, err = chain(root.start, c.fat, c.sectorAt); err != nil {
			return nil, err
		}
	}
	return c, nil
}

func (c *compound) has(name string) bool {
	_, ok := c.streams[strings.ToUpper(name)]
	return ok
}

// stream returns the content of a root stream.
func (c *compound) stream(name string) ([]byte, error) {
	entry, ok := c.streams[strings.ToUpper(name)]
	if !ok || entry.size > uint64(len(c.data)) {
		return nil, ErrInvalidPackage
	}
	var out []byte
	var err error
	switch {
	case entry.size == 0:
		return nil, nil
	case entry.size < 4096:
		out, err = chain(entry.start, c.miniFat, func(id uint32) ([]byte, error) {
			if int64(id)*64+64 > int64(len(c.mini)) {
				return nil, ErrInvalidPackage
			}
			return c.mini[id*64 : id*64+64], nil
		})
	default:
		out, err = chain(entry.start, c.fat, c.sectorAt)
	}
	if err != nil || uint64(len(out)) < entry.size {
		return nil, ErrInvalidPackage
	}
	return out[:entry.size], nil
}
