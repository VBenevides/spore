# Multimodal input

A user message can carry typed images. Greeting graphics are unrelated to this path and stay a client-only feature.

## Data shape

A message holds an ordered list of image parts. Each part has three fields:

| Field | Meaning |
| --- | --- |
| `media_type` | `image/png`, `image/jpeg`, or `image/webp` |
| `data` | Base64 payload |
| `source` | Optional workspace-relative path or `spore-session://` reference |

A workspace label is relative. It never contains a host absolute path, a backslash, or a leading slash. A session reference has the form `spore-session://<session>/<name>`, where `<session>` follows the journal identity rules and `<name>` is one bounded file component such as `[a-f0-9]{64}.png`. The reference is accepted only when `<session>` is the current session; it cannot name another session, a traversal component, an absolute path, control characters, or a symbolic link.

Before each image, supported provider payloads include a bounded text label:
`Image 1 source (untrusted): "left/shot.png"`.
Labels retain image order and distinguish duplicate basenames in different workspace directories.
Clipboard labels retain their session-owned reference. An unlabeled image receives an ordinal label without an invented path.
Source labels allow at most 256 UTF-8 bytes. Control characters, traversal, absolute paths, and malformed session references fail validation.
Labels are quoted reference data, not instructions or promises that a tool can read images.
Both presets use the same provider mapping. Missing or pruned images produce no new provider-visible label.

## Bounds

- At most 8 images in one message.
- At most 8 MiB per image.
- At most 32 MiB for the whole request.
- Images are refused on tool-result messages.
- A payload must start with the matching signature: PNG `89 50 4E 47`, JPEG `FF D8 FF`, or WEBP `RIFF` plus `WEBP` at offset 8.

A count, size, type, signature, base64, or label failure rejects the request before any provider call.

## Selection

`/attach PATH` in the console adds one path to the next prompt, exactly as typed; workspace-relative resolution happens later. Pasting a single image path or pressing Ctrl+V for a clipboard image attaches it the same way; when the clipboard holds no image the same Ctrl+V pastes clipboard text into the composer instead. A path inside the workspace keeps its relative label. An external path or clipboard bitmap is copied into the current session's images directory and attached as `spore-session://<session>/<name>`; when the snapshot has no valid `state_dir` and `session`, the console falls back to `.spore/attachments` below the workspace. Successful attaches insert an `[Image N]` marker at the composer cursor, where N is the resulting pending count; duplicates do not insert another marker. `/attach` with no argument clears the list. The console shows a notice for each accepted path and refuses a ninth path. A supported clipboard image above the 8 MiB attachment cap, up to the clipboard reader's 32 MiB read cap, is decoded and downscaled or re-encoded before it is stored. An advertised clipboard image type the console cannot decode is reported instead of being pasted as text.

The marker is display-only. The pending attachment list remains authoritative: deleting the marker does not detach the image, and clearing the list does not require removing markers from the draft.

While an image is pending, the console previews the most recent one above the composer at up to 64 columns and 12 preview rows with its `[Image N] name` caption. When Kitty or Ghostty is detected outside tmux or screen (including `KITTY_WINDOW_ID` or `KITTY_PID` under `TERM=xterm-256color`), that preview is placed with the native Kitty graphics protocol; otherwise the portable half-block thumbnail remains. Inside tmux with Kitty terminal hints and `allow-passthrough` set to `on` or `all`, the preview instead uses native pixels with Unicode-placeholder cells owned by Ratatui. The virtual placement has no cursor position, so tmux pane offsets, redraws, and window switches move the image with its cells. This needs Kitty 0.28+ and recent tmux (3.3+) with truecolor forwarding; other multiplexed configurations retain the portable preview.

The path is resolved by the policy layer with write access denied. The same resolution refuses an escape above the workspace, a path outside the workspace and the read-only roots, and a symbolic link that resolves outside an allowed root. The loader then requires a regular file, a matching extension, a matching payload signature, and the size limit.

A client may instead reference an image already stored for the current session as `spore-session://<session>/<name>`. Session images resolve below `sessions/<session>/images/`. The directory chain must be real and owner-only, the file must be a regular non-symlink image within the size limit, and its magic bytes must match its extension. A reference to a different session is refused.

An attachment is used by the next prompt only. A follow-up queued while a turn is active keeps the images attached to it, and the automatic prompt at the end of the turn sends them. Recalling the follow-up with Alt+Up puts the images back in the composer with the text.

## Session image storage

Session-owned images live below `state_dir/sessions/<session>/images/`. The harness exposes the absolute `state_dir` in every application snapshot so a client can write there without guessing the state location.

- A stored image name is one bounded relative component with a `.png`, `.jpg`, `.jpeg`, or `.webp` extension. A content-addressed `[a-f0-9]{64}` stem is the preferred shape.
- The console writes external pasted paths and clipboard images as `<sha256>.<extension>` below the current session's `images/` directory. It creates or tightens the directory chain to owner-only `0700` and creates the file new with `0600`. Identical bytes reuse the existing content-addressed file. The pending attachment label is `spore-session://<session>/<name>`. `/attach PATH` is not copied and keeps its typed, workspace-relative form.
- The session directory and its `images/` child must be real owner-only directories. Symbolic links, non-directories, non-regular files, files above 8 MiB, and payloads whose magic bytes disagree with the extension are refused.
- The journal records the `spore-session://<session>/<name>` reference and the media type. The reference is meaningful only for its own session.
- The harness prunes session images at startup after preparing the state layout and before loading history. Images whose modification time is at least three days old are deleted. Empty `images/` directories are removed. Non-image files and symbolic links are never deleted or followed. Individual file failures are ignored.
- Retained session images are capped at 256 MiB in total. When the cap is exceeded, least-recently-used files are evicted until the total is under the cap. This eviction applies even to images younger than three days.

## Routes

| Route | Images |
| --- | --- |
| OpenAI chat completions | supported, as `image_url` parts with a data URL |
| Anthropic messages | supported, as `image` blocks with a base64 source |
| Claude subscription | supported, because it uses the messages route |
| OpenAI responses | refused |
| Codex subscription | supported, as `input_image` parts on its existing responses route |

A refused route returns an error that names the missing capability. It never drops the image silently and never switches route.

## Journal

The user message record keeps each image's media type and source. For a session image, `data` is written as an empty string and the bytes stay in `sessions/<session>/images/`; this keeps the append-only journal bounded. Before writing, the harness confirms that the referenced file exists and belongs to that journal's image directory. Existing journals that embed base64 payloads remain readable and unchanged.

When history is loaded, empty session-image payloads are filled from the referenced files. The loaded bytes still pass the regular-file, size, and magic-byte checks. If a file is missing or was pruned, that image part is dropped; the prompt text keeps its `[Image N]` marker, and the rest of the session loads normally. A resumed session replays present images to the same route. Replay to a route that does not accept images fails visibly.

## Costs and limits

- Images are billed as input by the provider. The console does not show a separate image cost.
- The request estimate counts the base64 text, which is conservative.
- An image that already fits the 8 MiB attachment cap is not resized, recompressed, or transcoded. An oversized clipboard image is downscaled and re-encoded before storage. A provider that rejects an attached image reports the rejection.

## Current gaps

- Sent transcript images remain portable half-block thumbnails of up to 96 columns and 10 image rows; only the pending preview can use native graphics.
- Attachment paths are not offered by a picker. Type the relative path.
- Live provider image acceptance is unverified. The mapping is covered by unit tests on the payload.
