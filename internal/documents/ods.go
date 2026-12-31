package documents

import (
	"bytes"
	"encoding/xml"
	"io"
	"strconv"
	"strings"
)

const odsMimetype = "application/vnd.oasis.opendocument.spreadsheet"

const (
	odsRows    = 1_048_576
	odsColumns = 16_384
	odsSpaces  = 32_767
	// odsCells bounds the populated cells after repeats.
	odsCells = 4_000_000
)

// odsDense is the largest rectangle that one table can cover.
const odsDense = 100_000_000

type odsReader struct {
	x     sheetXML
	cdata bool // the last token was a CDATA section
	cells int  // populated cells of all sheets
	size  int  // bytes of their text
}

func newODSReader(data []byte) *odsReader {
	return &odsReader{x: newSheetXML(data)}
}

// next gives the next token. At the end it gives nil.
func (r *odsReader) next() (xml.Token, error) {
	token, raw, err := r.x.token()
	r.cdata = isCDATA(raw)
	if err == io.EOF {
		return nil, nil
	} else if err != nil {
		return nil, ErrInvalidSpreadsheet
	}
	return token, nil
}

// required gives a token that must exist.
func (r *odsReader) required() (xml.Token, error) {
	token, err := r.next()
	if token == nil && err == nil {
		err = ErrInvalidSpreadsheet
	}
	return token, err
}

func qualified(name xml.Name) string {
	if name.Space == "" {
		return name.Local
	}
	return name.Space + ":" + name.Local
}

func qualifiedAttribute(element xml.StartElement, name string) (string, bool) {
	for _, a := range element.Attr {
		if qualified(a.Name) == name {
			return a.Value, true
		}
	}
	return "", false
}

// skipElement moves past the end tag of an element.
func (r *odsReader) skipElement(element xml.StartElement) error {
	for depth := 0; ; {
		token, err := r.required()
		if err != nil {
			return err
		}
		switch v := token.(type) {
		case xml.StartElement:
			if v.Name == element.Name {
				depth++
			}
		case xml.EndElement:
			if v.Name == element.Name {
				if depth == 0 {
					return nil
				}
				depth--
			}
		}
	}
}

// encrypted looks for encryption data after the first file entry.
func odsEncrypted(manifest []byte) (bool, error) {
	r := newODSReader(manifest)
	entries := false
	for {
		token, err := r.next()
		if err != nil || token == nil {
			return false, err
		}
		if element, ok := token.(xml.StartElement); ok {
			switch qualified(element.Name) {
			case "manifest:file-entry":
				entries = true
			case "manifest:encryption-data":
				if entries {
					return true, nil
				}
			}
		}
	}
}

type odsTable struct {
	cells map[position]cell
}

// attributes gives the value, the formula, and reports a consumed end tag.
func (r *odsReader) value(element xml.StartElement) (cellValue, string, bool, error) {
	var value cellValue
	var formula string
	set, isString, isError := false, false, false
	for _, a := range element.Attr {
		switch key := qualified(a.Name); {
		case key == "office:value" && !set:
			n, ok := parseNumber(a.Value)
			if !ok {
				return value, "", false, ErrInvalidSpreadsheet
			}
			value, set = cellValue{kind: cellFloat, number: n}, true
		case (key == "office:string-value" || key == "office:date-value" || key == "office:time-value") && !set:
			kind := cellString
			switch key {
			case "office:date-value":
				kind = cellDateTimeISO
			case "office:time-value":
				kind = cellDurationISO
			}
			value, set = cellValue{kind: kind, text: a.Value}, true
		case key == "office:boolean-value" && !set:
			value, set = cellValue{kind: cellBool, flag: a.Value == "TRUE" || a.Value == "true"}, true
		case key == "office:value-type":
			if !set {
				isString = a.Value == "string"
			}
			isError = isError || a.Value == "error"
		case key == "calcext:value-type":
			isError = isError || a.Value == "error"
		case key == "table:formula":
			formula = a.Value
		}
	}
	textual := !set && isString || isError && value.kind == cellString && value.text == ""
	if !textual {
		if value.kind == cellString && isError {
			value = errorValue(value.text)
		}
		return value, formula, false, nil
	}
	var out strings.Builder
	first, spaces := true, 0
	for {
		token, err := r.required()
		if err != nil {
			return value, "", false, err
		}
		switch v := token.(type) {
		case xml.CharData:
			if !r.cdata {
				out.Write(v)
			}
		case xml.EndElement:
			if name := qualified(v.Name); name == "table:table-cell" || name == "table:covered-table-cell" {
				if isError {
					return errorValue(out.String()), formula, true, nil
				}
				return cellValue{kind: cellString, text: out.String()}, formula, true, nil
			}
		case xml.StartElement:
			switch qualified(v.Name) {
			case "office:annotation":
				for {
					token, err := r.required()
					if err != nil {
						return value, "", false, err
					}
					if end, ok := token.(xml.EndElement); ok && qualified(end.Name) == "office:annotation" {
						break
					}
				}
			case "text:p":
				if !first {
					out.WriteByte('\n')
				}
				first = false
			case "text:s":
				count := int64(1)
				if text, ok := qualifiedAttribute(v, "text:c"); ok {
					if count, err = strconv.ParseInt(text, 10, 32); err != nil {
						return value, "", false, ErrInvalidSpreadsheet
					}
				}
				n := min(int(max(count, 0)), odsSpaces-spaces)
				out.WriteString(strings.Repeat(" ", n))
				spaces += n
			case "text:tab":
				out.WriteByte('\t')
			case "text:line-break":
				out.WriteByte('\n')
			}
		}
		if out.Len() > MaxMemberBytes {
			return value, "", false, ErrOutputBudget
		}
	}
}

func errorValue(text string) cellValue {
	if text == "#GETTING_DATA" {
		text = "#DATA!"
	}
	return cellValue{kind: cellError, text: text}
}

func repeats(element xml.StartElement, name string) (int, error) {
	text, ok := qualifiedAttribute(element, name)
	if !ok {
		return 1, nil
	}
	n, err := strconv.ParseUint(strings.TrimPrefix(text, "+"), 10, 63)
	if err != nil {
		return 0, ErrInvalidSpreadsheet
	}
	if n > odsRows {
		return odsRows, nil
	}
	return int(n), nil
}

type odsCell struct {
	column, count int
	cell          cell
}

// row reads the cells of one row. Only cells and white space can occur.
func (r *odsReader) row() ([]odsCell, error) {
	var cells []odsCell
	column := 0
	for {
		token, err := r.required()
		if err != nil {
			return nil, err
		}
		switch v := token.(type) {
		case xml.CharData:
			if r.cdata || len(bytes.Trim(v, " \t\r\n")) != 0 {
				return nil, ErrInvalidSpreadsheet
			}
		case xml.EndElement:
			if qualified(v.Name) == "table:table-row" {
				return cells, nil
			}
			return nil, ErrInvalidSpreadsheet
		case xml.StartElement:
			if name := qualified(v.Name); name != "table:table-cell" && name != "table:covered-table-cell" {
				return nil, ErrInvalidSpreadsheet
			}
			count, err := repeats(v, "table:number-columns-repeated")
			if err != nil {
				return nil, err
			}
			value, formula, closed, err := r.value(v)
			if err != nil {
				return nil, err
			}
			count = min(count, odsColumns-column)
			if (value.kind != cellEmpty || formula != "") && count > 0 {
				cells = append(cells, odsCell{column, count, cell{value, formula, formula != ""}})
			}
			column += count
			if !closed {
				if err := r.skipElement(v); err != nil {
					return nil, err
				}
			}
		default:
			return nil, ErrInvalidSpreadsheet
		}
	}
}

// table reads the rows of one table and expands the repeats.
func (r *odsReader) table() (odsTable, error) {
	table := odsTable{cells: map[position]cell{}}
	row := 0
	// The corners of the values and of the formulas.
	var areas [2]*cellRange
	for {
		token, err := r.required()
		if err != nil {
			return table, err
		}
		if end, ok := token.(xml.EndElement); ok && qualified(end.Name) == "table:table" {
			for _, a := range areas {
				if a != nil && uint64(a.end.row-a.start.row+1)*uint64(a.end.column-a.start.column+1) > odsDense {
					return table, ErrInvalidSpreadsheet
				}
			}
			return table, nil
		}
		element, ok := token.(xml.StartElement)
		if !ok || qualified(element.Name) != "table:table-row" {
			continue
		}
		count, err := repeats(element, "table:number-rows-repeated")
		if err != nil {
			return table, err
		}
		count = min(count, odsRows-row)
		cells, err := r.row()
		if err != nil {
			return table, err
		}
		width := 0
		for _, c := range cells {
			width += c.count
		}
		if width > 0 && count > 0 {
			if count > odsDense/width {
				return table, ErrInvalidSpreadsheet
			}
			if count > (odsCells-r.cells)/width {
				return table, ErrOutputBudget
			}
			r.cells += width * count
			for _, c := range cells {
				size := len(c.cell.value.text) + len(c.cell.formula)
				if size > 0 && c.count*count > (MaxExpandedBytes-r.size)/size {
					return table, ErrOutputBudget
				}
				r.size += size * c.count * count
				for i, present := range []bool{c.cell.value.kind != cellEmpty, c.cell.hasFormula} {
					if !present {
						continue
					}
					first := position{uint32(row), uint32(c.column)}
					last := position{uint32(row + count - 1), uint32(c.column + c.count - 1)}
					if a := areas[i]; a != nil {
						first = position{min(a.start.row, first.row), min(a.start.column, first.column)}
						last = position{max(a.end.row, last.row), max(a.end.column, last.column)}
					}
					areas[i] = &cellRange{first, last}
				}
				for y := range count {
					for x := range c.count {
						table.cells[position{uint32(row + y), uint32(c.column + x)}] = c.cell
					}
				}
			}
		}
		row += count
	}
}

// namedExpressions accepts only names, without white space between them.
func (r *odsReader) namedExpressions() error {
	for {
		token, err := r.required()
		if err != nil {
			return err
		}
		var name string
		switch v := token.(type) {
		case xml.StartElement:
			name = qualified(v.Name)
		case xml.EndElement:
			name = qualified(v.Name)
			if name == "table:named-expressions" {
				return nil
			}
		}
		if name != "table:named-range" && name != "table:named-expression" {
			return ErrInvalidSpreadsheet
		}
	}
}

func odsSheets(content []byte) ([]sheet, error) {
	r := newODSReader(content)
	var sheets []sheet
	tables := map[string]odsTable{}
	hidden := map[string]bool{}
	style, styled := "", false
	for {
		token, err := r.next()
		if err != nil {
			return nil, err
		}
		if token == nil {
			break
		}
		element, ok := token.(xml.StartElement)
		if !ok {
			continue
		}
		switch qualified(element.Name) {
		case "style:style":
			style, styled = qualifiedAttribute(element, "style:name")
		case "style:table-properties":
			if !styled {
				break
			}
			display, ok := qualifiedAttribute(element, "table:display")
			if ok && display != "true" && display != "false" {
				return nil, ErrInvalidSpreadsheet
			}
			hidden[style] = display == "false"
		case "table:table":
			styleName, hasStyle := qualifiedAttribute(element, "table:style-name")
			name, ok := qualifiedAttribute(element, "table:name")
			if !ok {
				break
			}
			visibility := "visible"
			if hasStyle && hidden[styleName] {
				visibility = "hidden"
			}
			table, err := r.table()
			if err != nil {
				return nil, err
			}
			if len(sheets) >= MaxMembers {
				return nil, ErrInvalidSpreadsheet
			}
			// The last table of a repeated name is used.
			tables[name] = table
			sheets = append(sheets, sheet{name: name, visibility: visibility, kind: worksheet})
		case "table:named-expressions":
			if err := r.namedExpressions(); err != nil {
				return nil, err
			}
		}
	}
	for i := range sheets {
		cells := tables[sheets[i].name].cells
		sheets[i].read = func() (map[position]cell, []cellRange, error) { return cells, nil, nil }
	}
	return sheets, nil
}

func extractODS(data []byte) (*Lines, error) {
	members, err := openPackage(data, zipLimits)
	if err != nil {
		return nil, err
	}
	mimetype, content, manifest := members["mimetype"], members["content.xml"], members["META-INF/manifest.xml"]
	if !bytes.HasPrefix(mimetype, []byte(odsMimetype)) || content == nil || manifest == nil {
		return nil, ErrInvalidSpreadsheet
	}
	if encrypted, err := odsEncrypted(manifest); err != nil || encrypted {
		return nil, ErrInvalidSpreadsheet
	}
	sheets, err := odsSheets(content)
	if err != nil {
		return nil, err
	}
	return renderWorkbook(sheets, "Warning: merged-range metadata is unavailable through the ODS reader. Cell coordinates remain explicit.")
}
