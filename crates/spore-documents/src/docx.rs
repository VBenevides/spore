use crate::{
    Error, Lines, Package,
    xml::{self, Child, Node},
};
use std::collections::{BTreeMap, BTreeSet};

type Parts = BTreeMap<String, Node>;
struct Section<'a> {
    blocks: Vec<&'a Node>,
    properties: Option<&'a Node>,
}

fn load_parts(package: &Package) -> Result<Parts, Error> {
    let mut parts = Parts::new();
    for (path, bytes) in &package.members {
        if path.ends_with(".xml") || path.ends_with(".rels") {
            parts.insert(path.clone(), xml::parse(bytes)?);
        }
    }
    Ok(parts)
}

fn split_sections(body: &Node) -> Vec<Section<'_>> {
    let mut sections = Vec::new();
    let mut blocks = Vec::new();
    let mut final_properties = None;
    for node in body.elements() {
        if node.name == "sectPr" {
            final_properties = Some(node);
            continue;
        }
        blocks.push(node);
        if let Some(properties) = node.child("pPr").and_then(|p| p.child("sectPr")) {
            sections.push(Section {
                blocks: std::mem::take(&mut blocks),
                properties: Some(properties),
            });
        }
    }
    if !blocks.is_empty() || final_properties.is_some() || sections.is_empty() {
        sections.push(Section {
            blocks,
            properties: final_properties,
        });
    }
    sections
}

fn render_notes(
    parts: &Parts,
    lines: &mut Lines,
    used: &mut BTreeSet<String>,
) -> Result<(), Error> {
    for (root, label) in [
        ("footnotes", "Footnotes"),
        ("endnotes", "Endnotes"),
        ("comments", "Comments"),
    ] {
        let mut heading = false;
        for (path, node) in parts {
            if node.name != root {
                continue;
            }
            if !heading {
                lines.section(&format!("## {label}"))?;
                heading = true;
            }
            used.insert(path.clone());
            for (i, entry) in node.elements().enumerate() {
                let reference = format!(
                    "{path} entry {} {} id={}",
                    i + 1,
                    entry.name,
                    entry.attr("id")
                );
                lines.section(&format!(
                    "### {reference} | author={} | date={}",
                    quoted(entry.attr("author")),
                    quoted(entry.attr("date"))
                ))?;
                let mut p = 0;
                render_block(entry, lines, &reference, &mut p)?;
            }
        }
    }
    Ok(())
}

fn render_revisions(parts: &Parts, lines: &mut Lines) -> Result<(), Error> {
    let mut revisions = Vec::new();
    for (path, node) in parts {
        collect_revisions(node, path, &mut Vec::new(), &mut revisions);
    }
    if !revisions.is_empty() {
        lines.section("## Revisions")?;
    }
    for (index, (path, source, node)) in revisions.into_iter().enumerate() {
        lines.push(
            "",
            &format!(
                "### Revision {} | part={} | anchor={} | type={} | id={} | author={} | date={}",
                index + 1,
                quoted(path),
                quoted(&source),
                node.name,
                quoted(node.attr("id")),
                quoted(node.attr("author")),
                quoted(node.attr("date"))
            ),
        )?;
        let text = inline(node);
        lines.push(
            "",
            if text.is_empty() {
                "Property or structural revision. No textual payload."
            } else {
                &text
            },
        )?;
    }
    Ok(())
}

pub(crate) fn extract(bytes: &[u8]) -> Result<Lines, Error> {
    let package = Package::open(bytes)?;
    let parts = load_parts(&package)?;
    let main = parts.get("word/document.xml").ok_or(Error::InvalidDocx)?;
    let body = main.child("body").ok_or(Error::InvalidDocx)?;
    let sections = split_sections(body);
    let rels = relationships(&parts, "word/_rels/document.xml.rels")?;
    let even_headers = parts
        .values()
        .any(|n| n.name == "settings" && n.child("evenAndOddHeaders").is_some_and(enabled));
    let mut lines = Lines::default();
    lines.push("", "Warning: DOCX page markers report stored boundaries, not verified Word pagination. Images and external relationships remain inert.")?;
    if !has_text(body) {
        lines.push(
            "",
            "Body: no extractable text. Image interpretation and OCR are disabled.",
        )?;
    }
    let mut headers = BTreeMap::new();
    let mut footers = BTreeMap::new();
    let mut used = BTreeSet::from(["word/document.xml".to_owned()]);
    let mut paragraph = 0usize;
    let mut reported_page = 0usize;
    for (index, section) in sections.iter().enumerate() {
        let section_id = index + 1;
        let first_header = section
            .properties
            .and_then(|p| p.child("titlePg"))
            .is_some_and(enabled);
        if let Some(properties) = section.properties {
            for node in properties.elements() {
                let target = match node.name.as_str() {
                    "headerReference" => &mut headers,
                    "footerReference" => &mut footers,
                    _ => continue,
                };
                let kind = if node.attr("type").is_empty() {
                    "default"
                } else {
                    node.attr("type")
                };
                let (path, external) = rels.get(node.attr("id")).ok_or(Error::InvalidDocx)?;
                if *external {
                    return Err(Error::InvalidDocx);
                }
                if !parts.contains_key(path) {
                    return Err(Error::InvalidDocx);
                }
                target.insert(kind.to_owned(), path.clone());
            }
        }
        let mut block_lines = Lines::default();
        for node in &section.blocks {
            render_block(
                node,
                &mut block_lines,
                &format!("section {section_id}"),
                &mut paragraph,
            )?;
        }
        let has_pages = block_lines.0.iter().any(|line| line.contains('\u{000c}'));
        if !has_pages {
            lines.section(&format!("--- Section {section_id} ---"))?;
            lines.push("", "\n")?;
            lines.push("", "Pagination unavailable or unreliable: headers and footers are listed by section and variant.")?;
            for (label, variants) in [("Header", &headers), ("Footer", &footers)] {
                for (kind, path) in variants {
                    render_part(
                        path,
                        &format!("section {section_id} {label} {kind}"),
                        &parts,
                        &mut lines,
                        &mut used,
                    )?;
                }
            }
            for row in block_lines.0 {
                lines.push("", &format!("{row}\n"))?;
            }
        } else {
            reported_page += 1;
            let mut local_page = 1usize;
            emit_page_headers(
                &headers,
                &parts,
                &mut lines,
                &mut used,
                (section_id, reported_page, local_page),
                first_header,
                even_headers,
            )?;
            for row in block_lines.0 {
                if row.is_empty() {
                    lines.push("", "\n")?;
                    continue;
                }
                let chunks: Vec<_> = row.split('\u{000c}').collect();
                for (i, chunk) in chunks.iter().enumerate() {
                    if i > 0 {
                        emit_variant(
                            &footers,
                            &parts,
                            &mut lines,
                            &mut used,
                            (section_id, reported_page, local_page),
                            first_header,
                            even_headers,
                            "footer",
                        )?;
                        reported_page += 1;
                        local_page += 1;
                        emit_page_headers(
                            &headers,
                            &parts,
                            &mut lines,
                            &mut used,
                            (section_id, reported_page, local_page),
                            first_header,
                            even_headers,
                        )?;
                    }
                    if !chunk.is_empty() {
                        lines.push("", chunk)?;
                    }
                }
            }
            emit_variant(
                &footers,
                &parts,
                &mut lines,
                &mut used,
                (section_id, reported_page, local_page),
                first_header,
                even_headers,
                "footer",
            )?;
            // Preserve variants that are defined but not selected on the reported pages.
            for (label, variants) in [("header", &headers), ("footer", &footers)] {
                for (kind, path) in variants {
                    if !used.contains(path) {
                        render_part(
                            path,
                            &format!("section {section_id} unused {label} variant {kind}"),
                            &parts,
                            &mut lines,
                            &mut used,
                        )?;
                    }
                }
            }
        }
    }
    // Notes, comments, and revisions belong at the end, with source anchors.
    render_notes(&parts, &mut lines, &mut used)?;
    render_revisions(&parts, &mut lines)?;
    // Preserve orphan headers and other Word textual XML parts with explicit labels.
    for (path, node) in &parts {
        if !used.contains(path)
            && has_text(node)
            && path.starts_with("word/")
            && !path.ends_with(".rels")
        {
            render_part(
                path,
                &format!("additional textual part {path}"),
                &parts,
                &mut lines,
                &mut used,
            )?;
        }
    }
    for (id, (path, external)) in &rels {
        if !external && !package.members.contains_key(path) {
            return Err(Error::InvalidDocx);
        }
        if *external {
            lines.push(
                "",
                &format!("External relationship {} was not fetched.", quoted(id)),
            )?;
        }
    }
    Ok(lines)
}

fn enabled(node: &Node) -> bool {
    !matches!(node.attr("val"), "0" | "false" | "off")
}
fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}
fn has_text(node: &Node) -> bool {
    if matches!(
        node.name.as_str(),
        "t" | "delText" | "instrText" | "delInstrText"
    ) {
        node.children
            .iter()
            .any(|c| matches!(c,Child::Text(t) if !t.is_empty()))
    } else {
        node.elements().any(has_text)
    }
}
fn inline(node: &Node) -> String {
    let mut text = String::new();
    inline_into(node, &mut text);
    text
}
fn inline_into(node: &Node, text: &mut String) {
    match node.name.as_str() {
        "tab" => {
            text.push('\t');
            return;
        }
        "br" => {
            text.push(if node.attr("type") == "page" {
                '\u{000c}'
            } else {
                '\n'
            });
            return;
        }
        "lastRenderedPageBreak" => {
            text.push('\u{000c}');
            return;
        }
        "cr" => {
            text.push('\n');
            return;
        }
        "noBreakHyphen" => {
            text.push('\u{2011}');
            return;
        }
        "softHyphen" => {
            text.push('\u{00ad}');
            return;
        }
        "footnoteReference" | "endnoteReference" | "commentReference" | "commentRangeStart"
        | "commentRangeEnd" => {
            text.push_str(&format!("[{} id={}]", node.name, node.attr("id")));
            return;
        }
        "sym" => {
            text.push_str(&format!(
                "[symbol font={} char={}]",
                quoted(node.attr("font")),
                quoted(node.attr("char"))
            ));
            return;
        }
        _ => {}
    }
    let revision = matches!(node.name.as_str(), "ins" | "del" | "moveFrom" | "moveTo");
    if revision {
        text.push_str(&format!("[{} id={}]", node.name, node.attr("id")));
    }
    for child in &node.children {
        match child {
            Child::Text(t)
                if matches!(
                    node.name.as_str(),
                    "t" | "delText" | "instrText" | "delInstrText"
                ) =>
            {
                text.push_str(t)
            }
            Child::Element(n) => {
                if n.name == "txbxContent" {
                    text.push_str("[text box]\n");
                }
                if n.name == "p" && !text.is_empty() {
                    text.push('\n');
                }
                inline_into(n, text);
            }
            _ => {}
        }
    }
    if revision {
        text.push_str(&format!("[/{name}]", name = node.name));
    }
}

fn render_block(
    node: &Node,
    lines: &mut Lines,
    source: &str,
    paragraph: &mut usize,
) -> Result<(), Error> {
    match node.name.as_str() {
        "p" => {
            *paragraph += 1;
            let mut text = inline(node);
            if node
                .child("pPr")
                .and_then(|p| p.child("pageBreakBefore"))
                .is_some_and(enabled)
            {
                text.insert(0, '\u{000c}');
            }
            lines.push(
                "",
                if text.is_empty() {
                    "(empty paragraph)"
                } else {
                    &text
                },
            )?;
            lines.push("", "\n")?;
        }
        "tbl" => {
            lines.push("", "Table start")?;
            for (row_index, row) in node.elements().filter(|n| n.name == "tr").enumerate() {
                for (cell_index, cell) in row.elements().filter(|n| n.name == "tc").enumerate() {
                    let cell_source = format!(
                        "{source} table row {} cell {}",
                        row_index + 1,
                        cell_index + 1
                    );
                    let properties = cell.child("tcPr");
                    let span = properties
                        .and_then(|p| p.child("gridSpan"))
                        .map(|p| p.attr("val"))
                        .unwrap_or("1");
                    let merge = properties
                        .and_then(|p| p.child("vMerge"))
                        .map(|p| {
                            if p.attr("val").is_empty() {
                                "continue"
                            } else {
                                p.attr("val")
                            }
                        })
                        .unwrap_or("none");
                    lines.push(
                        "",
                        &format!(
                            "Cell: row {}, cell {}, gridSpan={span}, verticalMerge={merge}",
                            row_index + 1,
                            cell_index + 1
                        ),
                    )?;
                    for block in cell.elements().filter(|n| n.name != "tcPr") {
                        render_block(block, lines, &cell_source, paragraph)?;
                    }
                }
            }
            lines.push("", "Table end")?;
        }
        _ => {
            for child in node.elements() {
                render_block(child, lines, source, paragraph)?;
            }
        }
    }
    Ok(())
}

fn render_part(
    path: &str,
    source: &str,
    parts: &Parts,
    lines: &mut Lines,
    used: &mut BTreeSet<String>,
) -> Result<(), Error> {
    let node = parts.get(path).ok_or(Error::InvalidDocx)?;
    used.insert(path.to_owned());
    lines.push("", &format!("### {source} | part={}", quoted(path)))?;
    let mut p = 0;
    render_block(node, lines, source, &mut p)
}

fn emit_page_headers(
    headers: &BTreeMap<String, String>,
    parts: &Parts,
    lines: &mut Lines,
    used: &mut BTreeSet<String>,
    page: (usize, usize, usize),
    first: bool,
    even: bool,
) -> Result<(), Error> {
    lines.section(&format!("--- Page {} ---", page.1))?;
    lines.push("", "\n")?;
    emit_variant(headers, parts, lines, used, page, first, even, "header")
}
#[allow(clippy::too_many_arguments)]
fn emit_variant(
    variants: &BTreeMap<String, String>,
    parts: &Parts,
    lines: &mut Lines,
    used: &mut BTreeSet<String>,
    page: (usize, usize, usize),
    first: bool,
    even: bool,
    label: &str,
) -> Result<(), Error> {
    let kind = if first && page.2 == 1 {
        "first"
    } else if even && page.1.is_multiple_of(2) {
        "even"
    } else {
        "default"
    };
    if let Some(path) = variants.get(kind) {
        render_part(
            path,
            &format!("section {} reported-page {} {label} {kind}", page.0, page.1),
            parts,
            lines,
            used,
        )?;
    }
    Ok(())
}

fn relationships(parts: &Parts, path: &str) -> Result<BTreeMap<String, (String, bool)>, Error> {
    let mut result = BTreeMap::new();
    if let Some(rels) = parts.get(path) {
        for rel in rels.elements() {
            let external = rel.attr("TargetMode") == "External";
            let target = if external {
                rel.attr("Target").to_owned()
            } else {
                resolve_target(rel.attr("Target"))?
            };
            if result
                .insert(rel.attr("Id").to_owned(), (target, external))
                .is_some()
            {
                return Err(Error::InvalidDocx);
            }
        }
    }
    Ok(result)
}
fn resolve_target(target: &str) -> Result<String, Error> {
    if target.contains('\\') || target.contains(':') {
        return Err(Error::InvalidDocx);
    }
    let mut components = if target.starts_with('/') {
        Vec::new()
    } else {
        vec!["word"]
    };
    for item in target.split('/') {
        match item {
            "" | "." => {}
            ".." => {
                components.pop().ok_or(Error::InvalidDocx)?;
            }
            _ => components.push(item),
        }
    }
    if components.is_empty() {
        return Err(Error::InvalidDocx);
    }
    Ok(components.join("/"))
}
fn collect_revisions<'a>(
    node: &'a Node,
    path: &'a str,
    trail: &mut Vec<usize>,
    result: &mut Vec<(&'a str, String, &'a Node)>,
) {
    if matches!(node.name.as_str(), "ins" | "del" | "moveFrom" | "moveTo")
        || node.name.ends_with("PrChange")
    {
        result.push((path, format!("{trail:?}"), node));
    }
    for (i, child) in node.elements().enumerate() {
        trail.push(i);
        collect_revisions(child, path, trail, result);
        trail.pop();
    }
}
