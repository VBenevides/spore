//! Small ordered XML tree for bounded, already-validated DOCX package members.
use crate::Error;
use std::collections::BTreeMap;

#[derive(Debug)]
pub(crate) enum Child {
    Element(Node),
    Text(String),
}
#[derive(Debug)]
pub(crate) struct Node {
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    pub children: Vec<Child>,
}
impl Node {
    pub fn attr(&self, name: &str) -> &str {
        self.attrs.get(name).map(String::as_str).unwrap_or("")
    }
    pub fn elements(&self) -> impl Iterator<Item = &Node> {
        self.children.iter().filter_map(|c| {
            if let Child::Element(n) = c {
                Some(n)
            } else {
                None
            }
        })
    }
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.elements().find(|n| n.name == name)
    }
}
fn local(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_owned()
}

pub(crate) fn parse(bytes: &[u8]) -> Result<Node, Error> {
    use quick_xml::events::Event;
    crate::package::validate_xml(bytes)?;
    let mut reader = quick_xml::Reader::from_reader(bytes);
    let mut stack: Vec<Node> = Vec::new();
    let mut root = None;
    loop {
        let event = reader.read_event().map_err(|_| Error::InvalidXml)?;
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::Start(e) | Event::Empty(e) => {
                let mut attrs = BTreeMap::new();
                for a in e.attributes() {
                    let a = a.map_err(|_| Error::InvalidXml)?;
                    let key = local(a.key.as_ref());
                    let value = a
                        .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                        .map_err(|_| Error::InvalidXml)?
                        .into_owned();
                    if attrs.insert(key, value).is_some() {
                        return Err(Error::InvalidXml);
                    }
                }
                let node = Node {
                    name: local(e.name().as_ref()),
                    attrs,
                    children: Vec::new(),
                };
                if empty {
                    attach(node, &mut stack, &mut root)?;
                } else {
                    stack.push(node);
                }
            }
            Event::End(_) => {
                let node = stack.pop().ok_or(Error::InvalidXml)?;
                attach(node, &mut stack, &mut root)?;
            }
            Event::Text(t) => {
                if let Some(n) = stack.last_mut() {
                    n.children.push(Child::Text(t.xml10_content().into_owned()));
                }
            }
            Event::CData(t) => {
                if let Some(n) = stack.last_mut() {
                    n.children.push(Child::Text(t.xml10_content().into_owned()));
                }
            }
            Event::GeneralRef(r) => {
                let text = match r.as_ref() {
                    "amp" => "&".into(),
                    "lt" => "<".into(),
                    "gt" => ">".into(),
                    "apos" => "'".into(),
                    "quot" => "\"".into(),
                    _ => r
                        .resolve_char_ref()
                        .map_err(|_| Error::InvalidXml)?
                        .ok_or(Error::InvalidXml)?
                        .to_string(),
                };
                if let Some(n) = stack.last_mut() {
                    n.children.push(Child::Text(text));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    root.ok_or(Error::InvalidXml)
}
fn attach(node: Node, stack: &mut [Node], root: &mut Option<Node>) -> Result<(), Error> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(Child::Element(node));
    } else if root.replace(node).is_some() {
        return Err(Error::InvalidXml);
    }
    Ok(())
}
