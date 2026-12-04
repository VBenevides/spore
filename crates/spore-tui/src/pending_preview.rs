//! Prepare pending native images without filesystem work on the drawing thread.
use crate::{
    ClientState,
    attachment_preview::{self, NativePreview},
    background::Latest,
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq)]
struct Request {
    workspace: PathBuf,
    images: Option<PathBuf>,
    label: String,
    columns: usize,
    rows: usize,
}
pub(crate) struct PendingPreview(Latest<Request, Option<NativePreview>>);
impl Default for PendingPreview {
    fn default() -> Self {
        Self(Latest::new(|request: Request| {
            attachment_preview::native(
                &request.workspace,
                request.images.as_deref(),
                &request.label,
                request.columns,
                request.rows,
            )
        }))
    }
}
impl ClientState {
    pub(crate) fn pending_native_preview(
        &self,
        workspace: &Path,
        images: Option<&Path>,
        label: &str,
        columns: usize,
        rows: usize,
    ) -> Option<NativePreview> {
        let input = Request {
            workspace: workspace.into(),
            images: images.map(Path::to_path_buf),
            label: label.into(),
            columns,
            rows,
        };
        let mut worker = self.pending_preview.borrow_mut();
        worker
            .0
            .update(input.clone(), Duration::from_millis(750), Instant::now());
        worker
            .0
            .value(&input)
            .and_then(|value| value.as_ref().clone())
    }
    pub(crate) fn clear_pending_preview(&self) {
        self.pending_preview.borrow_mut().0.clear();
    }
    pub fn refresh_pending_preview(&self) -> bool {
        self.pending_preview.borrow_mut().0.refresh(Instant::now())
    }
    pub fn pending_preview_deadline(&self) -> Option<Instant> {
        self.pending_preview.borrow().0.deadline(Instant::now())
    }
}
