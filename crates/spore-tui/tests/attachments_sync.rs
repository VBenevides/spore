//! Removing an `[Image N]` marker detaches that image from the next prompt.

use spore_tui::{ClientState, commands::Interaction};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";

fn two_attachments() -> (Interaction, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let images = directory.path().join("images");
    std::fs::create_dir_all(&images).unwrap();
    let mut interaction = Interaction::default();
    for extra in 0..2u8 {
        let mut bytes = PNG.to_vec();
        bytes.push(extra);
        interaction
            .attach_image_bytes(&bytes, directory.path(), Some((&images, "session-1")))
            .expect("a png header is accepted");
    }
    (interaction, directory)
}

#[test]
fn deleting_one_marker_drops_only_that_image() {
    let (mut interaction, _directory) = two_attachments();
    assert_eq!(interaction.pending_attachments().len(), 2);
    let kept = interaction.pending_attachments()[1].clone();

    let changed = interaction.sync_attachments("look at [Image 2] please");

    assert!(changed, "the pending list must change");
    assert_eq!(
        interaction.pending_attachments(),
        [kept],
        "only the second image stays pending"
    );
}

#[test]
fn deleting_every_marker_drops_every_image() {
    let (mut interaction, _directory) = two_attachments();
    assert!(
        interaction.sync_attachments("no markers left"),
        "both images must detach"
    );
    assert!(interaction.pending_attachments().is_empty());
}

#[test]
fn keeping_both_markers_keeps_both_images() {
    let (mut interaction, _directory) = two_attachments();
    assert!(
        !interaction.sync_attachments("[Image 1] and [Image 2]"),
        "nothing changes while both markers stay"
    );
    assert_eq!(interaction.pending_attachments().len(), 2);
}

#[test]
fn an_idle_client_keeps_its_state_when_nothing_is_pending() {
    let mut interaction = Interaction::default();
    assert!(!interaction.sync_attachments("plain draft"));
    assert_eq!(ClientState::default().entries.len(), 0);
}
