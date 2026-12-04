//! Local command results, persisted separately from model context and the journal.
use crate::{ClientState, persistence, sections, valid_session_id};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::PathBuf,
};

const MAX_BYTES: usize = 1024 * 1024;
const MAX_BLOCKS: usize = 128;
const MAX_TEXT_BYTES: usize = 64 * 1024;

type Page = (Option<String>, usize);

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct CommandOutput {
    blocks: Vec<SavedBlock>,
}

#[derive(Serialize, Deserialize)]
struct SavedBlock {
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    page: Option<Page>,
    submission: u64,
    anchor: u64,
    after: usize,
}

impl ClientState {
    fn command_output_path(&self) -> Option<PathBuf> {
        let directory = self.snapshot["state_dir"].as_str()?;
        let session = self.snapshot["session"].as_str()?;
        if directory.is_empty() || directory.contains('\0') || !valid_session_id(session) {
            return None;
        }
        Some(
            PathBuf::from(directory)
                .join("sessions")
                .join(session)
                .join("command-output.json"),
        )
    }

    fn command_page(&self) -> Option<Page> {
        self.view_page()
            .map(|page| (page.session, page.index))
            .or_else(|| {
                (!self.busy)
                    .then(|| {
                        self.pages
                            .index
                            .map(|index| (self.pages.session.clone(), index))
                    })
                    .flatten()
            })
    }

    pub(crate) fn load_command_output(&mut self) {
        self.command_output = CommandOutput::default();
        let Some(path) = self.command_output_path() else {
            return;
        };
        let Ok(Some(bytes)) = persistence::read_private_bytes(&path, MAX_BYTES) else {
            return;
        };
        let Ok(mut saved) = serde_json::from_slice::<CommandOutput>(&bytes) else {
            return;
        };
        if saved.blocks.len() > MAX_BLOCKS {
            return;
        }
        for block in &mut saved.blocks {
            block.text = persistence::bounded_text(&block.text, MAX_TEXT_BYTES);
            // Unsaved live results belong to the restored live view, not a new turn.
            if block.page.is_none() {
                block.submission = self.submissions;
            }
        }
        self.command_output = saved;
    }

    fn save_command_output(&mut self) {
        while self.command_output.blocks.len() > MAX_BLOCKS {
            self.command_output.blocks.remove(0);
        }
        let Some(path) = self.command_output_path() else {
            return;
        };
        let bytes = loop {
            let Ok(bytes) = serde_json::to_vec(&self.command_output) else {
                return;
            };
            if bytes.len() <= MAX_BYTES {
                break bytes;
            }
            self.command_output.blocks.remove(0);
        };
        if let Err(error) = persistence::write_private_atomic(&path, &bytes) {
            self.note(format!("Could not save command output: {error}"));
        }
    }

    pub(crate) fn record_command_output(&mut self, text: &str) {
        let blocks = self.section_blocks_shared();
        let block = SavedBlock {
            text: persistence::bounded_text(text, MAX_TEXT_BYTES),
            command: self.command_source.as_ref().map(|command| {
                persistence::bounded_text(
                    &command.split_whitespace().collect::<Vec<_>>().join(" "),
                    16 * 1024,
                )
            }),
            page: self.command_page(),
            submission: self.submissions,
            anchor: blocks.last().map_or(0, |block| block.content),
            after: blocks.len(),
        };
        self.command_output.blocks.push(block);
        self.save_command_output();
    }

    /// Results produced before a page exists join the next saved interaction.
    pub(crate) fn advance_live_commands(&mut self) {
        for block in &mut self.command_output.blocks {
            if block.page.is_none() && block.submission == self.submissions {
                block.submission = self.submissions.saturating_add(1);
            }
        }
    }

    /// Adopt live results when the server saves their answer as a page.
    pub(crate) fn attach_live_commands(&mut self) {
        if !self.pages.follow_latest || !self.pages.at_last_page() {
            return;
        }
        let Some(index) = self.pages.index else {
            return;
        };
        let page = (self.pages.session.clone(), index);
        let mut changed = false;
        for block in &mut self.command_output.blocks {
            if block.page.is_none() && block.submission == self.submissions {
                block.page = Some(page.clone());
                changed = true;
            }
        }
        if changed {
            self.save_command_output();
        }
    }

    fn view_commands(&self) -> impl Iterator<Item = &SavedBlock> {
        let page = self.command_page();
        self.command_output
            .blocks
            .iter()
            .filter(move |block| match &block.page {
                Some(owned) => page.as_ref() == Some(owned),
                None => !self.page_selected() && block.submission == self.submissions,
            })
    }

    pub(crate) fn command_output_signature(&self) -> u64 {
        let mut hash = DefaultHasher::new();
        for block in self.view_commands() {
            block.text.hash(&mut hash);
            block.command.hash(&mut hash);
            block.anchor.hash(&mut hash);
            block.after.hash(&mut hash);
        }
        hash.finish()
    }

    pub(crate) fn insert_command_blocks(
        &self,
        blocks: &mut Vec<sections::Block>,
        seen: &mut BTreeMap<String, usize>,
    ) {
        let mut floor = 0;
        for saved in self.view_commands() {
            let section = sections::Section {
                kind: sections::Kind::Command,
                text: match &saved.command {
                    Some(command) => format!("$ {command}\n{}", saved.text),
                    None => saved.text.clone(),
                },
                images: Vec::new(),
            };
            let at = blocks
                .iter()
                .rposition(|block| block.content == saved.anchor)
                .map_or(saved.after, |index| index + 1)
                .max(floor)
                .min(blocks.len());
            blocks.insert(
                at,
                sections::Block {
                    content: sections::content_hash(&section),
                    id: sections::unique_id(sections::fingerprint(&section), seen),
                    section,
                },
            );
            floor = at + 1;
        }
    }
}
