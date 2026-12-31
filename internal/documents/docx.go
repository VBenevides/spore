package documents

import (
	"fmt"
	"maps"
	"slices"
	"strconv"
	"strings"
)

type relationship struct {
	path     string
	external bool
}

type section struct {
	blocks     []*node
	properties *node
}

// page is the position inside one paged section.
type page struct {
	section, reported, local int
	firstHeader              bool
}

type docx struct {
	parts            map[string]*node
	paths            []string // Sorted part paths.
	evenHeaders      bool
	lines            Lines
	headers, footers map[string]string
	used             map[string]bool
	paragraph        int
	reportedPage     int
}

func splitSections(body *node) []section {
	var sections []section
	var blocks []*node
	var last *node
	for _, n := range body.elements() {
		if n.name == "sectPr" {
			last = n
			continue
		}
		blocks = append(blocks, n)
		if p := n.child("pPr"); p != nil && p.child("sectPr") != nil {
			sections = append(sections, section{blocks, p.child("sectPr")})
			blocks = nil
		}
	}
	if len(blocks) > 0 || last != nil || len(sections) == 0 {
		sections = append(sections, section{blocks, last})
	}
	return sections
}

func enabled(n *node) bool {
	if n == nil {
		return false
	}
	v := n.attr("val")
	return v != "0" && v != "false" && v != "off"
}

var literalElements = map[string]bool{"t": true, "delText": true, "instrText": true, "delInstrText": true}
var revisionElements = map[string]bool{"ins": true, "del": true, "moveFrom": true, "moveTo": true}

func hasText(n *node) bool {
	for _, child := range n.children {
		if literalElements[n.name] {
			if child.name == "" && child.text != "" {
				return true
			}
		} else if child.name != "" && hasText(child) {
			return true
		}
	}
	return false
}

// leafText is the text of an element that has no rendered children.
func leafText(n *node) (string, bool) {
	switch n.name {
	case "tab":
		return "\t", true
	case "br":
		if n.attr("type") == "page" {
			return "\f", true
		}
		return "\n", true
	case "cr":
		return "\n", true
	case "lastRenderedPageBreak":
		return "\f", true
	case "noBreakHyphen":
		return "\u2011", true
	case "softHyphen":
		return "\u00ad", true
	case "footnoteReference", "endnoteReference", "commentReference", "commentRangeStart", "commentRangeEnd":
		return "[" + n.name + " id=" + n.attr("id") + "]", true
	case "sym":
		return "[symbol font=" + quoted(n.attr("font")) + " char=" + quoted(n.attr("char")) + "]", true
	}
	return "", false
}

func inline(n *node) string {
	var text strings.Builder
	inlineInto(n, &text)
	return text.String()
}

func inlineInto(n *node, text *strings.Builder) {
	if leaf, ok := leafText(n); ok {
		text.WriteString(leaf)
		return
	}
	revision := revisionElements[n.name]
	if revision {
		text.WriteString("[" + n.name + " id=" + n.attr("id") + "]")
	}
	for _, child := range n.children {
		if child.name == "" {
			if literalElements[n.name] {
				text.WriteString(child.text)
			}
		} else {
			if child.name == "txbxContent" {
				text.WriteString("[text box]\n")
			}
			if child.name == "p" && text.Len() > 0 {
				text.WriteByte('\n')
			}
			inlineInto(child, text)
		}
		// Nested revisions can repeat text. The row budget fails anyway.
		if text.Len() > MaxExpandedBytes {
			return
		}
	}
	if revision {
		text.WriteString("[/" + n.name + "]")
	}
}

func renderBlock(n *node, lines *Lines, source string, paragraph *int) error {
	switch n.name {
	case "p":
		*paragraph++
		text := inline(n)
		if p := n.child("pPr"); p != nil && enabled(p.child("pageBreakBefore")) {
			text = "\f" + text
		}
		if text == "" {
			text = "(empty paragraph)"
		}
		if err := lines.push("", text); err != nil {
			return err
		}
		return lines.push("", "\n")
	case "tbl":
		return renderTable(n, lines, source, paragraph)
	}
	for _, child := range n.elements() {
		if err := renderBlock(child, lines, source, paragraph); err != nil {
			return err
		}
	}
	return nil
}

func named(n *node, name string) []*node {
	var found []*node
	for _, child := range n.children {
		if child.name == name {
			found = append(found, child)
		}
	}
	return found
}

func renderTable(n *node, lines *Lines, source string, paragraph *int) error {
	if err := lines.push("", "Table start"); err != nil {
		return err
	}
	for r, row := range named(n, "tr") {
		for c, cell := range named(row, "tc") {
			span, merge := "1", "none"
			if properties := cell.child("tcPr"); properties != nil {
				if g := properties.child("gridSpan"); g != nil {
					span = g.attr("val")
				}
				if m := properties.child("vMerge"); m != nil {
					if merge = m.attr("val"); merge == "" {
						merge = "continue"
					}
				}
			}
			if err := lines.push("", fmt.Sprintf("Cell: row %d, cell %d, gridSpan=%s, verticalMerge=%s", r+1, c+1, span, merge)); err != nil {
				return err
			}
			cellSource := fmt.Sprintf("%s table row %d cell %d", source, r+1, c+1)
			for _, block := range cell.elements() {
				if block.name != "tcPr" {
					if err := renderBlock(block, lines, cellSource, paragraph); err != nil {
						return err
					}
				}
			}
		}
	}
	return lines.push("", "Table end")
}

func (d *docx) renderPart(path, source string) error {
	part, ok := d.parts[path]
	if !ok {
		return ErrInvalidDocx
	}
	d.used[path] = true
	if err := d.lines.push("", "### "+source+" | part="+quoted(path)); err != nil {
		return err
	}
	paragraph := 0
	return renderBlock(part, &d.lines, source, &paragraph)
}

// collectVariants records the header and footer parts that a section selects.
func (d *docx) collectVariants(properties *node, rels map[string]relationship) error {
	for _, n := range properties.elements() {
		var target map[string]string
		switch n.name {
		case "headerReference":
			target = d.headers
		case "footerReference":
			target = d.footers
		default:
			continue
		}
		kind := n.attr("type")
		if kind == "" {
			kind = "default"
		}
		rel, ok := rels[n.attr("id")]
		if !ok || rel.external || d.parts[rel.path] == nil {
			return ErrInvalidDocx
		}
		target[kind] = rel.path
	}
	return nil
}

type variantSet struct {
	label string
	paths map[string]string
}

func (d *docx) variants(header, footer string) []variantSet {
	return []variantSet{{header, d.headers}, {footer, d.footers}}
}

func (d *docx) emitPageHeaders(p page) error {
	if err := d.lines.section(fmt.Sprintf("--- Page %d ---", p.reported)); err != nil {
		return err
	}
	if err := d.lines.push("", "\n"); err != nil {
		return err
	}
	return d.emitVariant(p, "header", d.headers)
}

func (d *docx) emitVariant(p page, label string, variants map[string]string) error {
	kind := "default"
	if p.firstHeader && p.local == 1 {
		kind = "first"
	} else if d.evenHeaders && p.reported%2 == 0 {
		kind = "even"
	}
	path, ok := variants[kind]
	if !ok {
		return nil
	}
	return d.renderPart(path, fmt.Sprintf("section %d reported-page %d %s %s", p.section, p.reported, label, kind))
}

func (d *docx) renderPaged(id int, firstHeader bool, rows []string) error {
	d.reportedPage++
	p := page{id, d.reportedPage, 1, firstHeader}
	if err := d.emitPageHeaders(p); err != nil {
		return err
	}
	for _, row := range rows {
		if row == "" {
			if err := d.lines.push("", "\n"); err != nil {
				return err
			}
			continue
		}
		// A page marker starts a new page.
		for i, chunk := range strings.Split(row, "\f") {
			if i > 0 {
				if err := d.emitVariant(p, "footer", d.footers); err != nil {
					return err
				}
				d.reportedPage++
				p.reported = d.reportedPage
				p.local++
				if err := d.emitPageHeaders(p); err != nil {
					return err
				}
			}
			if chunk != "" {
				if err := d.lines.push("", chunk); err != nil {
					return err
				}
			}
		}
	}
	if err := d.emitVariant(p, "footer", d.footers); err != nil {
		return err
	}
	// Variants that no reported page selected are kept.
	for _, set := range d.variants("header", "footer") {
		for _, kind := range slices.Sorted(maps.Keys(set.paths)) {
			if !d.used[set.paths[kind]] {
				if err := d.renderPart(set.paths[kind], fmt.Sprintf("section %d unused %s variant %s", id, set.label, kind)); err != nil {
					return err
				}
			}
		}
	}
	return nil
}

func (d *docx) renderUnpaged(id int, rows []string) error {
	if err := d.lines.section(fmt.Sprintf("--- Section %d ---", id)); err != nil {
		return err
	}
	if err := d.lines.push("", "\n"); err != nil {
		return err
	}
	if err := d.lines.push("", "Pagination unavailable or unreliable: headers and footers are listed by section and variant."); err != nil {
		return err
	}
	for _, set := range d.variants("Header", "Footer") {
		for _, kind := range slices.Sorted(maps.Keys(set.paths)) {
			if err := d.renderPart(set.paths[kind], fmt.Sprintf("section %d %s %s", id, set.label, kind)); err != nil {
				return err
			}
		}
	}
	for _, row := range rows {
		if err := d.lines.push("", row+"\n"); err != nil {
			return err
		}
	}
	return nil
}

func (d *docx) renderSection(id int, s section, rels map[string]relationship) error {
	firstHeader := false
	if s.properties != nil {
		firstHeader = enabled(s.properties.child("titlePg"))
		if err := d.collectVariants(s.properties, rels); err != nil {
			return err
		}
	}
	var block Lines
	for _, n := range s.blocks {
		if err := renderBlock(n, &block, "section "+strconv.Itoa(id), &d.paragraph); err != nil {
			return err
		}
	}
	if slices.ContainsFunc(block.Rows, func(row string) bool { return strings.Contains(row, "\f") }) {
		return d.renderPaged(id, firstHeader, block.Rows)
	}
	return d.renderUnpaged(id, block.Rows)
}

func (d *docx) renderNotes() error {
	for _, kind := range [][2]string{{"footnotes", "Footnotes"}, {"endnotes", "Endnotes"}, {"comments", "Comments"}} {
		heading := false
		for _, path := range d.paths {
			part := d.parts[path]
			if part.name != kind[0] {
				continue
			}
			if !heading {
				if err := d.lines.section("## " + kind[1]); err != nil {
					return err
				}
				heading = true
			}
			d.used[path] = true
			for i, entry := range part.elements() {
				reference := fmt.Sprintf("%s entry %d %s id=%s", path, i+1, entry.name, entry.attr("id"))
				if err := d.lines.section(fmt.Sprintf("### %s | author=%s | date=%s", reference,
					quoted(entry.attr("author")), quoted(entry.attr("date")))); err != nil {
					return err
				}
				paragraph := 0
				if err := renderBlock(entry, &d.lines, reference, &paragraph); err != nil {
					return err
				}
			}
		}
	}
	return nil
}

func (d *docx) renderRevisions() error {
	index := 0
	var trail []string
	var walk func(path string, n *node) error
	walk = func(path string, n *node) error {
		if revisionElements[n.name] || strings.HasSuffix(n.name, "PrChange") {
			if index == 0 {
				if err := d.lines.section("## Revisions"); err != nil {
					return err
				}
			}
			index++
			if err := d.lines.push("", fmt.Sprintf("### Revision %d | part=%s | anchor=%s | type=%s | id=%s | author=%s | date=%s",
				index, quoted(path), quoted("["+strings.Join(trail, ", ")+"]"), n.name, quoted(n.attr("id")),
				quoted(n.attr("author")), quoted(n.attr("date")))); err != nil {
				return err
			}
			text := inline(n)
			if text == "" {
				text = "Property or structural revision. No textual payload."
			}
			if err := d.lines.push("", text); err != nil {
				return err
			}
		}
		for i, child := range n.elements() {
			trail = append(trail, strconv.Itoa(i))
			err := walk(path, child)
			trail = trail[:len(trail)-1]
			if err != nil {
				return err
			}
		}
		return nil
	}
	for _, path := range d.paths {
		if err := walk(path, d.parts[path]); err != nil {
			return err
		}
	}
	return nil
}

func resolveTarget(target string) (string, error) {
	if strings.ContainsAny(target, `\:`) {
		return "", ErrInvalidDocx
	}
	components := []string{"word"}
	if strings.HasPrefix(target, "/") {
		components = nil
	}
	for item := range strings.SplitSeq(target, "/") {
		switch item {
		case "", ".":
		case "..":
			if len(components) == 0 {
				return "", ErrInvalidDocx
			}
			components = components[:len(components)-1]
		default:
			components = append(components, item)
		}
	}
	if len(components) == 0 {
		return "", ErrInvalidDocx
	}
	return strings.Join(components, "/"), nil
}

func extractDocx(data []byte) (*Lines, error) {
	members, err := openPackage(data, zipLimits)
	if err != nil {
		return nil, err
	}
	d := &docx{parts: map[string]*node{}, headers: map[string]string{}, footers: map[string]string{},
		used: map[string]bool{"word/document.xml": true}}
	for _, path := range slices.Sorted(maps.Keys(members)) {
		if strings.HasSuffix(path, ".xml") || strings.HasSuffix(path, ".rels") {
			part, err := parseXML(members[path])
			if err != nil {
				return nil, err
			}
			d.parts[path] = part
			d.paths = append(d.paths, path)
		}
	}
	main := d.parts["word/document.xml"]
	if main == nil || main.child("body") == nil {
		return nil, ErrInvalidDocx
	}
	body := main.child("body")
	rels := map[string]relationship{}
	if part := d.parts["word/_rels/document.xml.rels"]; part != nil {
		for _, rel := range part.elements() {
			r := relationship{rel.attr("Target"), rel.attr("TargetMode") == "External"}
			if !r.external {
				if r.path, err = resolveTarget(r.path); err != nil {
					return nil, err
				}
			}
			if _, repeated := rels[rel.attr("Id")]; repeated {
				return nil, ErrInvalidDocx
			}
			rels[rel.attr("Id")] = r
		}
	}
	for _, part := range d.parts {
		if part.name == "settings" && enabled(part.child("evenAndOddHeaders")) {
			d.evenHeaders = true
		}
	}
	if err := d.lines.push("", "Warning: DOCX page markers report stored boundaries, not verified Word pagination. Images and external relationships remain inert."); err != nil {
		return nil, err
	}
	if !hasText(body) {
		if err := d.lines.push("", "Body: no extractable text. Image interpretation and OCR are disabled."); err != nil {
			return nil, err
		}
	}
	for i, s := range splitSections(body) {
		if err := d.renderSection(i+1, s, rels); err != nil {
			return nil, err
		}
	}
	// Notes, comments, and revisions are at the end, with source anchors.
	if err := d.renderNotes(); err != nil {
		return nil, err
	}
	if err := d.renderRevisions(); err != nil {
		return nil, err
	}
	// Other textual Word parts keep an explicit label.
	for _, path := range d.paths {
		if !d.used[path] && hasText(d.parts[path]) && strings.HasPrefix(path, "word/") && !strings.HasSuffix(path, ".rels") {
			if err := d.renderPart(path, "additional textual part "+path); err != nil {
				return nil, err
			}
		}
	}
	for _, id := range slices.Sorted(maps.Keys(rels)) {
		rel := rels[id]
		if _, ok := members[rel.path]; !rel.external && !ok {
			return nil, ErrInvalidDocx
		}
		if rel.external {
			if err := d.lines.push("", "External relationship "+quoted(id)+" was not fetched."); err != nil {
				return nil, err
			}
		}
	}
	return &d.lines, nil
}
