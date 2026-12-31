package documents

import (
	"archive/zip"
	"bytes"
	"io"
	"io/fs"
	"strings"
	"unicode/utf8"
)

type zipBudget struct {
	count         int
	member, total uint64
}

var zipLimits = zipBudget{MaxMembers, MaxMemberBytes, MaxExpandedBytes}

func checkExpansion(size, total uint64, budget zipBudget) error {
	if size > budget.member {
		return ErrMemberBudget
	}
	if total > budget.total || size > budget.total-total {
		return ErrExpansionBudget
	}
	return nil
}

// openPackage reads the members into memory. Nothing goes to the file system.
func openPackage(data []byte, budget zipBudget) (map[string][]byte, error) {
	if err := CheckInputSize(int64(len(data))); err != nil {
		return nil, err
	}
	archive, err := zip.NewReader(bytes.NewReader(data), int64(len(data)))
	if err != nil {
		return nil, ErrInvalidPackage
	}
	if len(archive.File) > budget.count {
		return nil, ErrMemberCount
	}
	names, directories := map[string]bool{}, map[string]bool{}
	members := map[string][]byte{}
	var total uint64
	for _, file := range archive.File {
		plain := strings.TrimSuffix(file.Name, "/")
		if !utf8.ValidString(plain) || !safeMemberPath(plain) || names[plain] ||
			file.Mode()&fs.ModeSymlink != 0 || file.Flags&1 != 0 {
			return nil, ErrInvalidPackage
		}
		names[plain] = true
		// A file cannot also be a directory.
		for i := range len(plain) {
			if plain[i] == '/' {
				if _, isFile := members[plain[:i]]; isFile {
					return nil, ErrInvalidPackage
				}
				directories[plain[:i]] = true
			}
		}
		isDirectory := strings.HasSuffix(file.Name, "/")
		if !isDirectory && directories[plain] {
			return nil, ErrInvalidPackage
		}
		if err := checkExpansion(file.UncompressedSize64, total, budget); err != nil {
			return nil, err
		}
		if isDirectory {
			continue
		}
		reader, err := file.Open()
		if err != nil {
			return nil, ErrInvalidPackage
		}
		content, err := io.ReadAll(io.LimitReader(reader, int64(min(budget.member, budget.total-total))+1))
		if closeErr := reader.Close(); err != nil || closeErr != nil {
			return nil, ErrInvalidPackage
		}
		if err := checkExpansion(uint64(len(content)), total, budget); err != nil {
			return nil, err
		}
		if uint64(len(content)) != file.UncompressedSize64 {
			return nil, ErrInvalidPackage
		}
		total += uint64(len(content))
		if strings.HasSuffix(file.Name, ".xml") || strings.HasSuffix(file.Name, ".rels") {
			content = stripDeclaration(content)
			if err := validateXML(content); err != nil {
				return nil, err
			}
		}
		members[file.Name] = content
	}
	return members, nil
}

// safeMemberPath is relative with no empty, dot, drive, backslash, or NUL part.
func safeMemberPath(path string) bool {
	if path == "" || strings.ContainsAny(path, "\\:\x00") {
		return false
	}
	for part := range strings.SplitSeq(path, "/") {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	return true
}

func packageFormat(members map[string][]byte) (Format, error) {
	has := func(name string) bool { _, ok := members[name]; return ok }
	var found []Format
	for _, c := range []struct {
		format Format
		yes    bool
	}{{DOCX, has("word/document.xml")}, {XLSX, has("xl/workbook.xml")}, {XLSB, has("xl/workbook.bin")},
		{ODS, string(members["mimetype"]) == "application/vnd.oasis.opendocument.spreadsheet"}} {
		if c.yes {
			found = append(found, c.format)
		}
	}
	if len(found) != 1 {
		return "", ErrInvalidPackage
	}
	if found[0] == ODS && (!has("content.xml") || !has("META-INF/manifest.xml")) ||
		found[0] != ODS && (!has("[Content_Types].xml") || !has("_rels/.rels")) {
		return "", ErrInvalidPackage
	}
	return found[0], nil
}

// Detect reads the format from validated bytes. A file name never replaces the
// container check.
func Detect(data []byte) (Format, error) {
	if err := CheckInputSize(int64(len(data))); err != nil {
		return "", err
	}
	switch {
	case bytes.HasPrefix(data, []byte("%PDF-")):
		return PDF, nil
	case bytes.HasPrefix(data, []byte("PK\x03\x04")):
		members, err := openPackage(data, zipLimits)
		if err != nil {
			return "", err
		}
		return packageFormat(members)
	case bytes.HasPrefix(data, []byte(compoundMagic)):
		compound, err := openCompound(data)
		if err != nil {
			return "", ErrInvalidPackage
		}
		if compound.has("Workbook") || compound.has("Book") {
			return XLS, nil
		}
	}
	return "", ErrInvalidPackage
}
