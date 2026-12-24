use crate::{Error, MAX_EXPANDED_BYTES, MAX_MEMBER_BYTES, MAX_MEMBERS, check_input_size};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Cursor, Read},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Format {
    Pdf,
    Docx,
    Xlsx,
    Xlsb,
    Xls,
    Ods,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Docx => "DOCX",
            Self::Xlsx => "XLSX-family",
            Self::Xlsb => "XLSB",
            Self::Xls => "XLS-family",
            Self::Ods => "ODS",
        }
    }
}

pub fn document_extension(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .is_some_and(|s| {
            matches!(
                s.to_ascii_lowercase().as_str(),
                "pdf" | "docx" | "xls" | "xlsx" | "xlsm" | "xlsb" | "xla" | "xlam" | "ods"
            )
        })
}

/// A cheap routing hint only. Full validation belongs in the worker.
pub fn looks_like_document(bytes: &[u8], path: &str) -> bool {
    document_extension(path)
        || bytes.starts_with(b"%PDF-")
        || bytes.starts_with(b"PK\x03\x04")
        || bytes.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1")
}

/// Validated expanded package members, never extracted to filesystem paths.
pub struct Package {
    pub members: BTreeMap<String, Vec<u8>>,
}

impl Package {
    pub fn open(bytes: &[u8]) -> Result<Self, Error> {
        Self::open_with_budgets(bytes, MAX_MEMBERS, MAX_MEMBER_BYTES, MAX_EXPANDED_BYTES)
    }

    fn open_with_budgets(
        bytes: &[u8],
        max_count: usize,
        max_member: u64,
        max_total: u64,
    ) -> Result<Self, Error> {
        check_input_size(bytes.len() as u64)?;
        let mut archive =
            zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| Error::InvalidPackage)?;
        if archive.len() > max_count {
            return Err(Error::MemberCount);
        }
        // ZipArchive indexes names and can hide duplicate central entries.
        // Count raw records too, without allocating or interpreting member payloads.
        let mut at = usize::try_from(archive.central_directory_start())
            .map_err(|_| Error::InvalidPackage)?;
        let mut raw_names = HashSet::new();
        let mut records = 0usize;
        while bytes.get(at..at.saturating_add(4)) == Some(b"PK\x01\x02") {
            let header = bytes
                .get(at..at.saturating_add(46))
                .ok_or(Error::InvalidPackage)?;
            let field = |n| u16::from_le_bytes([header[n], header[n + 1]]) as usize;
            let name_len = field(28);
            let end = at
                .checked_add(46 + name_len + field(30) + field(32))
                .ok_or(Error::InvalidPackage)?;
            let name = bytes
                .get(at + 46..at + 46 + name_len)
                .ok_or(Error::InvalidPackage)?;
            if end > bytes.len() || !raw_names.insert(name) {
                return Err(Error::InvalidPackage);
            }
            records += 1;
            if records > max_count {
                return Err(Error::MemberCount);
            }
            at = end;
        }
        if records != archive.len() {
            return Err(Error::InvalidPackage);
        }
        let mut names = HashSet::new();
        // Every proper ancestor path of every accepted name. A file whose path
        // is in this set would also be a directory, so it is a conflict.
        let mut directories: HashSet<String> = HashSet::new();
        let mut members = BTreeMap::new();
        let mut total = 0u64;
        for i in 0..archive.len() {
            let mut member = archive.by_index(i).map_err(|_| Error::InvalidPackage)?;
            let name = member
                .name()
                .map_err(|_| Error::InvalidPackage)?
                .into_owned();
            let plain = name.strip_suffix('/').unwrap_or(&name);
            if plain.is_empty()
                || plain.starts_with('/')
                || plain.contains('\\')
                || plain.contains(':')
                || plain.contains('\0')
                || plain
                    .split('/')
                    .any(|s| s.is_empty() || s == "." || s == "..")
                || !names.insert(plain.to_owned())
                || member.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000)
                || member.encrypted()
            {
                return Err(Error::InvalidPackage);
            }
            for ancestor in plain.match_indices('/').map(|(i, _)| &plain[..i]) {
                if members.contains_key(ancestor) {
                    return Err(Error::InvalidPackage);
                }
                if !directories.contains(ancestor) {
                    directories.insert(ancestor.to_owned());
                }
            }
            if !member.is_dir() && directories.contains(plain) {
                return Err(Error::InvalidPackage);
            }
            check_expansion(member.size(), total, max_member, max_total)?;
            if member.is_dir() {
                continue;
            }
            let mut data = Vec::new();
            (&mut member)
                .take(
                    max_member
                        .min(max_total.saturating_sub(total))
                        .saturating_add(1),
                )
                .read_to_end(&mut data)
                .map_err(|_| Error::InvalidPackage)?;
            check_expansion(data.len() as u64, total, max_member, max_total)?;
            if data.len() as u64 != member.size() {
                return Err(Error::InvalidPackage);
            }
            total += data.len() as u64;
            if name.ends_with(".xml") || name.ends_with(".rels") {
                validate_xml(&data)?;
            }
            members.insert(name, data);
        }
        Ok(Self { members })
    }

    pub fn format(&self) -> Result<Format, Error> {
        let m = &self.members;
        let candidates = [
            (Format::Docx, m.contains_key("word/document.xml")),
            (Format::Xlsx, m.contains_key("xl/workbook.xml")),
            (Format::Xlsb, m.contains_key("xl/workbook.bin")),
            (
                Format::Ods,
                m.get("mimetype")
                    .is_some_and(|s| s == b"application/vnd.oasis.opendocument.spreadsheet"),
            ),
        ];
        let found: Vec<_> = candidates
            .into_iter()
            .filter_map(|(f, yes)| yes.then_some(f))
            .collect();
        if found.len() != 1 {
            return Err(Error::InvalidPackage);
        }
        let format = found[0];
        if format == Format::Ods {
            if !m.contains_key("content.xml") || !m.contains_key("META-INF/manifest.xml") {
                return Err(Error::InvalidPackage);
            }
        } else if !m.contains_key("[Content_Types].xml") || !m.contains_key("_rels/.rels") {
            return Err(Error::InvalidPackage);
        }
        Ok(format)
    }
}

fn check_expansion(size: u64, total: u64, max_member: u64, max_total: u64) -> Result<(), Error> {
    if size > max_member {
        return Err(Error::MemberBudget);
    }
    if total.checked_add(size).is_none_or(|s| s > max_total) {
        return Err(Error::ExpansionBudget);
    }
    Ok(())
}

pub(crate) fn validate_xml(bytes: &[u8]) -> Result<(), Error> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut depth = 0usize;
    let mut roots = 0usize;
    loop {
        match reader.read_event().map_err(|_| Error::InvalidXml)? {
            Event::DocType(_) => return Err(Error::InvalidXml),
            Event::Start(e) => {
                if depth == 0 {
                    roots += 1;
                }
                depth += 1;
                if depth > 256 {
                    return Err(Error::InvalidXml);
                }
                for a in e.attributes() {
                    a.map_err(|_| Error::InvalidXml)?
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(|_| Error::InvalidXml)?;
                }
            }
            Event::Empty(e) => {
                if depth == 0 {
                    roots += 1;
                }
                for a in e.attributes() {
                    a.map_err(|_| Error::InvalidXml)?
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(|_| Error::InvalidXml)?;
                }
            }
            Event::End(_) => {
                depth = depth.checked_sub(1).ok_or(Error::InvalidXml)?;
            }
            Event::GeneralRef(r) => {
                if !matches!(r.as_ref(), "amp" | "lt" | "gt" | "apos" | "quot")
                    && r.resolve_char_ref()
                        .map_err(|_| Error::InvalidXml)?
                        .is_none()
                {
                    return Err(Error::InvalidXml);
                }
            }
            Event::Text(t) => {
                let text = t.xml10_content();
                if depth == 0 && !text.trim().is_empty() {
                    return Err(Error::InvalidXml);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if depth != 0 || roots != 1 {
        return Err(Error::InvalidXml);
    }
    Ok(())
}

/// Detect from validated bytes. Filename hints never replace container validation.
pub fn detect(bytes: &[u8]) -> Result<Format, Error> {
    check_input_size(bytes.len() as u64)?;
    if bytes.starts_with(b"%PDF-") {
        return Ok(Format::Pdf);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return Package::open(bytes)?.format();
    }
    if bytes.starts_with(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1") {
        let compound =
            cfb::CompoundFile::open(Cursor::new(bytes)).map_err(|_| Error::InvalidPackage)?;
        if compound.exists("/Workbook") || compound.exists("/Book") {
            return Ok(Format::Xls);
        }
    }
    Err(Error::InvalidPackage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip(parts: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in parts {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn input_and_expansion_boundaries_allow_equality() {
        assert_eq!(check_input_size(crate::MAX_INPUT_BYTES), Ok(()));
        assert_eq!(
            check_input_size(crate::MAX_INPUT_BYTES + 1),
            Err(Error::InputBudget)
        );
        assert_eq!(
            check_expansion(
                MAX_MEMBER_BYTES,
                MAX_EXPANDED_BYTES - MAX_MEMBER_BYTES,
                MAX_MEMBER_BYTES,
                MAX_EXPANDED_BYTES
            ),
            Ok(())
        );
        assert_eq!(
            check_expansion(
                MAX_MEMBER_BYTES + 1,
                0,
                MAX_MEMBER_BYTES,
                MAX_EXPANDED_BYTES
            ),
            Err(Error::MemberBudget)
        );
        assert_eq!(
            check_expansion(1, MAX_EXPANDED_BYTES, MAX_MEMBER_BYTES, MAX_EXPANDED_BYTES),
            Err(Error::ExpansionBudget)
        );
        assert_eq!(
            check_expansion(1, u64::MAX, u64::MAX, u64::MAX),
            Err(Error::ExpansionBudget)
        );
    }

    #[test]
    fn zip_budgets_check_actual_expansion_and_member_count() {
        let b = zip(&[("a", b"1234"), ("b", b"5678")]);
        assert!(Package::open_with_budgets(&b, 2, 4, 8).is_ok());
        assert!(matches!(
            Package::open_with_budgets(&b, 1, 4, 8),
            Err(Error::MemberCount)
        ));
        assert!(matches!(
            Package::open_with_budgets(&b, 2, 3, 8),
            Err(Error::MemberBudget)
        ));
        assert!(matches!(
            Package::open_with_budgets(&b, 2, 4, 7),
            Err(Error::ExpansionBudget)
        ));
        assert_eq!(MAX_MEMBERS, 10000);
    }

    #[test]
    fn traversal_conflicts_and_corrupt_packages_fail_closed() {
        for name in ["../a", "/a", "a/../b", "a\\b", "C:a", "a//b", "./a"] {
            assert!(Package::open(&zip(&[(name, b"x")])).is_err(), "{name}");
        }
        for parts in [
            vec![("a", b"x".as_slice()), ("a/b", b"y".as_slice())],
            vec![("a/b", b"x".as_slice()), ("a", b"y".as_slice())],
        ] {
            assert!(Package::open(&zip(&parts)).is_err());
        }
        assert!(detect(b"PK\x03\x04garbage").is_err());
        assert!(
            detect(&zip(&[
                ("word/document.xml", b"<document/>"),
                ("xl/workbook.xml", b"<workbook/>")
            ]))
            .is_err()
        );
        assert!(detect(&zip(&[("word/document.xml", b"<document/>")])).is_err());
    }

    #[test]
    fn xml_rejects_dtd_entities_invalid_structure_and_excessive_depth() {
        for xml in [
            "<!DOCTYPE x SYSTEM 'file:///private'><x/>",
            "<x>&secret;</x>",
            "<x>",
            "<x></y>",
            "<x/><y/>",
            "<x a='&secret;'/>",
        ] {
            assert_eq!(
                validate_xml(xml.as_bytes()),
                Err(Error::InvalidXml),
                "{xml}"
            );
        }
        assert_eq!(validate_xml(b"<x a='&amp;'>&lt;&#65;</x>"), Ok(()));
        assert!(
            validate_xml(format!("{}{}", "<x>".repeat(257), "</x>".repeat(257)).as_bytes())
                .is_err()
        );
    }

    #[test]
    fn symlinks_duplicate_names_and_declared_size_lies_are_rejected() {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        z.add_symlink("link", "/private", zip::write::SimpleFileOptions::default())
            .unwrap();
        assert!(Package::open(&z.finish().unwrap().into_inner()).is_err());
        let mut duplicate = zip(&[("a", b"x"), ("b", b"y")]);
        // Forge both local and central names. The writer itself refuses duplicates.
        for i in 0..duplicate.len() {
            if duplicate[i..].starts_with(b"PK\x03\x04") && duplicate.get(i + 30) == Some(&b'b') {
                duplicate[i + 30] = b'a';
            }
            if duplicate[i..].starts_with(b"PK\x01\x02") && duplicate.get(i + 46) == Some(&b'b') {
                duplicate[i + 46] = b'a';
            }
        }
        assert!(Package::open(&duplicate).is_err());
        let mut forged = zip(&[("a", b"12345678")]);
        let central = forged.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        forged[central + 24..central + 28].copy_from_slice(&1u32.to_le_bytes());
        assert!(Package::open_with_budgets(&forged, 1, 4, 4).is_err());
    }

    #[test]
    fn member_count_boundary_and_external_relationships_remain_inert() {
        for count in [MAX_MEMBERS, MAX_MEMBERS + 1] {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for i in 0..count {
                z.start_file(i.to_string(), zip::write::SimpleFileOptions::default())
                    .unwrap();
            }
            let bytes = z.finish().unwrap().into_inner();
            assert_eq!(Package::open(&bytes).is_ok(), count == MAX_MEMBERS);
        }
        let parts = [("_rels/.rels", b"<Relationships><Relationship Target='file:///private' TargetMode='External'/><Relationship Target='https://127.0.0.1:1' TargetMode='External'/></Relationships>".as_slice())];
        let p = Package::open(&zip(&parts)).unwrap();
        assert_eq!(p.members.len(), 1);
    }

    #[test]
    fn file_and_directory_path_conflicts_are_rejected_in_either_order() {
        let zero = zip::write::SimpleFileOptions::default();
        let build = |names: &[&str]| {
            let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
            for name in names {
                if let Some(dir) = name.strip_suffix('/') {
                    z.add_directory(dir, zero).unwrap();
                } else {
                    z.start_file(*name, zero).unwrap();
                }
            }
            z.finish().unwrap().into_inner()
        };
        // A file first, then a path below it.
        assert!(Package::open(&build(&["a", "a/b"])).is_err());
        // A path below a name first, then a file with that name.
        assert!(Package::open(&build(&["a/b", "a"])).is_err());
        // A directory entry plus its own children is valid.
        assert!(Package::open(&build(&["a/", "a/b", "a/c/d"])).is_ok());
        // Sibling names that only share a prefix do not conflict.
        assert!(Package::open(&build(&["a", "ab", "a.b/c"])).is_ok());
    }

    #[test]
    fn extension_hints_are_case_insensitive_but_never_validate_bytes() {
        for ext in [
            "PDF", "docx", "xls", "xlsx", "xlsm", "xlsb", "xla", "xlam", "ods",
        ] {
            assert!(looks_like_document(b"plain", &format!("a.{ext}")));
            assert!(detect(b"plain").is_err());
        }
        assert!(looks_like_document(b"%PDF-1.7", "a.txt"));
        assert!(!looks_like_document(b"hello", "a.txt"));
    }
}

#[cfg(test)]
mod timing {
    use super::*;
    use std::io::Write;
    #[test]
    #[ignore = "timing probe"]
    fn open_ten_thousand_members_timing() {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..MAX_MEMBERS {
            z.start_file(
                format!("d/f{i}.txt"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(b"x").unwrap();
        }
        let bytes = z.finish().unwrap().into_inner();
        for run in 0..3 {
            let started = std::time::Instant::now();
            let _ = Package::open(&bytes);
            eprintln!(
                "TIMING run{run} members={} ms={}",
                MAX_MEMBERS,
                started.elapsed().as_millis()
            );
        }
    }
}
