//! Ordered, coalescing composer persistence. Only the worker writes to disk.
use crate::{Editor, persistence::Persistence};
use std::{
    io,
    path::Path,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct DraftSnapshot {
    revision: Option<u64>,
    text: String,
    saved: String,
}
impl DraftSnapshot {
    /// Expanded composer text, rebuilt only when the editor revision changes.
    pub fn text(&mut self, editor: &Editor) -> &str {
        if self.revision != Some(editor.revision()) {
            self.text = editor.expanded_text();
            self.revision = Some(editor.revision());
        }
        &self.text
    }
    pub fn saved(&self) -> &str {
        &self.saved
    }
    pub fn mark_saved(&mut self) {
        self.saved.clone_from(&self.text);
    }
    /// Forget the comparison after a submission clears the draft.
    pub fn reset(&mut self) {
        self.saved.clear();
        self.revision = None;
    }
}

#[derive(Default)]
struct Queue {
    pending: Option<(u64, Persistence)>,
    completed: u64,
    failed: bool,
    error_unread: bool,
    closing: bool,
}
pub struct DraftWriter {
    memory: Persistence,
    queue: Arc<(Mutex<Queue>, Condvar)>,
    revision: u64,
}
impl DraftWriter {
    pub fn new(memory: Persistence) -> io::Result<Self> {
        Self::with_writer(memory, |snapshot| snapshot.save())
    }
    fn with_writer(
        memory: Persistence,
        mut write: impl FnMut(&mut Persistence) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let queue = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        let shared = queue.clone();
        std::thread::Builder::new()
            .name("spore-draft-writer".into())
            .spawn(move || {
                let (lock, wake) = &*shared;
                loop {
                    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while state.pending.is_none() && !state.closing {
                        state = wake.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                    let Some((revision, mut snapshot)) = state.pending.take() else {
                        return;
                    };
                    let failed = state.failed;
                    drop(state);
                    let result = if failed {
                        Err(io::Error::other("draft persistence is closed"))
                    } else {
                        write(&mut snapshot)
                    };
                    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if result.is_err() && !state.failed {
                        state.failed = true;
                        state.error_unread = true;
                    }
                    state.completed = revision;
                    wake.notify_all();
                }
            })?;
        Ok(Self {
            memory,
            queue,
            revision: 0,
        })
    }
    pub fn history(&self) -> &[String] {
        self.memory.history()
    }
    /// Select the session whose prompt history the composer browses. Returns the
    /// new history when the identity changed, so the caller reloads the editor.
    pub fn select_session(&mut self, session: &str) -> Option<Vec<String>> {
        self.memory
            .set_session(session)
            .then(|| self.memory.history().to_vec())
    }
    pub fn set_workspace(&mut self, workspace: &Path) -> Option<String> {
        self.memory.set_workspace(workspace)
    }
    pub fn remember(&mut self, text: &str) {
        self.memory.remember(text);
    }
    pub fn save_draft(&mut self, text: &str) -> io::Result<()> {
        self.memory.set_draft(text);
        let mut state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.failed {
            return Err(io::Error::other("composer draft could not be saved"));
        }
        self.revision = self.revision.saturating_add(1);
        state.pending = Some((self.revision, self.memory.clone()));
        self.queue.1.notify_one();
        Ok(())
    }
    pub fn clear_draft(&mut self) -> io::Result<()> {
        self.save_draft("")
    }
    pub fn take_error(&self) -> bool {
        let mut state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut state.error_unread)
    }
    pub fn deadline(&self) -> Option<Instant> {
        let state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        (state.completed < self.revision || state.error_unread)
            .then(|| Instant::now() + Duration::from_millis(10))
    }
    /// Only exit paths wait. A slow filesystem cannot hold shutdown indefinitely.
    pub fn flush(&self, timeout: Duration) -> io::Result<()> {
        let deadline = Instant::now() + timeout;
        let (lock, wake) = &*self.queue;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        while state.completed < self.revision && !state.failed {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "composer draft save timed out",
                ));
            }
            state = wake
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        if state.failed {
            Err(io::Error::other("composer draft could not be saved"))
        } else {
            Ok(())
        }
    }
}
impl Drop for DraftWriter {
    fn drop(&mut self) {
        let mut state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        state.closing = true;
        self.queue.1.notify_one();
    }
}

#[derive(Default)]
pub struct DraftDebounce {
    last: String,
    first_dirty: Option<Instant>,
    changed: Option<Instant>,
}
impl DraftDebounce {
    pub fn deadline(&mut self, text: &str, saved: &str, now: Instant) -> Option<Instant> {
        if text == saved {
            self.first_dirty = None;
            self.changed = None;
            self.last.clear();
            return None;
        }
        let first = *self.first_dirty.get_or_insert(now);
        if self.changed.is_none() || self.last != text {
            self.last = text.to_owned();
            self.changed = Some(now);
        }
        Some(
            (self.changed.unwrap() + Duration::from_millis(200))
                .min(first + Duration::from_secs(2)),
        )
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    #[test]
    fn expanded_text_is_rebuilt_only_for_an_editor_mutation() {
        let mut editor = Editor::default();
        editor.insert_paste(&format!("marker payload {}", "x".repeat(2048)));
        let mut snapshot = DraftSnapshot::default();
        let revision = editor.revision();
        let first = snapshot.text(&editor).to_owned();
        assert!(first.contains("x".repeat(2048).as_str()));
        editor.left();
        editor.right();
        assert_eq!(editor.revision(), revision, "caret movement is not an edit");
        assert_eq!(
            snapshot.text(&editor),
            first,
            "cursor movement reuses the text"
        );
        snapshot.mark_saved();
        assert_eq!(snapshot.saved(), first);
        editor.insert('!');
        let edited = snapshot.text(&editor).to_owned();
        assert_ne!(edited, first, "an edit rebuilds it");
        assert_ne!(snapshot.saved(), edited);
        snapshot.mark_saved();
        assert_eq!(snapshot.saved(), edited);
        snapshot.reset();
        assert_eq!(snapshot.saved(), "");
        assert!(snapshot.text(&editor).ends_with('!'));
    }
    #[test]
    fn quiet_period_restarts_but_continuous_edits_have_a_maximum_age() {
        let mut due = DraftDebounce::default();
        let now = Instant::now();
        assert_eq!(
            due.deadline("a", "", now),
            Some(now + Duration::from_millis(200))
        );
        assert_eq!(
            due.deadline("ab", "", now + Duration::from_millis(150)),
            Some(now + Duration::from_millis(350))
        );
        assert_eq!(
            due.deadline("abc", "", now + Duration::from_millis(1950)),
            Some(now + Duration::from_secs(2))
        );
        assert_eq!(
            due.deadline("abc", "abc", now + Duration::from_secs(2)),
            None
        );
        assert_eq!(
            due.deadline("new", "abc", now + Duration::from_secs(3)),
            Some(now + Duration::from_millis(3200))
        );
    }
    #[test]
    fn slow_writer_coalesces_updates_and_clear_cannot_be_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let mut memory = Persistence::load_at(root.path());
        memory.set_workspace(root.path());
        memory.set_session("SessionAAA");
        let (started_tx, started_rx) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let mut first = true;
        let mut writer = DraftWriter::with_writer(memory, move |snapshot| {
            if first {
                first = false;
                started_tx.send(()).unwrap();
                gate.recv().unwrap();
            }
            snapshot.save()
        })
        .unwrap();
        writer.save_draft("old").unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for n in 0..100 {
            writer.save_draft(&format!("draft {n}")).unwrap();
        }
        writer.remember("submitted");
        writer.clear_draft().unwrap();
        assert!(
            writer
                .queue
                .0
                .lock()
                .unwrap()
                .pending
                .as_ref()
                .unwrap()
                .1
                .draft()
                .is_none()
        );
        assert_eq!(
            writer.flush(Duration::from_millis(1)).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        release.send(()).unwrap();
        writer.flush(Duration::from_secs(2)).unwrap();
        let mut reloaded = Persistence::load_at(root.path());
        assert_eq!(reloaded.set_workspace(root.path()), None);
        reloaded.set_session("SessionAAA");
        assert_eq!(reloaded.history(), &["submitted"]);
    }
    #[test]
    fn workspace_snapshots_keep_both_drafts_and_failures_close_the_writer() {
        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let mut writer = DraftWriter::new(Persistence::load_at(root.path())).unwrap();
        writer.set_workspace(root.path());
        writer.save_draft("one").unwrap();
        writer.set_workspace(&other);
        writer.save_draft("two").unwrap();
        writer.flush(Duration::from_secs(2)).unwrap();
        let mut reloaded = Persistence::load_at(root.path());
        assert_eq!(reloaded.set_workspace(root.path()).as_deref(), Some("one"));
        assert_eq!(reloaded.set_workspace(&other).as_deref(), Some("two"));
        let mut failed =
            DraftWriter::with_writer(Persistence::default(), |_| Err(io::Error::other("fixture")))
                .unwrap();
        failed.save_draft("x").unwrap();
        assert!(failed.flush(Duration::from_secs(2)).is_err());
        assert!(failed.take_error());
        assert!(!failed.take_error());
        assert!(failed.save_draft("y").is_err());
    }
}
