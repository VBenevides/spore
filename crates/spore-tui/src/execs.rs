//! Reader-owned shell output, anchored to the position it was run from.
//!
//! Shell work never enters the transcript, the session journal, or a model turn.
//! Each block still belongs to one place in the conversation: it follows the
//! block that was last on screen when it started, so the next agent message
//! arrives below it, and it stays on the page it was run from instead of
//! following the reader to every other page.
use crate::{ClientState, sanitize, sections};

/// Recent shell output kept for the reader. Each block is already size-bounded.
const MAX_EXEC_BLOCKS: usize = 16;

/// Page a shell block belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecPage {
    /// `None` is the session the server started; `Some` is a detached session.
    pub session: Option<String>,
    /// Page index inside that session.
    pub index: usize,
}

/// Origin captured before the server acknowledges a submitted shell command.
pub(crate) struct ExecOrigin {
    page: Option<ExecPage>,
    submission: u64,
    anchor: u64,
    after: usize,
}

/// One bounded response block owned by the reader.
pub struct ExecBlock {
    /// Server exec id. `ExecFinished` updates the block it started.
    pub id: String,
    pub text: String,
    /// Page this block belongs to. `None` while it belongs to the live
    /// transcript, which only becomes a page when the turn saves one.
    pub page: Option<ExecPage>,
    /// Live submission whose transcript the block was written in.
    pub submission: u64,
    /// Content identity of the rendered block the shell row followed. `0` means
    /// it followed nothing.
    pub anchor: u64,
    /// Blocks the owning view had when the row started. It places the block
    /// when the anchored content is no longer part of the view.
    pub after: usize,
}

impl ClientState {
    /// Page the view on screen belongs to, when a durable page owns it.
    pub(crate) fn view_page(&self) -> Option<ExecPage> {
        if !self.page_selected() {
            return None;
        }
        Some(ExecPage {
            session: self.pages.session.clone(),
            index: self.pages.index?,
        })
    }

    /// Shell blocks that belong to the view on screen, in start order.
    pub(crate) fn view_execs(&self) -> impl Iterator<Item = &ExecBlock> {
        let page = self.view_page();
        let submission = self.submissions;
        self.execs.iter().filter(move |block| match &block.page {
            Some(owned) => page.as_ref() == Some(owned),
            // A live block belongs to the interaction it was written in, so a
            // later submission never inherits it either.
            None => page.is_none() && block.submission == submission,
        })
    }

    fn exec_origin(&self) -> ExecOrigin {
        let blocks = self.section_blocks_shared();
        ExecOrigin {
            page: self.view_page(),
            submission: self.submissions,
            anchor: blocks.last().map_or(0, |block| block.content),
            after: blocks.len(),
        }
    }

    /// Remember the visible owner before a page switch can race ExecStarted.
    pub(crate) fn submit_exec(&mut self, command: &str) {
        let origin = self.exec_origin();
        self.pending_exec_origins
            .push_back((command.into(), origin));
    }

    /// Append a running shell block at its submission position. Events from
    /// another client have no pending origin and use the current view instead.
    pub(crate) fn start_exec(&mut self, id: String, command: String) {
        let origin = self
            .pending_exec_origins
            .iter()
            .position(|(pending, _)| pending == &command)
            .and_then(|index| self.pending_exec_origins.remove(index))
            .map(|(_, origin)| origin)
            .unwrap_or_else(|| self.exec_origin());
        let ExecOrigin {
            page,
            submission,
            anchor,
            after,
        } = origin;
        if self.execs.len() >= MAX_EXEC_BLOCKS {
            self.execs.remove(0);
        }
        self.execs.push(ExecBlock {
            id,
            text: format!("exec $ {command}\n· running"),
            page,
            submission,
            anchor,
            after,
        });
    }

    /// Replace the running state of a block with its bounded output.
    pub(crate) fn finish_exec(&mut self, id: &str, output: &str, is_error: bool) {
        if let Some(block) = self.execs.iter_mut().rev().find(|block| block.id == id)
            && let Some(command) = block.text.strip_suffix("\n· running")
        {
            block.text = format!(
                "{command}\n· {}\n{}",
                if is_error { "failed" } else { "completed" },
                sanitize(output)
            );
        }
    }

    /// Hand live blocks to the page the turn just saved, so they stay on the
    /// page they were run from instead of following the reader to every page.
    pub fn attach_live_execs(&mut self) {
        // Only the newest page of the reader's own session can adopt the live
        // transcript. A page the reader stepped back into must not claim it.
        if !self.pages.follow_latest || !self.pages.at_last_page() {
            return;
        }
        let Some(page) = self.pages.index.map(|index| ExecPage {
            session: self.pages.session.clone(),
            index,
        }) else {
            return;
        };
        let submission = self.submissions;
        for (_, origin) in &mut self.pending_exec_origins {
            if origin.page.is_none() && origin.submission == submission {
                origin.page = Some(page.clone());
            }
        }
        for block in self.execs.iter_mut() {
            if block.page.is_none() && block.submission == submission {
                block.page = Some(page.clone());
            }
        }
    }
}

/// Insert shell blocks at the position each one was run from.
///
/// The content anchor keeps a block beside its neighbours when a saved page is
/// re-read as a shorter chunk; `after` is the fallback position. Order is
/// preserved when several blocks share the same anchor.
pub(crate) fn insert_execs<'a>(
    blocks: &mut Vec<sections::Block>,
    execs: impl Iterator<Item = &'a ExecBlock>,
    seen: &mut std::collections::BTreeMap<String, usize>,
) {
    let mut floor = 0;
    for exec in execs {
        let section = sections::Section {
            kind: sections::Kind::Exec,
            text: exec.text.clone(),
            images: Vec::new(),
        };
        let at = match blocks
            .iter()
            .rposition(|block| block.content == exec.anchor)
        {
            Some(index) => index + 1,
            None => exec.after,
        }
        .max(floor)
        .min(blocks.len());
        let base = format!("exec:{}", exec.id.chars().take(128).collect::<String>());
        blocks.insert(
            at,
            sections::Block {
                content: sections::content_hash(&section),
                section,
                id: sections::unique_id(base, seen),
            },
        );
        floor = at + 1;
    }
}
