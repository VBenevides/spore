//! Read-only interaction identities from append-only session records.
use crate::application::{last_prompt_tokens, regular_usage, usage_values};
use serde::Deserialize;
use serde_json::Value;
use spore_agent::{
    SessionStore,
    journal::{kind, role},
};
use spore_models::{ImagePart, Message};
use spore_protocol::{Page, timer::TimerTokens};
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FavoriteRecord {
    #[serde(rename = "type")]
    kind: String,
    prompt_id: u64,
    favorite: bool,
}
/// A normal user message or a detached side conversation starts a display page.
pub fn is_page_start(record: &Value) -> Option<bool> {
    if kind(record) == Some("message") && role(record) == Some("user") {
        Some(false)
    } else if matches!(record["type"].as_str(), Some("btw_message" | "btw_pending")) {
        Some(true)
    } else {
        None
    }
}

/// Raw page spans, including a page whose prompt was withdrawn. The previous
/// page still ends at that start, so its token and timing boundaries stay exact.
fn all_page_bounds(records: &[Value]) -> Vec<(usize, usize, bool)> {
    let mut bounds = Vec::new();
    let mut current: Option<(usize, bool)> = None;
    for (position, record) in records.iter().enumerate() {
        let Some(detached) = is_page_start(record) else {
            continue;
        };
        // A continuation of the current detached thread does not open a page.
        if let Some((_, true)) = current
            && detached
        {
            continue;
        }
        if let Some((start, detached)) = current.replace((position, detached)) {
            bounds.push((start, position, detached));
        }
    }
    if let Some((start, detached)) = current {
        bounds.push((start, records.len(), detached));
    }
    bounds
}

/// Prompt identities that a quick cancellation withdrew before any model or
/// tool effect. The marker stays durable, but the prompt never reaches context.
fn withdrawn_prompts(records: &[Value]) -> HashSet<u64> {
    records
        .iter()
        .filter(|record| record["type"] == "prompt_withdrawn")
        .filter_map(|record| record["prompt_id"].as_u64())
        .collect()
}

/// Page spans as `(start, end_exclusive, detached)`. A detached side session
/// owns exactly one thread page: consecutive `btw_message` exchanges extend the
/// page instead of opening new ones. A normal user message always closes the
/// current page (detached or not) and starts the next non-detached page. A
/// withdrawn prompt keeps its end boundary but loses its page.
pub fn page_bounds(records: &[Value]) -> Vec<(usize, usize, bool)> {
    let withdrawn = withdrawn_prompts(records);
    all_page_bounds(records)
        .into_iter()
        .filter(|(start, _, _)| !withdrawn.contains(&((start + 1) as u64)))
        .collect()
}

const MAX_BTW_PROMPT: usize = 256 * 1024;
const MAX_BTW_REPLY: usize = 1024 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BtwRecord {
    #[serde(rename = "type")]
    kind: String,
    prompt: String,
    reply: String,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct BtwPendingRecord {
    #[serde(rename = "type")]
    kind: String,
    prompt: String,
}
fn btw(records: &[Value]) -> io::Result<()> {
    for record in records {
        if record["type"] == "btw_pending" {
            let entry: BtwPendingRecord =
                serde_json::from_value(record.clone()).map_err(io::Error::other)?;
            if entry.kind != "btw_pending" || entry.prompt.len() > MAX_BTW_PROMPT {
                return Err(io::Error::other("invalid detached pending record"));
            }
            continue;
        }
        if record["type"] != "btw_message" {
            continue;
        }
        let entry: BtwRecord = serde_json::from_value(record.clone()).map_err(io::Error::other)?;
        if entry.kind != "btw_message"
            || entry.prompt.len() > MAX_BTW_PROMPT
            || entry.reply.len() > MAX_BTW_REPLY
        {
            return Err(io::Error::other("invalid detached message record"));
        }
    }
    Ok(())
}

fn favorites(records: &[Value]) -> io::Result<BTreeMap<u64, bool>> {
    // A withdrawn page is no longer displayed, but its durable favorite still
    // names a real prompt. Accept it so the old marker cannot invalidate the
    // journal. Detached pages keep their own start records here as well.
    let prompts = all_page_bounds(records)
        .into_iter()
        .map(|(start, _, _)| (start + 1) as u64)
        .collect::<HashSet<_>>();
    let mut favorites = BTreeMap::new();
    for record in records {
        if record["type"] != "page_favorite" {
            continue;
        }
        let entry: FavoriteRecord =
            serde_json::from_value(record.clone()).map_err(io::Error::other)?;
        if entry.kind != "page_favorite" || !prompts.contains(&entry.prompt_id) {
            return Err(io::Error::other("favorite refers to an unknown prompt"));
        }
        favorites.insert(entry.prompt_id, entry.favorite);
    }
    Ok(favorites)
}
pub fn set_favorite(
    store: &mut dyn SessionStore,
    prompt_id: u64,
    favorite: bool,
) -> io::Result<Page> {
    set_favorite_with_archive(store, None, prompt_id, favorite)
}

/// Save a favorite after exact validation of archived user messages.
pub fn set_favorite_with_archive(
    store: &mut dyn SessionStore,
    archive: Option<&crate::sessions::ArchiveReader>,
    prompt_id: u64,
    favorite: bool,
) -> io::Result<Page> {
    validate_metadata_with_archive(store.records(), archive)?;
    let mut page = index_with_archive(store.records(), archive)
        .into_iter()
        .find(|p| p.prompt_id == prompt_id)
        .ok_or_else(|| io::Error::other("prompt identity does not exist"))?;
    if page.favorite != favorite {
        store.append(
            serde_json::json!({"type":"page_favorite","prompt_id":prompt_id,"favorite":favorite}),
        )?;
        page.favorite = favorite;
    }
    Ok(page)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TimingRecord {
    #[serde(rename = "type")]
    kind: String,
    prompt_id: u64,
    elapsed_ms: u64,
    status: String,
}
/// A page is the durable user message that started an interaction. Older
/// journals saved a recovery line as a user message and finished the
/// interrupted turn around it, so a terminal timing may arrive after a later
/// page started; it still belongs to the page it names. A timing for a page
/// that never started, a second timing for one page, an unknown field, or a
/// non-terminal status stays invalid.
fn timings(records: &[Value]) -> io::Result<BTreeMap<u64, u64>> {
    let mut started = HashSet::new();
    let mut timings = BTreeMap::new();
    for (i, r) in records.iter().enumerate() {
        if kind(r) == Some("message") && role(r) == Some("user") {
            started.insert((i + 1) as u64);
        }
        if r["type"] != "interaction_timing" {
            continue;
        }
        let entry: TimingRecord = serde_json::from_value(r.clone()).map_err(io::Error::other)?;
        if entry.kind != "interaction_timing"
            || !started.contains(&entry.prompt_id)
            || !matches!(entry.status.as_str(), "completed" | "failed" | "cancelled")
            || timings.insert(entry.prompt_id, entry.elapsed_ms).is_some()
        {
            return Err(io::Error::other("invalid or duplicate interaction timing"));
        }
    }
    Ok(timings)
}
pub fn elapsed_ms(records: &[Value], prompt_id: u64) -> io::Result<Option<u64>> {
    Ok(timings(records)?.get(&prompt_id).copied())
}
/// Tokens one interaction actually spent: regular model output plus the change
/// the request made to the measured context. Auxiliary compaction and
/// speculation usage is never attributed to the page.
pub fn turn_tokens(records: &[Value], prompt_id: u64) -> io::Result<TimerTokens> {
    let (start, end) = page_bounds(records)
        .into_iter()
        .find(|(start, _, _)| (start + 1) as u64 == prompt_id)
        .map(|(start, end, _)| (start, end))
        .ok_or_else(|| io::Error::other("prompt identity does not exist"))?;
    Ok(span_tokens(
        last_prompt_tokens(&records[..start]),
        &records[start..end],
    ))
}

fn span_tokens(before: Option<u64>, page: &[Value]) -> TimerTokens {
    let mut output_tokens = 0_u64;
    let mut after = None;
    for record in page {
        if !regular_usage(record) {
            continue;
        }
        let Some((input, output, read, write)) = usage_values(record) else {
            continue;
        };
        output_tokens = output_tokens.saturating_add(output);
        let prompt = input.saturating_add(read).saturating_add(write);
        if prompt > 0 {
            after = Some(prompt);
        }
    }
    TimerTokens {
        output_tokens,
        context_delta: match (before, after) {
            // A journal with no earlier usage started that page from an empty
            // context, so the whole measured prompt is growth.
            (None, Some(after)) => after as i64,
            (Some(before), Some(after)) if before != after => after as i64 - before as i64,
            _ => 0,
        },
    }
}

/// The duration and tokens of every page, in the order of [`page_bounds`].
/// Detached pages have neither. Call this after the metadata was validated.
pub fn page_timers(records: &[Value]) -> io::Result<Vec<(Option<u64>, TimerTokens)>> {
    let timings = timings(records)?;
    let mut before = None;
    let mut scanned = 0;
    Ok(page_bounds(records)
        .into_iter()
        .map(|(start, end, detached)| {
            before = last_prompt_tokens(&records[scanned..start]).or(before);
            scanned = start;
            if detached {
                return (None, TimerTokens::default());
            }
            let prompt_id = (start + 1) as u64;
            (
                timings.get(&prompt_id).copied(),
                span_tokens(before, &records[start..end]),
            )
        })
        .collect())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointRecord {
    #[serde(rename = "type")]
    kind: String,
    through: u64,
    active_from: u64,
    summary: String,
    #[serde(default)]
    preserved_users: Option<Vec<Message>>,
    #[serde(default, rename = "context_tokens")]
    _context_tokens: Option<u64>,
}
struct Checkpoint {
    through: u64,
    active_from: usize,
    summary: String,
    preserved_users: Vec<Message>,
    position: usize,
}
/// Image retention deletes referenced files, so a checkpoint that can no longer
/// rehydrate an image may keep fewer than the journal. It may never add,
/// reorder, or change one.
fn images_are_journal_subset(preserved: &[ImagePart], journal: &[ImagePart]) -> bool {
    let mut journal = journal.iter();
    preserved
        .iter()
        .all(|image| journal.by_ref().any(|candidate| candidate == image))
}
fn checkpoint_with_archive(
    records: &[Value],
    archive: Option<&crate::sessions::ArchiveReader>,
) -> io::Result<Option<Checkpoint>> {
    let mut latest: Option<Checkpoint> = None;
    let mut reset = None;
    for (position, record) in records.iter().enumerate() {
        if record["type"] == "context_checkpoint_reset" {
            if record.as_object().is_none_or(|fields| fields.len() != 2)
                || record["through"].as_u64() != Some(position as u64)
            {
                return Err(io::Error::other("invalid context checkpoint reset"));
            }
            reset = Some(position);
        }
    }
    let mut prompts = Vec::new();
    for (position, record) in records.iter().enumerate() {
        if kind(record) == Some("message") && role(record) == Some("user") {
            prompts.push((position + 1) as u64);
        }
        if record["type"] != "context_checkpoint" || reset.is_some_and(|reset| position < reset) {
            continue;
        }
        let invalid = || io::Error::other("invalid context checkpoint; original journal retained");
        let mut entry = CheckpointRecord::deserialize(record).map_err(io::Error::other)?;
        let through = entry.through;
        let active_from = entry.active_from;
        let summary = entry.summary;
        let record_cut = entry.preserved_users.is_some();
        if entry.kind != "context_checkpoint"
            || summary.trim().is_empty()
            || (!record_cut && !prompts.windows(2).any(|p| p == [through, active_from]))
            || latest
                .as_ref()
                .is_some_and(|c| active_from <= c.active_from as u64)
        {
            return Err(invalid());
        }
        if let Some(users) = &mut entry.preserved_users {
            let start = usize::try_from(active_from)
                .map_err(|_| invalid())?
                .checked_sub(1)
                .ok_or_else(invalid)?;
            if start >= position || through >= active_from {
                return Err(invalid());
            }
            // The retained suffix may begin with a continuation, which reaches
            // the model as a user message without opening a page.
            let retained_role = match kind(&records[start]) {
                Some("continuation") => Some("user"),
                Some("message") => role(&records[start]),
                _ => None,
            };
            if prompts
                .iter()
                .copied()
                .filter(|id| *id < active_from)
                .rev()
                .nth(usize::from(retained_role != Some("user")))
                .unwrap_or(0)
                != through
                || !matches!(retained_role, Some("assistant" | "user"))
            {
                return Err(invalid());
            }
            let previous_start = latest.as_ref().map_or(0, |c| c.active_from - 1);
            let full_previous = latest
                .as_ref()
                .map_or_else(Vec::new, |c| c.preserved_users.clone());
            let active_previous = latest.as_ref().map_or(0, |c| {
                spore_agent::active_preserved_users(
                    records,
                    c.through,
                    c.active_from as u64,
                    c.preserved_users.len(),
                )
            });
            let mut expected =
                full_previous[full_previous.len().saturating_sub(active_previous)..].to_vec();
            let mut expected_legacy = full_previous;
            let mut prefix = Vec::<Message>::new();
            let mut suffix = Vec::<Message>::new();
            for (index, record) in records[..position].iter().enumerate() {
                if index >= previous_start
                    && index < start
                    && kind(record) == Some("message")
                    && role(record) == Some("user")
                {
                    // Archived user text is read only for the exact checkpoint
                    // comparison. Never substitute an empty message or a digest.
                    let original;
                    let record = if crate::sessions::is_stub(record) {
                        let archive = archive.ok_or_else(|| {
                            io::Error::other("archived user validation requires the journal reader")
                        })?;
                        original = archive.read(index, index + 1)?;
                        original.first().ok_or_else(invalid)?
                    } else {
                        record
                    };
                    let message =
                        Message::deserialize(&record["message"]).map_err(io::Error::other)?;
                    expected_legacy.push(message.clone());
                    expected.push(message);
                }
                if index >= previous_start
                    && index < start
                    && spore_agent::continuation::is_continuation(record)
                {
                    let message = spore_agent::continuation::message(record)?;
                    expected_legacy.push(message.clone());
                    expected.push(message);
                }
                if index >= previous_start
                    && record["type"] == "steering"
                    && record["prompt_id"]
                        .as_u64()
                        .is_some_and(|id| id < active_from)
                    && !latest.as_ref().is_some_and(|c| {
                        index < c.position
                            && record["prompt_id"]
                                .as_u64()
                                .is_some_and(|id| id < c.active_from as u64)
                    })
                {
                    let text = record["text"].as_str().ok_or_else(invalid)?;
                    let last = expected.last_mut().ok_or_else(invalid)?;
                    spore_agent::steering::append(last, text);
                    if let Some(last) = expected_legacy.last_mut() {
                        spore_agent::steering::append(last, text);
                    }
                }
                let message = if spore_agent::continuation::is_continuation(record) {
                    Some(spore_agent::continuation::message(record)?)
                } else if matches!(kind(record), Some("message" | "tool_outcome")) {
                    // An archived stub carries only its role and its call
                    // identities, so the pairing check reads it through the
                    // accessor instead of deserializing an empty message.
                    crate::sessions::message(record)?
                } else if record["type"] == "tool_reconciliation" {
                    Some(crate::recovery::message(record)?)
                } else {
                    None
                };
                if let Some(message) = message {
                    if index >= start {
                        suffix.push(message);
                    } else {
                        prefix.push(message);
                    }
                }
            }
            // History rehydrates session images, while journal messages keep only
            // their source references. Compare those images in journal form and
            // restore from the canonical reference, never checkpoint payloads.
            for message in users
                .iter_mut()
                .chain(expected.iter_mut())
                .chain(expected_legacy.iter_mut())
            {
                for image in message.images.iter_mut() {
                    if image.source.as_deref().is_some_and(|source| {
                        source.starts_with(crate::attachments::SESSION_IMAGE_PREFIX)
                    }) {
                        image.data.clear();
                    }
                }
            }
            // Image retention can delete a referenced file, so the checkpoint can
            // no longer rehydrate that image and omits it. Text, steering, and
            // every other field still have to match exactly.
            let matches = |expected: &[Message]| {
                users.len() == expected.len()
                    && users.iter().zip(expected).all(|(user, original)| {
                        let mut candidate = original.clone();
                        candidate.images = user.images.clone();
                        candidate == *user
                            && images_are_journal_subset(&user.images, &original.images)
                    })
            };
            // New checkpoints drop users archived by an earlier checkpoint.
            // Older journals kept the cumulative list, so accept that shape too.
            let users_match = matches(&expected) || matches(&expected_legacy);
            if !users_match
                || !spore_agent::complete_context_groups(&suffix)
                || !spore_agent::complete_context_groups(&prefix)
            {
                return Err(invalid());
            }
        }
        latest = Some(Checkpoint {
            through,
            active_from: usize::try_from(active_from).map_err(|_| invalid())?,
            summary,
            preserved_users: entry.preserved_users.unwrap_or_default(),
            position,
        });
    }
    Ok(latest)
}
/// Validate display records before a trusted read or mutation. Conversation text is not parsed here.
pub fn validate_metadata(records: &[Value]) -> io::Result<()> {
    validate_metadata_with_archive(records, None)
}

/// Validate metadata and compare archived user messages with their original
/// journal records. A missing reader fails closed when a user record is a stub.
pub fn validate_metadata_with_archive(
    records: &[Value],
    archive: Option<&crate::sessions::ArchiveReader>,
) -> io::Result<()> {
    validate_non_checkpoint(records)?;
    checkpoint_with_archive(records, archive).map(|_| ())
}

fn validate_non_checkpoint(records: &[Value]) -> io::Result<()> {
    crate::branching::validate(records)?;
    crate::recovery::inspect(records)?;
    spore_agent::steering::validate_records(records)?;
    spore_agent::continuation::validate(records)?;
    btw(records)?;
    withdrawals(records)?;
    favorites(records)?;
    timings(records)?;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WithdrawalRecord {
    #[serde(rename = "type")]
    kind: String,
    prompt_id: u64,
}

/// Record types that may follow a prompt when the turn failed before any
/// reply or tool effect. A withdrawal must never hide model output, a tool
/// effect, or a steering edit.
fn withdrawable_after_prompt(record: &Value) -> bool {
    matches!(
        record["type"].as_str(),
        Some(
            "interaction_timing"
                | "usage"
                | "provider_failure"
                | "empty_reply"
                | "turn_failure"
                | "btw_message"
        )
    )
}

/// True when `prompt_id` names a user message at or before `end`, and every
/// record between that message and `end` is failure metadata that proves no
/// model reply or tool effect. `end` is exclusive.
pub(crate) fn can_withdraw_prompt(records: &[Value], prompt_id: u64, end: usize) -> bool {
    let Some(index) = prompt_id
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
    else {
        return false;
    };
    if index >= end || end > records.len() {
        return false;
    }
    if kind(&records[index]) != Some("message") || role(&records[index]) != Some("user") {
        return false;
    }
    if records[..end].iter().any(|record| {
        record["type"] == "prompt_withdrawn" && record["prompt_id"].as_u64() == Some(prompt_id)
    }) {
        return false;
    }
    records[index + 1..end]
        .iter()
        .all(withdrawable_after_prompt)
}

fn withdrawals(records: &[Value]) -> io::Result<HashSet<u64>> {
    let mut seen = HashSet::new();
    for (index, record) in records.iter().enumerate() {
        if record["type"] != "prompt_withdrawn" {
            continue;
        }
        let entry: WithdrawalRecord =
            serde_json::from_value(record.clone()).map_err(io::Error::other)?;
        if entry.kind != "prompt_withdrawn"
            || !can_withdraw_prompt(records, entry.prompt_id, index)
            || !seen.insert(entry.prompt_id)
        {
            return Err(io::Error::other("invalid prompt withdrawal"));
        }
    }
    Ok(seen)
}

/// Check whether only the compacted checkpoint is unusable. Validate the full
/// original history before permitting a durable reset. Other corruption fails.
pub(crate) fn needs_checkpoint_reset(
    records: &[Value],
    archive: Option<&crate::sessions::ArchiveReader>,
) -> io::Result<bool> {
    if checkpoint_with_archive(records, archive).is_ok() {
        return Ok(false);
    }
    // A reset restores original context. Check the original records, not their
    // metadata, before allowing the durable reset.
    if let Some(archive) = archive {
        let mut full = archive.read(0, archive.archived())?;
        full.extend_from_slice(&records[archive.archived()..]);
        return needs_checkpoint_reset(&full, None);
    }
    validate_non_checkpoint(records)?;
    // A malformed recovery marker is not an invalid checkpoint fallback.
    let mut full = records.to_vec();
    full.push(serde_json::json!({"type":"context_checkpoint_reset","through":records.len()}));
    let messages = restore(&full)?;
    if !spore_agent::complete_context_groups(&messages) {
        return Err(io::Error::other(
            "original context contains incomplete tool groups",
        ));
    }
    Ok(true)
}
/// Reconstruct effective model context without rewriting any saved page.
pub fn restore(records: &[Value]) -> io::Result<Vec<Message>> {
    restore_with_archive(records, None)
}

/// Restore active context while validating archived users against the journal.
pub fn restore_with_archive(
    records: &[Value],
    archive: Option<&crate::sessions::ArchiveReader>,
) -> io::Result<Vec<Message>> {
    validate_non_checkpoint(records)?;
    let withdrawn = withdrawn_prompts(records);
    let checkpoint = checkpoint_with_archive(records, archive)?;
    let mut messages = Vec::new();
    if let Some(c) = &checkpoint {
        let mut summary = Message::user(&c.summary);
        summary.role = "assistant".into();
        messages.push(summary);
        messages.extend(c.preserved_users.iter().cloned());
    }
    let start = checkpoint.as_ref().map_or(0, |c| c.active_from - 1);
    for (index, record) in records.iter().enumerate().skip(start) {
        if withdrawn.contains(&((index + 1) as u64)) {
            continue;
        }
        if record["type"] == "tool_reconciliation" {
            messages.push(crate::recovery::message(record)?);
        }
        if record["type"] == "steering" {
            if checkpoint.as_ref().is_some_and(|c| {
                index < c.position
                    && !c.preserved_users.is_empty()
                    && record["prompt_id"]
                        .as_u64()
                        .is_some_and(|id| id < c.active_from as u64)
            }) {
                continue;
            }
            let message = messages
                .iter_mut()
                .rfind(|message| message.role == "user")
                .ok_or_else(|| io::Error::other("steering lacks a current prompt"))?;
            spore_agent::steering::append(
                message,
                record["text"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("invalid steering text"))?,
            );
        }
        if matches!(kind(record), Some("message" | "tool_outcome"))
            && crate::sessions::is_stub(record)
        {
            let archive = archive
                .ok_or_else(|| io::Error::other("archived message requires the journal reader"))?;
            let original = archive.read(index, index + 1)?;
            let original = original
                .first()
                .ok_or_else(|| io::Error::other("archived message is missing"))?;
            messages.push(Message::deserialize(&original["message"]).map_err(io::Error::other)?);
        } else if spore_agent::continuation::is_continuation(record) {
            messages.push(spore_agent::continuation::message(record)?);
        } else if matches!(kind(record), Some("message" | "tool_outcome")) {
            messages.push(Message::deserialize(&record["message"]).map_err(io::Error::other)?);
        }
    }
    Ok(messages)
}

/// First record that still belongs to model context. Records before this index
/// are covered by the latest context checkpoint and never reach a request, so
/// they are display-only.
pub fn archived_end(records: &[Value]) -> io::Result<usize> {
    archived_end_with_archive(records, None)
}

/// Find the active boundary with exact validation of archived user messages.
pub fn archived_end_with_archive(
    records: &[Value],
    archive: Option<&crate::sessions::ArchiveReader>,
) -> io::Result<usize> {
    Ok(checkpoint_with_archive(records, archive)?
        .map_or(0, |checkpoint| checkpoint.active_from.saturating_sub(1)))
}

pub fn index(records: &[Value]) -> Vec<Page> {
    index_with_archive(records, None)
}

/// Derive page metadata using the reader for archived user validation.
pub fn index_with_archive(
    records: &[Value],
    archive: Option<&crate::sessions::ArchiveReader>,
) -> Vec<Page> {
    let favorites = favorites(records).unwrap_or_default();
    let checkpoint = checkpoint_with_archive(records, archive).ok().flatten();
    let known = checkpoint.is_some()
        || records
            .first()
            .is_some_and(|r| r["page_context_version"] == 1);
    page_bounds(records)
        .into_iter()
        .enumerate()
        .map(|(index, (start, _, detached))| {
            let prompt_id = (start + 1) as u64;
            Page {
                index,
                prompt_id,
                favorite: favorites.get(&prompt_id).copied().unwrap_or(false),
                archived: if detached {
                    Some(false)
                } else {
                    known.then_some(checkpoint.as_ref().is_some_and(|c| prompt_id <= c.through))
                },
                detached,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn user(text: &str) -> Value {
        json!({"type":"message","message":{"role":"user","text":text}})
    }

    fn assistant(text: &str) -> Value {
        json!({"type":"message","message":{"role":"assistant","text":text}})
    }

    fn exchange(prompt: &str, reply: &str) -> Value {
        json!({"type":"btw_message","prompt":prompt,"reply":reply})
    }

    #[test]
    fn detached_exchanges_share_one_thread_page() {
        let records = vec![
            user("main question"),
            assistant("main answer"),
            exchange("side q1", "side a1"),
            exchange("side q2", "side a2"),
            exchange("side q3", "side a3"),
        ];
        assert_eq!(page_bounds(&records), vec![(0, 2, false), (2, 5, true)]);
        let pages = index(&records);
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].index, 0);
        assert!(!pages[0].detached);
        assert_eq!(pages[1].index, 1);
        assert!(pages[1].detached);
        assert_eq!(pages[1].prompt_id, 3);
        assert_eq!(pages[1].archived, Some(false));
    }

    #[test]
    fn a_normal_message_after_side_exchanges_opens_a_new_page() {
        let records = vec![
            user("main question"),
            assistant("main answer"),
            exchange("side q1", "side a1"),
            exchange("side q2", "side a2"),
            user("follow up"),
        ];
        assert_eq!(
            page_bounds(&records),
            vec![(0, 2, false), (2, 4, true), (4, 5, false)]
        );
        let pages = index(&records);
        assert_eq!(pages.len(), 3);
        assert!(pages[1].detached);
        assert_eq!(pages[1].prompt_id, 3);
        assert!(!pages[2].detached);
        assert_eq!(pages[2].prompt_id, 5);
    }

    #[test]
    fn a_withdrawn_prompt_is_not_context_and_does_not_open_a_page() {
        let records = vec![
            user("first"),
            assistant("answer"),
            user("forget me"),
            json!({"type":"interaction_timing","prompt_id":3,"elapsed_ms":2_000,"status":"cancelled"}),
            json!({"type":"prompt_withdrawn","prompt_id":3}),
        ];
        assert!(validate_metadata(&records).is_ok());
        assert_eq!(page_bounds(&records), vec![(0, 2, false)]);
        let restored = restore(&records).unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].text, "first");
        assert_eq!(restored[1].text, "answer");
        assert_eq!(index(&records).len(), 1);
    }

    #[test]
    fn a_withdrawal_cannot_hide_a_model_or_tool_effect() {
        for effect in [
            assistant("reply"),
            json!({"type":"output_text","text":"partial reply"}),
            json!({"type":"reasoning","text":"partial thought"}),
            json!({"type":"tool_intent","id":"call","name":"read"}),
            json!({"type":"exec_intent","id":"shell","command":"true"}),
        ] {
            let records = vec![
                user("forget me"),
                effect,
                json!({"type":"prompt_withdrawn","prompt_id":1}),
            ];
            assert!(
                !can_withdraw_prompt(&records, 1, 2),
                "the withdrawal hid a model or tool effect"
            );
            assert!(
                restore(&records).is_err(),
                "the withdrawal hid a model or tool effect"
            );
        }
    }

    #[test]
    fn both_interrupted_work_literals_restore_without_rewriting_history() {
        for text in [
            "Continue the interrupted task",
            "Continue the interrupted work",
        ] {
            let records = vec![
                user("current task"),
                spore_agent::continuation::record(text),
                assistant("done"),
            ];
            let restored = restore(&records).unwrap();
            assert_eq!(restored[1].role, "user");
            assert_eq!(restored[1].text, text);
            assert_eq!(index(&records).len(), 1);
        }
    }

    #[test]
    fn a_continuation_is_context_and_never_a_page() {
        let records = vec![
            user("current task"),
            json!({"type":"continuation","text":"Continue the interrupted work"}),
            assistant("done"),
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":4_000,"status":"completed"}),
        ];
        assert_eq!(page_bounds(&records), vec![(0, 4, false)]);
        assert_eq!(index(&records).len(), 1);
        let restored = restore(&records).unwrap();
        assert_eq!(restored.len(), 3);
        assert_eq!(restored[1].role, "user");
        assert_eq!(restored[1].text, "Continue the interrupted work");
        assert_eq!(elapsed_ms(&records, 1).unwrap(), Some(4_000));
    }

    #[test]
    fn a_late_terminal_timing_belongs_to_the_page_it_names() {
        // Older writers saved a recovery line as a user message and wrote the
        // interrupted turn's timing after it. The timing still belongs to the
        // page it names, and only to that page.
        let records = vec![
            user("fix the bug"),
            user("Continue the interrupted work"),
            assistant("fixed"),
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":509_743,"status":"completed"}),
        ];
        assert!(validate_metadata(&records).is_ok());
        assert_eq!(index(&records).len(), 2);
        assert_eq!(elapsed_ms(&records, 1).unwrap(), Some(509_743));
        assert_eq!(elapsed_ms(&records, 2).unwrap(), None);

        let mut duplicate = records.clone();
        duplicate.push(
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":1,"status":"completed"}),
        );
        assert!(elapsed_ms(&duplicate, 1).is_err());

        let mut future = records.clone();
        future.push(
            json!({"type":"interaction_timing","prompt_id":9,"elapsed_ms":1,"status":"completed"}),
        );
        assert!(elapsed_ms(&future, 1).is_err());

        let mut running = records.clone();
        running[3] =
            json!({"type":"interaction_timing","prompt_id":1,"elapsed_ms":1,"status":"running"});
        assert!(elapsed_ms(&running, 1).is_err());
    }

    #[test]
    fn a_checkpoint_can_start_its_retained_suffix_with_a_continuation() {
        let records = vec![
            json!({"type":"session","page_context_version":1}),
            json!({"type":"continuation","text":"Continue the interrupted work"}),
            assistant("more work"),
            json!({
                "type":"context_checkpoint",
                "through":0,
                "active_from":2,
                "summary":"Earlier work",
                "preserved_users":[]
            }),
        ];
        assert!(validate_metadata(&records).is_ok());
        let restored = restore(&records).unwrap();
        assert_eq!(restored.len(), 3);
        assert_eq!(restored[0].role, "assistant");
        assert_eq!(restored[1].text, "Continue the interrupted work");
        assert_eq!(restored[2].text, "more work");
    }
}
