//! Render helpers for the client state: section blocks and plain display.
//!
//! The block cache is keyed by a bounded transcript signature, so scrolling
//! does not rebuild sections on every frame.

use crate::{ClientState, sanitize, sections};
use std::{collections::BTreeMap, rc::Rc};

impl ClientState {
    /// Stable blocks after the same bounded window used for rendering.
    /// Tool events keep their server id; other sections use a bounded content
    /// fingerprint so collapse choices survive streaming re-renders.
    pub fn section_blocks(&self) -> Vec<sections::Block> {
        self.section_blocks_shared().as_ref().clone()
    }

    /// Shared block list for the renderer. The cache invalidates on any
    /// transcript or page text change, including streaming tool output.
    pub fn section_blocks_shared(&self) -> Rc<Vec<sections::Block>> {
        let signature = self.blocks_signature();
        if let Some((cached, blocks)) = self.block_cache.borrow().as_ref()
            && *cached == signature
        {
            return Rc::clone(blocks);
        }
        let blocks = Rc::new(self.build_section_blocks());
        *self.block_cache.borrow_mut() = Some((signature, Rc::clone(&blocks)));
        blocks
    }

    fn blocks_signature(&self) -> u64 {
        let mut hash = Signature::default();
        match self.view_page() {
            Some(page) => {
                // The same text on another page hosts other shell blocks.
                hash.feed("page");
                hash.feed(&page.index.to_string());
                hash.feed(page.session.as_deref().unwrap_or_default());
            }
            None => {
                hash.feed("live");
                hash.feed(&self.submissions.to_string());
            }
        }
        self.feed_view_text(&mut hash);
        hash.feed(&self.command_output_signature().to_string());
        // Shell blocks belong to a conversation position, not to the view, so
        // the page they were run on has to take part in the signature.
        for exec in self.view_execs() {
            hash.feed(&exec.id);
            hash.feed(&exec.text);
            hash.feed(&exec.anchor.to_string());
            hash.feed(&exec.after.to_string());
        }
        hash.finish()
    }

    fn feed_view_text(&self, hash: &mut Signature) {
        if self.page_selected() {
            self.feed_selected_page(hash);
            return;
        }
        self.feed_live_entries(hash);
    }

    fn feed_selected_page(&self, hash: &mut Signature) {
        if let Some(text) = &self.pages.text {
            hash.feed(text);
        }
        for section in self
            .pages
            .sections
            .iter()
            .chain(self.pages.live_sections().iter())
        {
            hash.feed(section.text.as_str());
        }
    }

    fn feed_live_entries(&self, hash: &mut Signature) {
        let window = self.transcript_window();
        let start = self
            .entries
            .iter()
            .rposition(|e| e.role == "user")
            .unwrap_or(0)
            .max(self.entries.len().saturating_sub(window));
        for entry in self.entries.iter().skip(start).take(window) {
            hash.feed(&entry.role);
            hash.feed(&entry.text);
            if let Some(id) = &entry.tool_id {
                hash.feed(id);
            }
            if let Some(turn) = &entry.turn
                && let Some(text) = self.transcript.text(turn)
            {
                hash.feed(text);
            }
        }
    }

    /// Shell blocks of the view on screen, placed where they were run.
    fn insert_exec_blocks(
        &self,
        blocks: &mut Vec<sections::Block>,
        seen: &mut BTreeMap<String, usize>,
    ) {
        crate::execs::insert_execs(blocks, self.view_execs(), seen);
    }

    fn build_section_blocks(&self) -> Vec<sections::Block> {
        use sections::{Kind, Section};
        if self.page_selected() {
            let mut sections = if self.pages.sections.is_empty() {
                vec![Section {
                    kind: Kind::Notice,
                    text: self.pages.text.clone().unwrap_or_default(),
                    images: Vec::new(),
                }]
            } else {
                self.pages.sections.clone()
            };
            sections.extend(self.pages.live_sections());
            // Shell work started on this page keeps its place in the answer.
            let mut blocks = sections::blocks(&sections);
            let mut seen = BTreeMap::new();
            self.insert_exec_blocks(&mut blocks, &mut seen);
            self.insert_command_blocks(&mut blocks, &mut seen);
            return blocks;
        }
        let start = self
            .entries
            .iter()
            .rposition(|e| e.role == "user")
            .unwrap_or(0)
            .max(self.entries.len().saturating_sub(self.transcript_window()));
        let mut seen = BTreeMap::new();
        let mut blocks: Vec<sections::Block> = self
            .entries
            .iter()
            .skip(start)
            .take(self.transcript_window())
            .filter(|entry| entry.role != "command")
            .map(|entry| {
                let section = Section {
                    kind: match entry.role.as_str() {
                        "user" | "steering" => Kind::User,
                        "tool" => Kind::Tool,
                        "exec" => Kind::Exec,
                        "error" => Kind::Error,
                        "skill" => Kind::Skill,
                        "thinking" => Kind::Thinking,
                        "timer" => Kind::Timer,
                        "command" => Kind::Command,
                        "job" => Kind::Job,
                        _ => Kind::Assistant,
                    },
                    text: if entry.role == "thinking" {
                        entry.text.clone()
                    } else {
                        entry
                            .turn
                            .as_ref()
                            .and_then(|id| self.transcript.text(id))
                            .unwrap_or(&entry.text)
                            .into()
                    },
                    images: entry.images.clone(),
                };
                let base = entry
                    .tool_id
                    .as_ref()
                    .filter(|id| !id.is_empty())
                    .map(|id| format!("tool:{}", id.chars().take(128).collect::<String>()))
                    .unwrap_or_else(|| sections::fingerprint(&section));
                sections::Block {
                    content: sections::content_hash(&section),
                    section,
                    id: sections::unique_id(base, &mut seen),
                }
            })
            .collect();
        self.insert_exec_blocks(&mut blocks, &mut seen);
        self.insert_command_blocks(&mut blocks, &mut seen);
        blocks
    }
    pub fn sections(&self) -> Vec<sections::Section> {
        self.section_blocks()
            .into_iter()
            .map(|block| block.section)
            .collect()
    }
    /// Plain-text projection of the view on screen. It walks the same blocks as
    /// the transcript, so shell output stays at the position it was run from.
    pub fn display(&self) -> String {
        let mut text = String::new();
        for block in self.section_blocks_shared().iter() {
            text.push_str("\n### ");
            text.push_str(role_name(block.section.kind));
            text.push('\n');
            text.push_str(&block.section.text);
            text.push('\n');
        }
        sanitize(&text)
    }
}

/// Role marker used by the plain-text projection.
fn role_name(kind: sections::Kind) -> &'static str {
    match kind {
        sections::Kind::User => "user",
        sections::Kind::Assistant => "assistant",
        sections::Kind::Tool => "tool",
        sections::Kind::Error => "error",
        sections::Kind::Skill => "skill",
        sections::Kind::Thinking => "thinking",
        sections::Kind::Notice => "notice",
        sections::Kind::Timer => "timer",
        sections::Kind::Exec => "exec",
        sections::Kind::Command => "command",
        sections::Kind::Job => "job",
    }
}

/// Hash of the visible transcript text. The standard hasher reads words, so a
/// long transcript costs less in each frame than with a byte-wise hash.
#[derive(Default)]
struct Signature(std::collections::hash_map::DefaultHasher);

impl Signature {
    fn feed(&mut self, text: &str) {
        // `str::hash` also feeds a terminator, so parts cannot run together.
        std::hash::Hash::hash(text, &mut self.0);
    }
    fn finish(&self) -> u64 {
        std::hash::Hasher::finish(&self.0)
    }
}
