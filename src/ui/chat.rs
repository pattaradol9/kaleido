//! The AI assistant page: a chat with the open cluster through the agent in [`crate::ai`].
//!
//! The agent loop is a UI-driven step machine: the transcript is the state, [`poll`] moves it
//! forward one task at a time, and write tools wait for the user's approval card in [`page`].

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use eframe::egui::{self, Align, Key, Layout, RichText, Stroke};
use egui_commonmark::CommonMarkCache;
use serde::{Deserialize, Serialize};

use crate::ai::agent::{AgentContext, system_prompt};
use crate::ai::tools::ToolOptions;
use crate::ai::{AttachedImage, Provider, ToolCall, TurnOutput};
use crate::app::{Action, App, ClusterView, ConnState};
use crate::catalog::ClusterEntry;
use crate::k8s::conn::Connection;
use crate::k8s::kinds::{self, Page};
use crate::k8s::portforward::Target;
use crate::settings::Settings;
use crate::task::{self, Task};
use crate::theme::Palette;
use crate::theme::Weight as _;

use super::{margin, margin_xy, radius, size, space};

/// How many tool rounds one request may take before the assistant gives up.
const MAX_ITERATIONS: usize = 10;

/// The newest tool results sent to the provider in full; older ones are compacted.
const RECENT_TOOL_RESULTS: usize = 8;

/// The cap, in characters, on a tool result older than [`RECENT_TOOL_RESULTS`] when it goes on
/// the wire. The transcript is resent on every turn, so one huge early result would otherwise
/// keep every following turn slow and expensive; the newest results — the ones the assistant is
/// reasoning about — keep their full detail.
const COMPACT_RESULT_CAP: usize = 2_000;

/// Kinds named in the system prompt, at most.
const PROMPT_KINDS: usize = 60;

/// What the transcript reserves for the composer before its size has been measured once. After
/// the first frame the reservation is the card's own measured height, so it stays right whatever
/// the staged images, the text and the error line make of it.
const COMPOSER_RESERVE: f32 = 120.0;

/// The input field's id, so the suggestion chips can put the focus back in it.
const INPUT_ID: &str = "ai-chat-input";

/// A staged or transcript image thumbnail, in points.
const ATTACH_THUMB: f32 = 64.0;
const MESSAGE_THUMB: f32 = 96.0;

/// Width of the composer's model select.
const MODEL_SELECT_WIDTH: f32 = 180.0;

/// The cap, in points, on one table column: content wider than this is clipped, so one long
/// name cannot stretch an answer's table across the whole transcript.
const TABLE_COLUMN_MAX: f32 = 320.0;

/// The widest a table card may be, whatever its columns hold.
const TABLE_MAX_WIDTH: f32 = 640.0;

/// The longest edge an attached image keeps; anything longer is downscaled before it is staged.
const MAX_EDGE: u32 = 2000;

/// The widest one side of an attached image may decode at.
const MAX_PIXELS: u32 = 8192;

/// One attached image file may weigh this much before it is refused.
const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;

/// How many images may be staged on the composer at once.
const MAX_ATTACHMENTS: usize = 6;

/// How many messages a conversation keeps; older ones are dropped on load and save.
const MAX_HISTORY: usize = 200;

/// How many sessions a cluster's chat directory keeps; saving past the cap deletes the oldest
/// session files, never the active one.
const MAX_SESSIONS: usize = 50;

/// A session's title — its first user message — is kept this many characters at most.
const TITLE_CAP: usize = 60;

/// How many sessions the history dropdown lists.
const MAX_SHOWN_SESSIONS: usize = 20;

/// Width of the history dropdown.
const HISTORY_WIDTH: f32 = 460.0;

/// The delete button's square hit area, at every history row's right edge.
const DELETE_HIT: f32 = 20.0;

/// The total base64 weight of images a restored conversation may carry; whole exchange groups
/// are dropped, oldest first, until the transcript is under it.
const IMAGE_BUDGET: usize = 32 * 1024 * 1024;

/// How long a dirty conversation waits before its file is rewritten again. Images make the file
/// heavy, so routine saves wait out this quiet period instead of writing on every dirty frame.
const SAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// How many decoded image textures the chat keeps at most; the oldest goes when a new one lands.
const TEXTURE_CACHE_MAX: usize = 32;

/// One line of the transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    /// User text, assistant markdown, or a tool call's result body.
    pub text: String,
    /// One human-readable line describing a [`Role::Tool`] message's call, for its card.
    pub summary: String,
    /// The call a [`Role::Tool`] message reports on.
    pub call: Option<ToolCall>,
    /// The tool call's outcome once it has ended; `None` while it runs.
    pub ok: Option<bool>,
    /// A write tool waiting for the user's Approve or Reject.
    pub pending: bool,
    /// The RBAC precheck said no, so the call never ran.
    pub denied: bool,
    /// Images the user attached to this message.
    #[serde(default)]
    pub images: Vec<AttachedImage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    User,
    Assistant,
    Tool,
}

/// What a tool execution yielded, kept on the transcript as plain text.
pub struct ToolOutcome {
    pub ok: bool,
    pub body: String,
}

/// The pre-sessions layout: a cluster's one conversation in a single file. It is loaded once as
/// the initial session and rewritten into [`SavedSession`] files by the first save, after which
/// the legacy file is deleted.
#[derive(Serialize, Deserialize)]
struct LegacyChat {
    version: u32,
    messages: Vec<ChatMessage>,
}

/// One session as it is written to and read from its file.
#[derive(Serialize, Deserialize)]
struct SavedSession {
    version: u32,
    /// The session id, a unix-millis string that names the file.
    id: String,
    /// When the session started, in unix millis.
    started: u64,
    /// The first user message, capped, shown in the history dropdown.
    title: String,
    messages: Vec<ChatMessage>,
}

/// One listed session, as the index keeps it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionEntry {
    id: String,
    started: u64,
    title: String,
}

/// A cluster's session index, rewritten on every save: the sessions newest first, with sessions
/// that hold no messages left out. Small enough to list the history dropdown from.
#[derive(Serialize, Deserialize)]
struct SessionIndex {
    version: u32,
    sessions: Vec<SessionEntry>,
}

/// One cluster conversation's state, on [`ClusterView`] beside the other pages' state.
pub struct ChatState {
    /// The active session's id — a unix-millis string that names its file in the cluster's chat
    /// directory, beside the session index.
    pub session: String,
    /// When the active session started, in unix millis; kept on the index and in the session file.
    pub session_started: u64,
    /// The cluster's pre-sessions chat file has been loaded into this state and must be deleted
    /// once a successful save has written it into the new layout. See [`ChatState::load`].
    pub legacy_migrate: bool,
    pub messages: Vec<ChatMessage>,
    pub input: String,
    /// Images staged on the composer, not sent yet.
    pub attachments: Vec<AttachedImage>,
    /// Decoded staged and transcript images, keyed by a hash of their base64 data. Bounded:
    /// [`texture_order`] tracks their age, and the oldest goes once the cache is over
    /// [`TEXTURE_CACHE_MAX`].
    pub textures: HashMap<u64, egui::TextureHandle>,
    /// The texture keys of [`ChatState::textures`], oldest first.
    pub texture_order: VecDeque<u64>,
    /// The file dialog picking images to stage, until it returns paths.
    pub pick: Option<Task<Vec<PathBuf>>>,
    /// Messages changed since the conversation file was last written; see [`poll`].
    pub dirty: bool,
    /// The conversation file must be written right now, regardless of [`SAVE_INTERVAL`]; set by
    /// [`ChatState::clear`], so the emptied conversation reaches disk at once.
    pub force_save: bool,
    /// When the conversation file was last written.
    pub last_save: Option<Instant>,
    /// What the transcript reserves for the composer below it: the card's measured height from
    /// the last frame, plus the error line when one is up.
    pub composer_height: f32,
    /// A question was sent from the page; the agent loop starts in [`poll`], which has [`App`].
    pub want_turn: bool,
    /// Approve or Reject clicks the page's cards queued; [`poll`] dispatches them.
    pub choices: Vec<(bool, ToolCall)>,
    /// The LLM turn in flight.
    pub step: Option<Task<TurnOutput>>,
    /// Tool executions in flight.
    pub running: Vec<(ToolCall, Task<ToolOutcome>)>,
    /// RBAC prechecks of pending write tools in flight.
    pub prechecks: Vec<(ToolCall, Task<serde_json::Value>)>,
    /// Tool rounds spent on the current request.
    pub iterations: usize,
    /// A batch of tool calls is resolving; when all are done, the assistant takes its next turn.
    pub awaiting: bool,
    pub error: Option<String>,
    /// Markdown layout per assistant message, keyed by a hash of the message's text.
    pub caches: HashMap<u64, CommonMarkCache>,
}

impl Default for ChatState {
    fn default() -> Self {
        // A fresh conversation starts its first session right away: the id names the file the
        // first save will write.
        let started = now_millis();
        Self {
            session: format!("{started}"),
            session_started: started,
            legacy_migrate: false,
            messages: Vec::new(),
            input: String::new(),
            attachments: Vec::new(),
            textures: HashMap::new(),
            texture_order: VecDeque::new(),
            pick: None,
            dirty: false,
            force_save: false,
            last_save: None,
            // Safe until the first frame has measured the card, so the transcript never starts
            // by swallowing the composer.
            composer_height: COMPOSER_RESERVE,
            want_turn: false,
            choices: Vec::new(),
            step: None,
            running: Vec::new(),
            prechecks: Vec::new(),
            iterations: 0,
            awaiting: false,
            error: None,
            caches: HashMap::new(),
        }
    }
}

impl ChatState {
    /// Forgets the conversation. Marks the state dirty and forces a save, so [`poll`] writes the
    /// emptied conversation over the saved file at once.
    pub fn clear(&mut self) {
        self.messages.clear();
        self.caches.clear();
        self.input.clear();
        self.attachments.clear();
        self.textures.clear();
        self.texture_order.clear();
        self.want_turn = false;
        self.choices.clear();
        self.step = None;
        self.running.clear();
        self.prechecks.clear();
        self.iterations = 0;
        self.awaiting = false;
        self.error = None;
        self.dirty = true;
        self.force_save = true;
    }

    /// Loads the state bound to the cluster's most recent session, or starts a fresh one when the
    /// cluster has none. A missing or unreadable store is an empty conversation: history must
    /// never keep the app from starting. A conversation from the pre-sessions single-file layout
    /// loads as the initial session and is marked dirty, so the next save writes it into the new
    /// layout and deletes the legacy file behind it.
    pub fn load(cluster_id: &str) -> Self {
        Self::load_from(&chats_dir(), cluster_id)
    }

    /// [`ChatState::load`] against a given chats directory, so tests can run on their own.
    fn load_from(base: &Path, cluster_id: &str) -> Self {
        if let Some(entry) = read_index(base, cluster_id).into_iter().next()
            && let Some((started, messages)) = load_session_messages(base, cluster_id, &entry.id)
        {
            return Self {
                session: entry.id,
                session_started: started,
                messages,
                ..Self::default()
            };
        }
        if let Some(messages) = load_legacy(base, cluster_id) {
            return Self {
                messages: {
                    let mut messages = trimmed(&messages).to_vec();
                    restore_pending(&mut messages);
                    messages
                },
                dirty: true,
                legacy_migrate: true,
                ..Self::default()
            };
        }
        Self::default()
    }

    /// Archives the current session — [`save_chat`] has written it, and a pending change flushes
    /// here — and starts a fresh, empty one. The archived session keeps its file and its index
    /// entry, so the history dropdown can bring it back.
    pub fn new_session(cluster_id: &str, chat: &mut ChatState) {
        if chat.dirty {
            save_chat(chat, cluster_id);
        }
        // Session ids are unix millis; two sessions started within the same millisecond would
        // share one file, so the id is bumped until it is fresh against the current one.
        let mut started = now_millis();
        while started.to_string() == chat.session {
            started += 1;
        }
        *chat = Self {
            session: format!("{started}"),
            session_started: started,
            ..Self::default()
        };
    }

    /// Loads a saved session into the state: the current session flushes first if it changed, then
    /// the chosen file replaces the transcript. In-flight slots reset like [`ChatState::clear`]
    /// does, so the agent loop starts the next turn against the loaded transcript. An unreadable
    /// session loads empty: history must never block a switch.
    pub fn load_session(cluster_id: &str, chat: &mut ChatState, id: &str) {
        load_session_from(&chats_dir(), cluster_id, chat, id);
    }
}

/// Prepares a restored transcript for the agent loop. A pending card of a write tool keeps its
/// Approve and Reject buttons — its RBAC precheck is gone, so it is treated as passed, which
/// `dispatch_choices` already handles by running an approved call whose id is not in the (empty)
/// prechecks. Every other call without an outcome was in flight when its conversation was put
/// away — the app closed, or the user switched sessions mid-turn — and nothing will ever report
/// on it, so it resolves here instead of spinning as "Running…" forever.
fn restore_pending(messages: &mut [ChatMessage]) {
    for message in messages {
        if message.role != Role::Tool {
            continue;
        }
        let write = message
            .call
            .as_ref()
            .is_some_and(|call| crate::ai::tools::tool(&call.name).is_some_and(|def| def.write));
        if message.pending && write {
            continue;
        }
        // An approved write had already been sent: its outcome is unknown, not "did not run".
        let started_write = write && !message.pending;
        message.pending = false;
        if message.ok.is_none() {
            message.ok = Some(false);
            message.text = if started_write {
                "interrupted before its result came back; it may still have been applied".into()
            } else {
                "interrupted before it finished".into()
            };
        }
    }
}

/// The slice of a transcript worth keeping: the last [`MAX_HISTORY`] messages, then whole
/// exchange groups dropped from the front until their images fit [`IMAGE_BUDGET`]. A group is one
/// user message plus every assistant and tool message it started. Only whole groups ever go: a
/// cut inside one would leave tool results whose calling turn is gone, which every provider
/// rejects — and the transcript is resent on every turn, so it would error until Clear.
fn trimmed(messages: &[ChatMessage]) -> &[ChatMessage] {
    let mut start = messages.len().saturating_sub(MAX_HISTORY);
    // The count cut can land inside a group — one question easily starts twenty tool calls. The
    // rest of that group goes too, so what stays begins at a user message. A transcript whose
    // last group alone is over the cap keeps that group whole.
    if start > 0 {
        start = match messages[start..].iter().position(|message| message.role == Role::User) {
            Some(next) => start + next,
            None => messages[..start]
                .iter()
                .rposition(|message| message.role == Role::User)
                .unwrap_or(start),
        };
    }
    while start < messages.len() && images_weight(&messages[start..]) > IMAGE_BUDGET {
        start += first_group_len(&messages[start..]);
    }
    &messages[start..]
}

/// The length of the first exchange group: everything up to the second user message. Leading
/// tool messages whose calling turn is already gone form a group of their own and go first, and
/// the answer is at least one, so trimming always makes progress.
fn first_group_len(messages: &[ChatMessage]) -> usize {
    let Some(first_user) = messages.iter().position(|message| message.role == Role::User) else {
        return messages.len();
    };
    let next_user = messages[first_user + 1..]
        .iter()
        .position(|message| message.role == Role::User)
        .map_or(messages.len(), |next| first_user + 1 + next);
    next_user.max(1)
}

/// The total base64 weight of every image on a transcript.
fn images_weight(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|message| message.images.iter().map(|image| image.data.len()).sum::<usize>())
        .sum()
}

/// The directory all clusters' chat sessions are kept under, so they survive restarts.
fn chats_dir() -> PathBuf {
    Settings::dir().join("chats")
}

/// A cluster's chat directory, named by [`safe_id`].
fn cluster_dir(base: &Path, cluster_id: &str) -> PathBuf {
    base.join(safe_id(cluster_id))
}

/// The pre-sessions single conversation file of one cluster.
fn legacy_path(base: &Path, cluster_id: &str) -> PathBuf {
    base.join(format!("{}.json", safe_id(cluster_id)))
}

/// The index of one cluster's sessions.
fn index_path(base: &Path, cluster_id: &str) -> PathBuf {
    cluster_dir(base, cluster_id).join("index.json")
}

/// One session's file.
fn session_path(base: &Path, cluster_id: &str, id: &str) -> PathBuf {
    cluster_dir(base, cluster_id).join(format!("{id}.json"))
}

/// The current unix time, in milliseconds. A clock set before the epoch reads as zero, which is
/// as good a session id and start time as any.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The sessions a cluster has saved, newest first, from its index. A missing index — nothing
/// saved yet — or an unreadable one is an empty list: listing must never fail.
fn read_index(base: &Path, cluster_id: &str) -> Vec<SessionEntry> {
    match std::fs::read(index_path(base, cluster_id)) {
        Ok(bytes) => match serde_json::from_slice::<SessionIndex>(&bytes) {
            Ok(index) => index.sessions,
            Err(err) => {
                tracing::warn!("the chat session index was unreadable: {err}");
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

/// One session's transcript, bounded like every load, with pending cards restored. `None` when
/// the file is missing or unreadable.
fn load_session_messages(base: &Path, cluster_id: &str, id: &str) -> Option<(u64, Vec<ChatMessage>)> {
    let bytes = std::fs::read(session_path(base, cluster_id, id)).ok()?;
    let saved = serde_json::from_slice::<SavedSession>(&bytes).ok()?;
    let mut messages = trimmed(&saved.messages).to_vec();
    restore_pending(&mut messages);
    Some((saved.started, messages))
}

/// The pre-sessions single conversation file's transcript, if it exists and parses. Corrupt
/// legacy files read as nothing: migration must never wedge the app.
fn load_legacy(base: &Path, cluster_id: &str) -> Option<Vec<ChatMessage>> {
    let bytes = std::fs::read(legacy_path(base, cluster_id)).ok()?;
    serde_json::from_slice::<LegacyChat>(&bytes)
        .ok()
        .map(|saved| saved.messages)
}

/// Writes one cluster's active session file and refreshes the session index, replacing each file
/// in one step (see [`crate::catalog::write_private`]) so a crash cannot truncate it. Images make
/// a session file big; the load-time budget bounds how big it can get. Returns whether everything
/// reached disk.
fn save_session(base: &Path, cluster_id: &str, chat: &mut ChatState) -> bool {
    let dir = cluster_dir(base, cluster_id);
    if let Err(err) = std::fs::create_dir_all(&dir) {
        tracing::warn!("creating the chat directory {}: {err}", dir.display());
        return false;
    }
    // The transcript goes out bounded, like it comes back in, so a file can only ever hold what
    // a load would accept.
    let title = session_title(&chat.messages);
    let body = serde_json::json!({
        "version": 1,
        "id": chat.session,
        "started": chat.session_started,
        "title": title,
        "messages": trimmed(&chat.messages),
    });
    let bytes = match serde_json::to_vec_pretty(&body) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!("serializing the chat: {err}");
            return false;
        }
    };
    if let Err(err) = crate::catalog::write_private(&session_path(base, cluster_id, &chat.session), &bytes) {
        tracing::warn!("saving the chat: {err:#}");
        return false;
    }
    // The index records the session once it holds a message, and drops it again when the last
    // one is cleared; an emptied session keeps its file on disk, just unlisted.
    let mut index = read_index(base, cluster_id);
    index.retain(|entry| entry.id != chat.session);
    if !chat.messages.is_empty() {
        index.insert(
            0,
            SessionEntry {
                id: chat.session.clone(),
                started: chat.session_started,
                title,
            },
        );
    }
    // At most MAX_SESSIONS stay listed, oldest (the back of the list) first to go. The active
    // session never goes, whatever its place on the list — it keeps its file and entry.
    let mut kept = Vec::with_capacity(index.len().min(MAX_SESSIONS));
    for entry in index {
        if kept.len() < MAX_SESSIONS || entry.id == chat.session {
            kept.push(entry);
        } else if let Err(err) = std::fs::remove_file(session_path(base, cluster_id, &entry.id)) {
            tracing::warn!("deleting an old chat session: {err}");
        }
    }
    let index = SessionIndex {
        version: 1,
        sessions: kept,
    };
    let bytes = match serde_json::to_vec_pretty(&index) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!("serializing the chat index: {err}");
            return false;
        }
    };
    if let Err(err) = crate::catalog::write_private(&index_path(base, cluster_id), &bytes) {
        tracing::warn!("saving the chat index: {err:#}");
        return false;
    }
    // A migrated legacy conversation has now been rewritten into the new layout; its old file
    // goes away, so the next start finds the session in the index and never migrates again.
    if chat.legacy_migrate {
        chat.legacy_migrate = false;
        if let Err(err) = std::fs::remove_file(legacy_path(base, cluster_id)) {
            tracing::warn!("deleting the migrated chat file: {err}");
        }
    }
    true
}

/// Deletes one chat session from the cluster's history: its file goes, and the index drops the
/// entry. The index is written back private, like every save.
fn delete_session(base: &Path, cluster_id: &str, id: &str) -> bool {
    match std::fs::remove_file(session_path(base, cluster_id, id)) {
        Ok(()) => {}
        // A listed session whose file is already gone still has to leave the index, or its row
        // could never be removed from the history.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!("deleting the chat session: {err}");
            return false;
        }
    }
    let mut index = read_index(base, cluster_id);
    index.retain(|entry| entry.id != id);
    let bytes = match serde_json::to_vec_pretty(&SessionIndex {
        version: 1,
        sessions: index,
    }) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!("serializing the chat index: {err}");
            return false;
        }
    };
    if let Err(err) = crate::catalog::write_private(&index_path(base, cluster_id), &bytes) {
        tracing::warn!("saving the chat index: {err:#}");
        return false;
    }
    true
}

/// [`save_session`] against the real chats directory.
fn save_chat(chat: &mut ChatState, cluster_id: &str) -> bool {
    save_session(&chats_dir(), cluster_id, chat)
}

/// [`ChatState::load_session`] against a given chats directory, so tests can run on their own.
fn load_session_from(base: &Path, cluster_id: &str, chat: &mut ChatState, id: &str) {
    if chat.dirty {
        save_session(base, cluster_id, chat);
    }
    let (started, messages) = load_session_messages(base, cluster_id, id).unwrap_or_else(|| {
        tracing::warn!("a chat session was unreadable; loading it empty");
        (now_millis(), Vec::new())
    });
    chat.caches.clear();
    chat.textures.clear();
    chat.texture_order.clear();
    chat.input.clear();
    chat.attachments.clear();
    chat.pick = None;
    chat.want_turn = false;
    chat.choices.clear();
    chat.step = None;
    chat.running.clear();
    chat.prechecks.clear();
    chat.iterations = 0;
    chat.awaiting = false;
    chat.error = None;
    chat.session = id.to_string();
    chat.session_started = started;
    chat.messages = messages;
    chat.dirty = false;
    chat.force_save = false;
    chat.last_save = None;
}

/// A session's title: its first user message, capped, or the fallback when it has none yet.
fn session_title(messages: &[ChatMessage]) -> String {
    let text = messages
        .iter()
        .find(|message| message.role == Role::User)
        .map_or("New chat", |message| message.text.trim());
    let text = if text.is_empty() { "New chat" } else { text };
    let mut out: String = text.chars().take(TITLE_CAP).collect();
    if text.chars().count() > TITLE_CAP {
        out.push('…');
    }
    out
}

/// A session's age, short, for the history dropdown: "just now", "5m ago", "2h ago", "3d ago",
/// or a short date for anything older than a week.
fn relative_time(started_millis: u64) -> String {
    let minutes = now_millis().saturating_sub(started_millis) / 60_000;
    let hours = minutes / 60;
    let days = hours / 24;
    if minutes < 1 {
        "just now".into()
    } else if hours < 1 {
        format!("{minutes}m ago")
    } else if days < 1 {
        format!("{hours}h ago")
    } else if days < 7 {
        format!("{days}d ago")
    } else {
        short_date(started_millis / 86_400_000)
    }
}

/// A unix day count as a plain calendar date. Howard Hinnant's civil-from-days, so the calendar
/// needs no dependency; only sessions older than a week ever get here.
fn short_date(days: u64) -> String {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{:02}-{:02}", if m <= 2 { y + 1 } else { y }, m, d)
}

/// A cluster id made file-name safe: every odd character becomes an underscore, the stem is cut
/// short, and a hash of the whole id is appended so different ids never share a file.
fn safe_id(id: &str) -> String {
    use std::hash::{Hash, Hasher};

    let stem: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(48)
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    id.hash(&mut hasher);
    format!("{stem}-{:016x}", hasher.finish())
}

/// The conversation's inputs, read once a frame so every cluster's chat runs against them.
struct Inputs {
    provider: Provider,
    endpoint: String,
    model: String,
    reveal_secrets: bool,
    /// The connected clusters' labels, in label order.
    clusters: Vec<String>,
}

/// Called once a frame from [`App::poll_background`]: takes finished tasks and keeps every
/// cluster's agent loop going while it has work — also for a cluster whose page is elsewhere.
/// Conversations that changed since their last save are written to disk here.
pub fn poll(app: &mut App, ctx: &egui::Context) {
    let read_only = app.settings.read_only;
    let inputs = Inputs {
        provider: app.settings.ai_provider,
        endpoint: app.settings.ai_endpoint.clone(),
        model: app
            .settings
            .ai_chat_model
            .clone()
            .unwrap_or_else(|| app.settings.ai_model.clone()),
        reveal_secrets: app.settings.ai_reveal_secrets,
        clusters: connected(app).into_iter().map(|(_, label)| label).collect(),
    };
    for view in app.clusters.values_mut() {
        poll_view(view, ctx, &inputs, &app.settings);
    }
    if !read_only {
        for (id, view) in &mut app.clusters {
            if !view.chat.dirty {
                continue;
            }
            // A conversation full of images makes its file heavy, so routine saves wait out a
            // short quiet period instead of rewriting it on every dirty frame. A cleared
            // conversation saves at once, so the empty file is on disk before anything else.
            let due = view.chat.last_save.is_none_or(|at| at.elapsed() >= SAVE_INTERVAL);
            if due || view.chat.force_save {
                save_chat(&mut view.chat, id);
                view.chat.last_save = Some(Instant::now());
                view.chat.dirty = false;
                view.chat.force_save = false;
            }
        }
    }
    if app.clusters.values().any(|view| busy(&view.chat)) {
        ctx.request_repaint_after(std::time::Duration::from_millis(60));
    }
}

/// Writes every conversation with unsaved changes right now, without waiting out
/// [`SAVE_INTERVAL`]: called when the app quits, so the last exchange is not lost with it.
pub fn flush(app: &mut App) {
    if app.settings.read_only {
        return;
    }
    for (id, view) in &mut app.clusters {
        if view.chat.dirty {
            save_chat(&mut view.chat, id);
            view.chat.dirty = false;
            view.chat.force_save = false;
        }
    }
}

/// The view a conversation runs against, snapshotted before its chat state is held.
#[derive(Clone)]
struct Scene {
    conn: Option<Arc<Connection>>,
    page: String,
    selection: Option<String>,
    namespaces: Vec<String>,
    cluster: String,
}

/// Drives one cluster's conversation: dispatches queued approvals, takes finished tasks and keeps
/// the agent loop going while it has work.
fn poll_view(view: &mut ClusterView, ctx: &egui::Context, inputs: &Inputs, settings: &Settings) {
    let scene = Scene {
        conn: view.conn().cloned(),
        page: page_label(&view.page),
        selection: view.details.as_ref().map(|obj| obj.label()),
        namespaces: view.namespaces.iter().cloned().collect(),
        cluster: cluster_label(settings, &view.entry),
    };
    let chat = &mut view.chat;

    // Images picked by the file dialog join the staged attachments.
    if let Some(paths) = task::poll(&mut chat.pick) {
        match paths {
            Ok(paths) => {
                for path in paths {
                    stage_file(chat, &path);
                }
            }
            Err(error) => chat.error = Some(format!("Couldn't open the file dialog: {error:#}")),
        }
    }

    // The approval buttons the page queued.
    dispatch_choices(chat, ctx, scene.conn.clone(), inputs);

    // The conversation's LLM turn.
    if let Some(result) = task::poll(&mut chat.step) {
        match result {
            Ok(TurnOutput::Text(text)) => {
                chat.messages.push(ChatMessage {
                    role: Role::Assistant,
                    text,
                    summary: String::new(),
                    call: None,
                    ok: None,
                    pending: false,
                    denied: false,
                    images: Vec::new(),
                });
                chat.iterations = 0;
                chat.error = None;
                chat.dirty = true;
            }
            Ok(TurnOutput::ToolCalls { text, calls }) => {
                // The prose the model wrote alongside its calls stays in the transcript.
                if !text.trim().is_empty() {
                    chat.messages.push(ChatMessage {
                        role: Role::Assistant,
                        text,
                        summary: String::new(),
                        call: None,
                        ok: None,
                        pending: false,
                        denied: false,
                        images: Vec::new(),
                    });
                }
                for mut call in calls {
                    // Providers without call ids reuse their fallbacks across turns, so make each
                    // id unique against the transcript: results pair with the right card by it.
                    if call.id.is_empty()
                        || chat
                            .messages
                            .iter()
                            .any(|msg| msg.call.as_ref().is_some_and(|other| other.id == call.id))
                    {
                        let stem = if call.id.is_empty() { "call" } else { call.id.as_str() };
                        call.id = format!("{stem}-{}", chat.messages.len());
                    }
                    let write = crate::ai::tools::tool(&call.name).is_some_and(|def| def.write);
                    let summary = crate::ai::tools::approval_summary(&call.name, &call.arguments);
                    chat.messages.push(ChatMessage {
                        role: Role::Tool,
                        text: String::new(),
                        summary,
                        call: Some(call.clone()),
                        ok: None,
                        pending: write,
                        denied: false,
                        images: Vec::new(),
                    });
                    if write {
                        match &scene.conn {
                            Some(conn) => {
                                let conn = conn.clone();
                                let name = call.name.clone();
                                let arguments = call.arguments.clone();
                                let precheck =
                                    Task::spawn(
                                        ctx,
                                        async move { crate::ai::tools::check(&conn, &name, &arguments).await },
                                    );
                                chat.prechecks.push((call, precheck));
                            }
                            None => {
                                if resolve_call(&mut chat.messages, &call.id, |msg| {
                                    msg.pending = false;
                                    msg.ok = Some(false);
                                    msg.text = "the cluster disconnected".into();
                                }) {
                                    chat.dirty = true;
                                }
                            }
                        }
                    } else {
                        // Read tools run without approval, like kubectl get.
                        match spawn_execute(scene.conn.clone(), ctx, inputs, call.clone()) {
                            Some(run) => chat.running.push((call, run)),
                            None => {
                                if resolve_call(&mut chat.messages, &call.id, |msg| {
                                    msg.pending = false;
                                    msg.ok = Some(false);
                                    msg.text = "the cluster disconnected".into();
                                }) {
                                    chat.dirty = true;
                                }
                            }
                        }
                    }
                }
                chat.iterations += 1;
                chat.awaiting = true;
                chat.dirty = true;
            }
            Err(error) => chat.error = Some(format!("AI request failed: {error:#}")),
        }
    }

    // RBAC prechecks of write tools. A pass keeps the message waiting for the user's buttons; a
    // denial resolves it, so the assistant can explain and move on.
    let mut checked = Vec::new();
    chat.prechecks.retain_mut(|(call, precheck)| match precheck.take() {
        Some(result) => {
            checked.push((call.clone(), result));
            false
        }
        None => true,
    });
    for (call, result) in checked {
        let (allowed, failed, body) = match result {
            Ok(value) => {
                let body = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
                (value["allowed"].as_bool().unwrap_or(false), false, body)
            }
            Err(error) => (false, true, format!("{error:#}")),
        };
        if allowed {
            continue;
        }
        if resolve_call(&mut chat.messages, &call.id, |msg| {
            msg.pending = false;
            msg.ok = Some(false);
            // Only the API server's "no" is a denial; a check that failed to run is an error.
            msg.denied = !failed;
            msg.text = body;
        }) {
            chat.dirty = true;
        }
    }

    // Tool executions.
    let mut finished = Vec::new();
    chat.running.retain_mut(|(call, running)| match running.take() {
        Some(result) => {
            finished.push((call.clone(), result));
            false
        }
        None => true,
    });
    for (call, result) in finished {
        let (ok, body) = match result {
            Ok(outcome) => (outcome.ok, outcome.body),
            Err(error) => (false, format!("{error:#}")),
        };
        if resolve_call(&mut chat.messages, &call.id, |msg| {
            msg.ok = Some(ok);
            msg.text = body;
        }) {
            chat.dirty = true;
        }
    }

    // Every call of the batch has ended: the assistant reads the results and takes its next turn,
    // unless the request has been going around too long.
    let settled = chat.awaiting
        && chat.step.is_none()
        && chat.prechecks.is_empty()
        && chat.running.is_empty()
        && !chat.messages.iter().any(|msg| msg.pending);
    if settled {
        if chat.iterations >= MAX_ITERATIONS {
            chat.awaiting = false;
            chat.iterations = 0;
            chat.messages.push(ChatMessage {
                role: Role::Assistant,
                text: "This request took too many steps — try splitting it into smaller asks.".into(),
                summary: String::new(),
                call: None,
                ok: None,
                pending: false,
                denied: false,
                images: Vec::new(),
            });
            chat.dirty = true;
        } else {
            begin_turn(chat, ctx, scene.clone(), inputs);
        }
    }

    // A question sent from the page: the turn starts once the loop is idle.
    if chat.want_turn && !busy(chat) {
        chat.want_turn = false;
        begin_turn(chat, ctx, scene, inputs);
    }
}

/// Whether a task of the agent loop is in flight.
fn busy(chat: &ChatState) -> bool {
    chat.step.is_some() || !chat.running.is_empty() || !chat.prechecks.is_empty()
}

/// Aborts the turn in flight, from the Stop button on the composer. Every tool card the turn
/// started resolves as not run, the in-flight slots empty and a short note lands in the
/// transcript, so the user can ask again at once.
fn stop(chat: &mut ChatState) {
    // Tasks already spawned into `step`, `running` and `prechecks` are dropped, not cancelled:
    // they finish into slots nobody reads, and their results never reach the transcript. A call
    // that is executing therefore still completes in the cluster, so its card must not claim it
    // never ran — an approved write may well have been applied.
    let executing: Vec<String> = chat.running.iter().map(|(call, _)| call.id.clone()).collect();
    for message in &mut chat.messages {
        if message.role == Role::Tool && (message.pending || message.ok.is_none()) {
            let started = message.call.as_ref().is_some_and(|call| executing.contains(&call.id));
            message.pending = false;
            message.ok = Some(false);
            message.denied = false;
            message.text = if started {
                "The user stopped waiting for this action; it had already started and may still complete.".into()
            } else {
                "The user stopped before this action ran.".into()
            };
        }
    }
    chat.step = None;
    chat.running.clear();
    chat.prechecks.clear();
    chat.choices.clear();
    chat.want_turn = false;
    chat.awaiting = false;
    chat.iterations = 0;
    chat.error = None;
    chat.messages.push(ChatMessage {
        role: Role::Assistant,
        text: "Stopped.".into(),
        summary: String::new(),
        call: None,
        ok: None,
        pending: false,
        denied: false,
        images: Vec::new(),
    });
    chat.dirty = true;
}

/// Runs the approval buttons the page queued. A rejection ends the call; an approval runs the tool,
/// unless its RBAC precheck is still in flight, in which case the choice waits for the next frame.
/// A call approved on a restored card runs too: its precheck is gone, and an id that is not in the
/// (empty) prechecks goes straight through.
fn dispatch_choices(chat: &mut ChatState, ctx: &egui::Context, conn: Option<Arc<Connection>>, inputs: &Inputs) {
    let choices = std::mem::take(&mut chat.choices);
    if choices.is_empty() {
        return;
    }
    chat.dirty = true;
    for (approved, call) in choices {
        if !approved {
            resolve_call(&mut chat.messages, &call.id, |msg| {
                msg.pending = false;
                msg.ok = Some(false);
                msg.text = "The user declined this action.".into();
            });
            continue;
        }
        // The page shows no buttons while the precheck runs, but a click that raced it must not
        // run the tool before the check has answered: hold the choice and try again next frame.
        if chat.prechecks.iter().any(|(waiting, _)| waiting.id == call.id) {
            chat.choices.push((approved, call));
            continue;
        }
        match spawn_execute(conn.clone(), ctx, inputs, call.clone()) {
            Some(run) => {
                resolve_call(&mut chat.messages, &call.id, |msg| msg.pending = false);
                chat.running.push((call, run));
            }
            None => {
                resolve_call(&mut chat.messages, &call.id, |msg| {
                    msg.pending = false;
                    msg.ok = Some(false);
                    msg.text = "the cluster disconnected".into();
                });
            }
        }
    }
}

/// A cluster's label: its display name if the user set one, else its context.
fn cluster_label(settings: &Settings, entry: &ClusterEntry) -> String {
    settings
        .cluster_names
        .get(&entry.id)
        .cloned()
        .unwrap_or_else(|| entry.context.clone())
}

/// The connected, ready clusters as (id, label) pairs, in label order.
fn connected(app: &App) -> Vec<(String, String)> {
    let mut clusters: Vec<_> = app
        .clusters
        .iter()
        .filter(|(_, view)| matches!(view.state, ConnState::Ready(_)))
        .map(|(id, view)| (id.clone(), cluster_label(&app.settings, &view.entry)))
        .collect();
    clusters.sort_by_key(|(_, label)| label.to_lowercase());
    clusters
}

/// Spawns one agent turn from the transcript so far. Returns whether it started.
fn begin_turn(chat: &mut ChatState, ctx: &egui::Context, scene: Scene, inputs: &Inputs) -> bool {
    chat.awaiting = false;
    let Some(conn) = scene.conn else {
        chat.error = Some("Connect to a cluster first.".into());
        return false;
    };
    let key = match crate::ai::read_key(inputs.provider) {
        Ok(Some(key)) => key,
        Ok(None) => {
            chat.error = Some(format!(
                "Set a {} API key in Preferences > AI first.",
                inputs.provider.name()
            ));
            return false;
        }
        Err(error) => {
            chat.error = Some(format!("Couldn't read API key: {error:#}"));
            return false;
        }
    };

    let mut kinds: Vec<String> = conn.resources.values().map(|info| info.resource.kind.clone()).collect();
    kinds.sort();
    kinds.dedup();
    let truncated = kinds.len() > PROMPT_KINDS;
    kinds.truncate(PROMPT_KINDS);
    let mut kinds = kinds.join(", ");
    if truncated {
        kinds.push_str(", …");
    }
    let namespaces = if scene.namespaces.is_empty() {
        "all namespaces".to_string()
    } else {
        scene.namespaces.join(", ")
    };
    let system = system_prompt(&AgentContext {
        cluster: scene.cluster,
        server_version: conn.server_version.clone(),
        page: scene.page,
        selection: scene.selection,
        namespaces,
        kinds,
        connected: inputs.clusters.join(", "),
    });

    let turns = build_turns(&chat.messages);
    let tools = crate::ai::tools::registry();
    let (provider, endpoint, model) = (inputs.provider, inputs.endpoint.clone(), inputs.model.clone());
    chat.step = Some(Task::spawn(ctx, async move {
        crate::ai::agent_turn(provider, endpoint, model, key, system, &turns, &tools).await
    }));
    true
}

/// The current page as the assistant sees it.
fn page_label(page: &Page) -> String {
    match page {
        Page::ClusterOverview => "Cluster overview".into(),
        Page::WorkloadsOverview => "Workloads overview".into(),
        Page::Kind(key) => kinds::title_for(key),
        Page::PortForwards => "Port forwarding".into(),
        Page::Traffic => "Traffic".into(),
        Page::HelmCharts => "Helm charts".into(),
        Page::HelmReleases => "Helm releases".into(),
        Page::IstioUpgrade => "Istio upgrade".into(),
        Page::Chat => "AI assistant chat".into(),
    }
}

/// The transcript as the wire-neutral turn list. Consecutive tool messages are the results of one
/// assistant turn, so they are preceded by an assistant turn carrying their calls — and an
/// assistant message directly before that batch is its prose, not a separate turn.
fn build_turns(messages: &[ChatMessage]) -> Vec<crate::ai::ChatTurn> {
    use crate::ai::ChatTurn;

    fn flush(
        turns: &mut Vec<ChatTurn>,
        batch: &mut Vec<(ToolCall, bool, String)>,
        prose: &mut Option<String>,
        carried: &mut Vec<String>,
    ) {
        if batch.is_empty() {
            if let Some(text) = prose.take() {
                turns.push(ChatTurn::Assistant {
                    text,
                    tool_calls: Vec::new(),
                });
            }
            return;
        }
        let calls: Vec<ToolCall> = batch.iter().map(|(call, _, _)| call.clone()).collect();
        // The batch's calls are now carried by the turn pushed just below, so its results pass
        // the check there; anything else with an uncalled id is dropped.
        carried.extend(calls.iter().map(|call| call.id.clone()));
        turns.push(ChatTurn::Assistant {
            text: prose.take().unwrap_or_default(),
            tool_calls: calls,
        });
        for (call, ok, body) in std::mem::take(batch) {
            // Belt and suspenders: [`trimmed`] only ever drops whole exchange groups, so a result
            // can no longer lose the assistant turn that carries its call — but a file written by
            // an older, message-wise trim could still hold such an orphan. A tool result whose
            // call no emitted turn carries would make every provider reject the conversation, and
            // it is resent on every turn, so it goes no further than here.
            if carried.contains(&call.id) {
                turns.push(ChatTurn::ToolResult { call, ok, body });
            }
        }
    }

    let mut turns = Vec::new();
    let mut batch = Vec::new();
    let mut prose: Option<String> = None;
    let mut carried: Vec<String> = Vec::new();
    for message in messages {
        match message.role {
            Role::Tool => {
                if let Some(call) = &message.call {
                    batch.push((call.clone(), message.ok.unwrap_or(false), message.text.clone()));
                }
            }
            Role::Assistant => {
                flush(&mut turns, &mut batch, &mut prose, &mut carried);
                prose = Some(message.text.clone());
            }
            Role::User => {
                flush(&mut turns, &mut batch, &mut prose, &mut carried);
                turns.push(ChatTurn::User {
                    text: message.text.clone(),
                    images: message.images.clone(),
                });
            }
        }
    }
    flush(&mut turns, &mut batch, &mut prose, &mut carried);
    compact_old_tool_results(&mut turns);
    turns
}

/// Caps the bodies of tool results older than the newest [`RECENT_TOOL_RESULTS`] at
/// [`COMPACT_RESULT_CAP`] characters, so a long conversation's early reads stop weighing down
/// every turn. The calls themselves are untouched, so results still pair with their turns.
///
/// Results the assistant has not answered yet — everything after its last turn — are never
/// "older": it asked for them and has not read them. The prompt tells it to batch reads, so one
/// round can hold far more than [`RECENT_TOOL_RESULTS`] calls, and compacting those would hand
/// the model 2,000 characters of the data it just requested. A batch that large shares the
/// budget the newest results always had ([`RECENT_TOOL_RESULTS`] full bodies) instead, and a
/// result cut to its share says so.
fn compact_old_tool_results(turns: &mut [crate::ai::ChatTurn]) {
    use crate::ai::ChatTurn;

    let is_result = |turn: &ChatTurn| matches!(turn, ChatTurn::ToolResult { .. });
    let count = turns.iter().filter(|turn| is_result(turn)).count();
    let unread_from = turns
        .iter()
        .rposition(|turn| matches!(turn, ChatTurn::Assistant { .. }))
        .map_or(0, |last| last + 1);
    let unread = turns[unread_from..].iter().filter(|turn| is_result(turn)).count();
    let recent = RECENT_TOOL_RESULTS.max(unread);
    let unread_cap = if unread > RECENT_TOOL_RESULTS {
        (RECENT_TOOL_RESULTS * crate::ai::TOOL_BODY_CAP / unread).max(COMPACT_RESULT_CAP)
    } else {
        usize::MAX
    };
    let mut index = 0;
    for (position, turn) in turns.iter_mut().enumerate() {
        if let ChatTurn::ToolResult { body, .. } = turn {
            let (cap, note) = if index < count.saturating_sub(recent) {
                (
                    COMPACT_RESULT_CAP,
                    "\n…[older result trimmed to keep the context small]",
                )
            } else if position >= unread_from {
                (
                    unread_cap,
                    "\n…[result cut short: too many large results in one round; ask again for fewer objects]",
                )
            } else {
                (usize::MAX, "")
            };
            if cap != usize::MAX && body.chars().count() > cap {
                let mut out: String = body.chars().take(cap).collect();
                out.push_str(note);
                *body = out;
            }
            index += 1;
        }
    }
}

/// Applies `change` to the tool message reporting on the call with this id. Returns whether it did.
fn resolve_call(messages: &mut [ChatMessage], id: &str, change: impl FnOnce(&mut ChatMessage)) -> bool {
    match messages
        .iter_mut()
        .find(|msg| msg.role == Role::Tool && msg.call.as_ref().is_some_and(|c| c.id == id))
    {
        Some(msg) => {
            change(msg);
            true
        }
        None => false,
    }
}

/// Spawns one tool execution against this cluster, with the settings applied.
fn spawn_execute(
    conn: Option<Arc<Connection>>,
    ctx: &egui::Context,
    inputs: &Inputs,
    call: ToolCall,
) -> Option<Task<ToolOutcome>> {
    let conn = conn?;
    let opts = ToolOptions {
        reveal_secrets: inputs.reveal_secrets,
        clusters: inputs.clusters.clone(),
    };
    let name = call.name.clone();
    let arguments = call.arguments.clone();
    Some(Task::spawn(ctx, async move {
        let outcome = match crate::ai::tools::execute(conn, opts, &name, arguments).await {
            Ok(value) => ToolOutcome {
                ok: true,
                body: serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
            },
            Err(error) => ToolOutcome {
                ok: false,
                body: format!("{error:#}"),
            },
        };
        Ok(outcome)
    }))
}

/// Suggestions offered while the transcript is empty; clicking one fills the input.
const SUGGESTIONS: [&str; 4] = [
    "Why are pods crashing in namespace X?",
    "Scale a deployment",
    "Show recent warning events",
    "Which nodes use the most CPU?",
];

/// The Assistant page: the conversation with this cluster, filling the central panel, with the
/// transcript in the middle and the composer card pinned under it.
pub fn page(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    _conn: &Arc<Connection>,
    settings: &Settings,
    models: &[String],
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    // Header: title, one-liner, History and Clear. The one-liner sits at the end of the
    // right-aligned group, where it truncates into the width the buttons leave, and every widget
    // centers on the same row band.
    // Header: title, one-liner and the buttons on one vertically centered band — the row holds a
    // fixed control height and every widget centers within it, so nothing hugs the rules above
    // and below the band.
    ui.horizontal(|ui| {
        ui.set_min_height(size::CONTROL);
        ui.spacing_mut().item_spacing.x = space::S;
        super::glyph::show(ui, super::Icon::Sparkle, 16.0, p.accent);
        ui.label(RichText::new("AI Assistant").size(15.0).semibold().color(p.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.set_min_height(size::CONTROL);
            if super::small_button(ui, "Clear", p).clicked() {
                view.chat.clear();
            }
            let new_chat = ui
                .add(
                    super::Button::new("", p)
                        .small()
                        .icon(super::Icon::Plus)
                        .name("New chat"),
                )
                .on_hover_text("New chat");
            if new_chat.clicked() {
                ChatState::new_session(&view.entry.id.clone(), &mut view.chat);
            }
            history_button(ui, view, p);
            // Sized to the small buttons' height, so the one-liner centers on the same band.
            ui.add_sized(
                [ui.available_width(), size::CONTROL_S],
                egui::Label::new(
                    RichText::new("Investigate with read-only tools; write actions need your approval.")
                        .size(12.0)
                        .color(p.muted),
                )
                .truncate(),
            );
        });
    });
    let line = ui.available_rect_before_wrap();
    ui.painter()
        .hline(line.x_range(), line.top() + 2.0, Stroke::new(1.0, p.border));
    ui.add_space(space::M);

    // The transcript: whatever room the composer card leaves below it. The reservation is what
    // the card measured last frame — the card is drawn after the transcript, so this frame can
    // only know its previous size, and a one-frame lag is imperceptible while a stale
    // underestimate would clip the card's bottom or the error line.
    let height = (ui.available_height() - view.chat.composer_height).max(80.0);
    // One explicit content width for the whole transcript, measured before the scrollbar: a card
    // may never wrap differently from one frame to the next because the scrollbar appeared or the
    // window changed, or the markdown cache would be reused at a layout it was not built for (see
    // [`render_message`]).
    let own = ui.available_rect_before_wrap();
    let card_width = own.width() - 2.0 * space::M;
    let mut clicked: Vec<(bool, ToolCall)> = Vec::new();
    let transcript_id = egui::Id::new(("ai-chat-transcript", view.entry.id.as_str()));
    // The scrollbar reaches into the panel's right margin so it sits space::S short of the window
    // edge, while the content is pushed back by the same amount and keeps the inset width — the
    // same mechanics as [`super::scroll_within`], with the wider gap the chat wants. The page
    // moves on below at its own width, so the composer stays where it was.
    let reach = (space::XL - space::S).max(0.0);
    {
        let mut transcript = ui.new_child(
            egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(own.min, own.max + egui::vec2(reach, 0.0))),
        );
        egui::ScrollArea::vertical()
            .id_salt(transcript_id)
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .max_height(height)
            .content_margin(egui::Margin {
                right: reach as i8,
                ..egui::Margin::ZERO
            })
            .show(&mut transcript, |ui| {
                ui.spacing_mut().item_spacing.y = space::M;
                if view.chat.messages.is_empty() {
                    empty_state(ui, view, p);
                    return;
                }
                let checking: Vec<String> = view.chat.prechecks.iter().map(|(call, _)| call.id.clone()).collect();
                let ChatState {
                    messages,
                    caches,
                    textures,
                    texture_order,
                    ..
                } = &mut view.chat;
                let mut render = Render {
                    card_width,
                    caches,
                    textures: Textures {
                        map: textures,
                        order: texture_order,
                    },
                    checking: &checking,
                    p,
                    clicked: &mut clicked,
                };
                for message in messages.iter() {
                    render_message(ui, message, &mut render);
                }
                // The turn in flight, shown where its answer will land.
                if view.chat.step.is_some() {
                    thinking(ui, p);
                }
            });
        // The page moves on at its own width: a parent that sized itself to the child would grow
        // wider by `reach` every frame, and the composer must follow the inset width, not the
        // reach.
        let used = transcript.min_rect();
        let bottom = used.max.y.max(own.min.y);
        ui.advance_cursor_after_rect(egui::Rect::from_min_max(own.min, egui::pos2(own.max.x, bottom)));
    }

    // What the cards' buttons did this frame. A rejection ends the call; an approval either hands
    // open_port_forward to the app's dialog or joins the choices [`poll`] dispatches.
    for (approved, call) in clicked {
        // A decision on a card always ends with the assistant reading the outcome. In a running
        // turn this is already set; a card restored from a saved conversation has no turn behind
        // it, and without this its approved action would run and the chat would just stop.
        view.chat.awaiting = true;
        if !approved {
            if resolve_call(&mut view.chat.messages, &call.id, |msg| {
                msg.pending = false;
                msg.ok = Some(false);
                msg.text = "The user declined this action.".into();
            }) {
                view.chat.dirty = true;
            }
        } else if call.name == "open_port_forward" {
            // A port forward is opened by the app itself: show the forward dialog, not a tool run.
            let kind = call.arguments["kind"].as_str().unwrap_or("Pod").trim();
            let target = if kind.eq_ignore_ascii_case("Service") {
                Target::Service
            } else {
                Target::Pod
            };
            let namespace = call.arguments["namespace"].as_str().unwrap_or_default().to_owned();
            let name = call.arguments["name"].as_str().unwrap_or_default().to_owned();
            let port = u16::try_from(call.arguments["port"].as_u64().unwrap_or_default()).unwrap_or_default();
            actions.push(Action::ForwardDialog {
                target,
                namespace,
                name,
                port,
            });
            if resolve_call(&mut view.chat.messages, &call.id, |msg| {
                msg.pending = false;
                msg.ok = Some(true);
                // The dialog is the confirmation: the request only asked to see it.
                msg.text = "requested the port-forward dialog — confirm it there".into();
            }) {
                view.chat.dirty = true;
            }
        } else {
            view.chat.choices.push((approved, call));
        }
    }

    // The composer card: staged images over the text field, with attach, model and send under it.
    // A clear gap between the conversation and the composer keeps the two regions apart.
    ui.add_space(space::L);
    let input_id = egui::Id::new((INPUT_ID, view.entry.id.as_str()));
    let running = busy(&view.chat);
    let pending = view.chat.messages.iter().any(|msg| msg.pending);
    // Enter sends unless Shift is held, which keeps a newline. The edit consumes the event and
    // inserts the newline, so sending trims it back off below.
    let enter_send = ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
    // Ctrl/Cmd+V over the composer. egui-winit turns the key press into a text `Paste` event when
    // the clipboard holds text, and swallows the key entirely when it holds an image, so the one
    // signal that survives both is the key's release with the modifier still held. That release
    // is the only trigger here: a clipboard that offers text and an image would otherwise have
    // both paths fire and stage the image twice. Text pastes keep going through egui's own path;
    // this reads the clipboard once per paste attempt, never per frame.
    let paste_attempt = ui.input(|i| {
        i.events.iter().any(|event| {
            matches!(
                event,
                egui::Event::Key { key: Key::V, pressed: false, repeat: false, modifiers, .. }
                    if modifiers.ctrl || modifiers.command
            )
        })
    });
    // The card is measured after it is drawn, so the transcript can reserve its real height —
    // whatever the staged images, the text and the buttons made of it — next frame.
    let composer = egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::L)
        .inner_margin(margin(space::M))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = space::S;

            // The strip of staged images, each with a remove button beside it.
            if !view.chat.attachments.is_empty() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let ChatState {
                        attachments,
                        textures,
                        texture_order,
                        ..
                    } = &mut view.chat;
                    let mut cache = Textures {
                        map: textures,
                        order: texture_order,
                    };
                    let mut remove = None;
                    for (index, image) in attachments.iter().enumerate() {
                        thumbnail(ui, &mut cache, image, ATTACH_THUMB);
                        if super::mini_close(ui, "Remove", p) {
                            remove = Some(index);
                        }
                    }
                    if let Some(index) = remove {
                        attachments.remove(index);
                    }
                });
                let count = view.chat.attachments.len();
                ui.label(
                    RichText::new(format!("{count} image{}", if count == 1 { "" } else { "s" }))
                        .size(12.0)
                        .color(p.muted),
                );
            }

            // The text field, one row tall until it grows to about five rows, then it scrolls.
            let row = ui.text_style_height(&egui::TextStyle::Body);
            let edit = egui::ScrollArea::vertical()
                .id_salt(egui::Id::new(("ai-chat-edit-scroll", view.entry.id.as_str())))
                .max_height(row * 5.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut view.chat.input)
                            .hint_text("Ask the assistant…")
                            .id(input_id)
                            .frame(egui::Frame::NONE)
                            .desired_width(ui.available_width())
                            .desired_rows(1),
                    )
                })
                .inner;
            // Provider errors read where the user is looking: inside the composer, under the field.
            if let Some(error) = &view.chat.error {
                ui.add_space(space::XXS);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::XS;
                    ui.label(RichText::new("●").size(9.0).color(p.error));
                    ui.add(egui::Label::new(RichText::new(error).size(11.5).color(p.error)).truncate())
                        .on_hover_text(error);
                });
            }

            if paste_attempt && edit.has_focus() {
                paste_image(&mut view.chat);
            }

            ui.horizontal(|ui| {
                // Attach images from disk.
                let attach = ui
                    .add(super::Button::new("", p).icon(super::Icon::Plus).name("Attach images"))
                    .on_hover_text("Attach images");
                if attach.clicked() && view.chat.pick.is_none() {
                    if view.chat.attachments.len() >= MAX_ATTACHMENTS {
                        view.chat.error = Some(format!("At most {MAX_ATTACHMENTS} images can be attached at once."));
                    } else {
                        view.chat.pick = Some(Task::spawn(ui.ctx(), async {
                            let picked = rfd::AsyncFileDialog::new()
                                .set_title("Choose images to attach")
                                .add_filter("Images", &["png", "jpg", "jpeg"])
                                .pick_files()
                                .await;
                            Ok(picked
                                .unwrap_or_default()
                                .iter()
                                .map(|file| file.path().to_path_buf())
                                .collect())
                        }));
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // One request at a time: the assistant's turn, any tool run and any approval
                    // card have to settle before the next question goes out. Images go out alone
                    // too, when the user attached some without writing anything.
                    let can_send = (!view.chat.input.trim().is_empty() || !view.chat.attachments.is_empty())
                        && !running
                        && !pending;
                    if running {
                        // The turn is in flight: this slot stops it instead of sending.
                        if ui
                            .add(super::Button::new("", p).icon(super::Icon::Stop).name("Stop"))
                            .on_hover_text("Stop")
                            .clicked()
                        {
                            stop(&mut view.chat);
                        }
                    } else {
                        let send_button = ui.add_enabled(
                            can_send,
                            super::Button::new("", p)
                                .primary()
                                .icon(super::Icon::ArrowUp)
                                .name("Send"),
                        );
                        let send = can_send
                            && (send_button.on_hover_text("Send").clicked() || (enter_send && edit.has_focus()));
                        if send {
                            let text = view.chat.input.trim().to_string();
                            let images = std::mem::take(&mut view.chat.attachments);
                            view.chat.input.clear();
                            view.chat.error = None;
                            view.chat.iterations = 0;
                            view.chat.dirty = true;
                            view.chat.messages.push(ChatMessage {
                                role: Role::User,
                                text,
                                images,
                                summary: String::new(),
                                call: None,
                                ok: None,
                                pending: false,
                                denied: false,
                            });
                            // The turn starts in poll, which reads the settings and the key.
                            view.chat.want_turn = true;
                            ui.memory_mut(|mem| mem.request_focus(input_id));
                        }
                    }
                    model_select(ui, settings, models, p, actions);
                });
            });
        });
    view.chat.composer_height = space::S + composer.response.rect.height();
    // A little slack, so a rounding step can never clip the card's bottom border.
    view.chat.composer_height += space::XS;
}

/// The History button and its dropdown: start a new chat, or load a saved one from the cluster's
/// session index, newest first, with each session's age beside it. The active session is listed
/// but disabled — it is the chat already open. Choosing never touches the transcript's scroll
/// state: the popup lives outside the transcript's [`egui::ScrollArea`].
/// A single-line galley cut to `max_w` with an ellipsis, for hand-painted rows.
fn galley_truncated(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    color: egui::Color32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut text = text.to_owned();
    let mut galley = painter.layout_no_wrap(text.clone(), font.clone(), color);
    if galley.size().x <= max_w {
        return galley;
    }
    while text.chars().count() > 1 {
        text.pop();
        galley = painter.layout_no_wrap(format!("{text}…"), font.clone(), color);
        if galley.size().x <= max_w {
            return galley;
        }
    }
    galley
}

fn history_button(ui: &mut egui::Ui, view: &mut ClusterView, p: &Palette) {
    let cluster_id = view.entry.id.clone();
    let response = ui
        .add(
            super::Button::new("", p)
                .small()
                .icon(super::Icon::History)
                .name("Chat history"),
        )
        .on_hover_text("Chat history");
    egui::Popup::menu(&response).width(HISTORY_WIDTH).show(|ui| {
        // The menu shrinks to its content, so the sessions' width is a floor set here, not a
        // hint to the popup.
        ui.set_min_width(HISTORY_WIDTH);
        // Everything in this menu is drawn by hand at absolute positions: the popup's own layout
        // carries a min rect the full width wide, which shifts nested widgets and alignments no
        // matter what the widgets ask for.
        ui.spacing_mut().item_spacing.y = space::S;

        // Starting over is the popup's primary action: an accent-tinted band with the plus glyph
        // and the label centered in it.
        let (band, band_response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
        ui.painter().rect_filled(
            band,
            egui::CornerRadius::same(radius::M),
            p.tint(p.accent, p.card, 0.16),
        );
        let text_galley =
            ui.painter()
                .layout_no_wrap("Start new chat".to_owned(), egui::FontId::proportional(12.5), p.accent);
        let icon_size = 13.0;
        let total_w = icon_size + space::S + text_galley.size().x;
        let left = band.center().x - total_w / 2.0;
        super::Icon::Plus.paint(
            ui.painter(),
            egui::pos2(left + icon_size / 2.0, band.center().y),
            icon_size,
            p.accent,
        );
        ui.painter().galley(
            egui::pos2(
                left + icon_size + space::S,
                band.center().y - text_galley.size().y / 2.0,
            ),
            text_galley,
            p.accent,
        );
        if band_response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            ChatState::new_session(&cluster_id, &mut view.chat);
            ui.close();
            return;
        }
        ui.add_space(space::XS);
        ui.separator();
        ui.add_space(space::XS);
        let sessions = read_index(&chats_dir(), &cluster_id);
        if sessions.is_empty() {
            ui.label(RichText::new("No saved chats yet.").size(12.0).color(p.muted));
            return;
        }
        for entry in sessions.iter().take(MAX_SHOWN_SESSIONS) {
            let active = entry.id == view.chat.session;
            // The title on its own line — the thing one scans to find an old conversation — with
            // the session's age muted and smaller on the line below, both left-aligned and
            // vertically centered as one block.
            let title = if entry.title.is_empty() {
                "Untitled chat"
            } else {
                &entry.title
            };
            let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 42.0), egui::Sense::click());
            let fill = if active {
                p.tint(p.accent, p.card, 0.15)
            } else if response.hovered() {
                p.tint(p.text, p.card, 0.10)
            } else {
                egui::Color32::TRANSPARENT
            };
            if fill != egui::Color32::TRANSPARENT {
                ui.painter()
                    .rect_filled(rect, egui::CornerRadius::same(radius::M), fill);
            }
            let painter = ui.painter();
            let badge_galley = if active {
                Some(painter.layout_no_wrap("Current".to_owned(), egui::FontId::proportional(9.5), p.on_accent))
            } else {
                None
            };
            let badge_w = badge_galley.as_ref().map_or(0.0, |g| g.size().x + 2.0 * space::S);
            // Every row keeps room at its right edge for the delete button.
            let title_max = rect.width() - 2.0 * space::M - badge_w - space::S - DELETE_HIT - space::XS;
            let title_color = if active { p.accent } else { p.text };
            let title_galley =
                galley_truncated(painter, title, egui::FontId::proportional(13.0), title_color, title_max);
            let time_galley =
                painter.layout_no_wrap(relative_time(entry.started), egui::FontId::proportional(11.0), p.muted);
            let title_h = title_galley.size().y;
            let time_h = time_galley.size().y;
            let block_top = rect.center().y - (title_h + space::XXS + time_h) / 2.0;
            let text_x = rect.left() + space::M;
            painter.galley(egui::pos2(text_x, block_top), title_galley, title_color);
            painter.galley(
                egui::pos2(text_x, block_top + title_h + space::XXS),
                time_galley,
                p.muted,
            );
            if let Some(galley) = badge_galley {
                let badge_h = galley.size().y + 2.0 * space::XXS;
                let badge_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.right() - space::M - DELETE_HIT - badge_w / 2.0, rect.center().y),
                    egui::vec2(badge_w, badge_h),
                );
                painter.rect_filled(badge_rect, egui::CornerRadius::same(radius::S), p.accent);
                painter.galley(
                    egui::pos2(
                        badge_rect.center().x - galley.size().x / 2.0,
                        badge_rect.center().y - galley.size().y / 2.0,
                    ),
                    galley,
                    p.on_accent,
                );
            }
            // The delete control, a quiet ✕ that reddens under the pointer. It sits above the
            // row's own click area, so a hit here never opens the session.
            let delete_center = egui::pos2(rect.right() - space::M - DELETE_HIT / 2.0, rect.center().y);
            let delete_rect = egui::Rect::from_center_size(delete_center, egui::vec2(DELETE_HIT, DELETE_HIT));
            let delete_response = ui.interact(
                delete_rect,
                egui::Id::new(("history-delete", &cluster_id, entry.id.as_str())),
                egui::Sense::click(),
            );
            let delete_color = if delete_response.hovered() { p.error } else { p.muted };
            super::Icon::Close.paint(painter, delete_center, 9.0, delete_color);
            let delete_response = delete_response.on_hover_cursor(egui::CursorIcon::PointingHand);
            let response = if delete_response.hovered() {
                response.on_hover_text("Delete this chat")
            } else {
                response
            };
            if delete_response.clicked() {
                if delete_session(&chats_dir(), &cluster_id, &entry.id) && active {
                    // The chat in flight was its file: start fresh rather than keep editing a
                    // transcript with nothing behind it. Unsaved changes go with it — flushing
                    // them would write the deleted session straight back.
                    view.chat.dirty = false;
                    ChatState::new_session(&cluster_id, &mut view.chat);
                }
                ui.close();
            }
            let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
            if active {
                response.on_hover_text("The chat you are in");
            } else if response.clicked() {
                ChatState::load_session(&cluster_id, &mut view.chat, &entry.id);
                ui.close();
            }
        }
    });
}

/// The model the next turn will use: a select when Preferences has fetched a model catalog, a
/// muted label otherwise. Choosing pushes `Action::SetChatModel`, which persists the settings.
fn model_select(ui: &mut egui::Ui, settings: &Settings, models: &[String], p: &Palette, actions: &mut Vec<Action>) {
    let default = settings.ai_model.clone();
    let effective = settings.ai_chat_model.clone().unwrap_or_else(|| default.clone());
    if models.is_empty() {
        ui.label(RichText::new(&effective).size(12.0).color(p.muted))
            .on_hover_text("Model (change it in Preferences > AI)");
        return;
    }
    super::select(ui, &effective, MODEL_SELECT_WIDTH, p, |ui| {
        if ui
            .selectable_label(settings.ai_chat_model.is_none(), format!("Default ({default})"))
            .clicked()
        {
            actions.push(Action::SetChatModel(None));
            ui.close();
        }
        for model in models {
            let chosen = settings.ai_chat_model.as_deref() == Some(model.as_str());
            if ui.selectable_label(chosen, model).clicked() {
                actions.push(Action::SetChatModel(Some(model.clone())));
                ui.close();
            }
        }
    });
}

/// Stages one picked image file: read, capped, decoded, downscaled and encoded.
fn stage_file(chat: &mut ChatState, path: &PathBuf) {
    if chat.attachments.len() >= MAX_ATTACHMENTS {
        chat.error = Some(format!("At most {MAX_ATTACHMENTS} images can be attached at once."));
        return;
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            chat.error = Some(format!("Couldn't read {}: {err}", path.display()));
            return;
        }
    };
    if bytes.len() > MAX_FILE_BYTES {
        chat.error = Some(format!(
            "{} is over the {} MB image limit.",
            path.display(),
            MAX_FILE_BYTES / (1024 * 1024)
        ));
        return;
    }
    match process_file(&bytes) {
        Ok(image) => chat.attachments.push(image),
        Err(error) => chat.error = Some(error),
    }
}

/// Stages the clipboard's image, if it holds one.
fn paste_image(chat: &mut ChatState) {
    if chat.attachments.len() >= MAX_ATTACHMENTS {
        chat.error = Some(format!("At most {MAX_ATTACHMENTS} images can be attached at once."));
        return;
    }
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        chat.error = Some("Couldn't open the system clipboard.".into());
        return;
    };
    let Ok(image) = clipboard.get_image() else {
        // Text, or nothing: nothing to stage.
        return;
    };
    match process_clipboard(image.width, image.height, image.bytes.into_owned()) {
        Ok(attachment) => chat.attachments.push(attachment),
        Err(error) => chat.error = Some(error),
    }
}

/// Prepares an image file for the wire: unchanged PNG and JPEG travel as they were read; anything
/// longer than [`MAX_EDGE`] is downscaled and re-encoded as PNG.
fn process_file(bytes: &[u8]) -> Result<AttachedImage, String> {
    let format = image::guess_format(bytes).map_err(|_| "Not a readable image.".to_string())?;
    let mime = match format {
        image::ImageFormat::Png => "image/png",
        image::ImageFormat::Jpeg => "image/jpeg",
        _ => return Err("Only PNG and JPEG images can be attached.".into()),
    };
    let decoded = decode_image(bytes)?;
    if decoded.width().max(decoded.height()) > MAX_EDGE {
        return encode_png(&decoded);
    }
    Ok(AttachedImage {
        media_type: mime.into(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// Prepares clipboard RGBA pixels for the wire, always as PNG.
fn process_clipboard(width: usize, height: usize, bytes: Vec<u8>) -> Result<AttachedImage, String> {
    let Some(buffer) = image::RgbaImage::from_raw(width as u32, height as u32, bytes) else {
        return Err("The clipboard image could not be read.".into());
    };
    encode_png(&image::DynamicImage::ImageRgba8(buffer))
}

/// Decodes an image with explicit limits, instead of the decoder's own 512 MB allocation default.
fn decode_image(bytes: &[u8]) -> Result<image::DynamicImage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes));
    reader = reader
        .with_guessed_format()
        .map_err(|err| format!("Couldn't read that image: {err}"))?;
    // The decoder's own default allows half a gigabyte of allocation, far more than a chat
    // attachment needs. `Limits` is non-exhaustive, so it is default-built and then narrowed.
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_PIXELS);
    limits.max_image_height = Some(MAX_PIXELS);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|err| format!("Couldn't read that image: {err}"))
}

/// Downscales an image past [`MAX_EDGE`] and encodes it as PNG.
fn encode_png(decoded: &image::DynamicImage) -> Result<AttachedImage, String> {
    let resized = if decoded.width().max(decoded.height()) > MAX_EDGE {
        decoded.resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Triangle)
    } else {
        decoded.clone()
    };
    let mut out = std::io::Cursor::new(Vec::new());
    resized
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|err| format!("Couldn't encode that image: {err}"))?;
    Ok(AttachedImage {
        media_type: "image/png".into(),
        data: base64::engine::general_purpose::STANDARD.encode(out.into_inner()),
    })
}

/// The chat's decoded image textures: the map plus the age order that keeps it bounded, so a long
/// transcript of pictures cannot grow it without end.
struct Textures<'a> {
    map: &'a mut HashMap<u64, egui::TextureHandle>,
    order: &'a mut VecDeque<u64>,
}

/// The texture for one attachment's image, decoded once and kept in the chat's cache.
fn image_texture(
    textures: &mut Textures<'_>,
    ctx: &egui::Context,
    image: &AttachedImage,
) -> Option<egui::TextureHandle> {
    let key = image_key(image);
    if let Some(texture) = textures.map.get(&key) {
        return Some(texture.clone());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(&image.data).ok()?;
    let decoded = decode_image(&bytes).ok()?;
    let color = egui::ColorImage::from_rgba_unmultiplied(
        [decoded.width() as usize, decoded.height() as usize],
        decoded.to_rgba8().as_raw(),
    );
    let texture = ctx.load_texture(format!("chat-image-{key}"), color, egui::TextureOptions::LINEAR);
    textures.map.insert(key, texture.clone());
    textures.order.push_back(key);
    // Dropping a transcript message does not evict its texture eagerly; the cap bounds the cache
    // whatever the transcript does.
    while textures.order.len() > TEXTURE_CACHE_MAX {
        let Some(oldest) = textures.order.pop_front() else {
            break;
        };
        textures.map.remove(&oldest);
    }
    Some(texture)
}

/// The cache key of one attachment: a hash of its base64 data, so identical images share a texture.
fn image_key(image: &AttachedImage) -> u64 {
    text_key(&image.data)
}

/// A cache key from a hash of `text`, the same scheme the texture map uses.
fn text_key(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A square rounded thumbnail of one attachment, with hover text describing it.
fn thumbnail(ui: &mut egui::Ui, textures: &mut Textures<'_>, image: &AttachedImage, px: f32) -> egui::Response {
    let Some(texture) = image_texture(textures, ui.ctx(), image) else {
        let (_, response) = ui.allocate_exact_size(egui::vec2(px, px), egui::Sense::hover());
        return response;
    };
    ui.add(
        egui::Image::new(&texture)
            .fit_to_exact_size(egui::vec2(px, px))
            .corner_radius(radius::M),
    )
    .on_hover_text(format!(
        "attached image ({}, {})",
        image.media_type,
        weight_text(&image.data)
    ))
}

/// An image's decoded size, for hover text.
fn weight_text(data: &str) -> String {
    let bytes = data.len() * 3 / 4;
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", (bytes as f64 / 1024.0).max(1.0))
    }
}

/// The transcript's empty state: what the assistant does, and where to start.
fn empty_state(ui: &mut egui::Ui, view: &mut ClusterView, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.16);
        ui.label(
            RichText::new("Ask about this cluster")
                .size(15.0)
                .semibold()
                .color(p.text),
        );
        ui.add(
            egui::Label::new(
                RichText::new(
                    "The assistant investigates with read-only tools and brings write actions to you for approval.",
                )
                .size(12.0)
                .color(p.muted),
            )
            .wrap(),
        );
        ui.add_space(space::M);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::S, space::XS);
            for suggestion in SUGGESTIONS {
                if super::small_button(ui, suggestion, p).clicked() {
                    view.chat.input = suggestion.to_string();
                    ui.memory_mut(|mem| mem.request_focus(egui::Id::new((INPUT_ID, view.entry.id.as_str()))));
                }
            }
        });
    });
}

/// What rendering one transcript line needs from the chat state, bundled to keep
/// [`render_message`]'s arguments short.
struct Render<'a> {
    /// The width every message card wraps at: the transcript's content width minus the cards' side
    /// margins, measured once per page render so a message can never be laid out at two widths
    /// (a markdown cache reused at a different width would render a layout it was not built for).
    card_width: f32,
    caches: &'a mut HashMap<u64, CommonMarkCache>,
    textures: Textures<'a>,
    /// Calls whose RBAC precheck is still running; their cards hold the buttons back.
    checking: &'a [String],
    p: &'a Palette,
    /// Approval buttons clicked this frame, reported back to [`page`].
    clicked: &'a mut Vec<(bool, ToolCall)>,
}

/// The markdown theme adapter: maps the resolved palette to the text style and visuals the
/// markdown viewer reads, so an answer's headings, links, quotes and code match the theme. It is
/// deterministic and side-effect free — it reads only the palette passed in, nothing else.
fn markdown_theme(ui: &mut egui::Ui, p: &Palette) {
    let style = ui.style_mut();
    // Headings and strong text: bold is applied by the viewer; the theme picks the color and size.
    style
        .text_styles
        .insert(egui::TextStyle::Heading, egui::FontId::proportional(15.5));
    style
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, egui::FontId::monospace(12.0));
    // Inline code carries the raised panel's background; a code block sits on the deepest surface.
    style.visuals.code_bg_color = p.tint(p.text, p.panel, 0.10);
    style.visuals.extreme_bg_color = p.tint(p.text, p.bg, 0.10);
    // Links and block quotes: links take the accent and egui underlines them; quotes fall back to
    // the muted color.
    style.visuals.hyperlink_color = p.accent;
    style.visuals.weak_text_color = Some(p.muted);
}

/// One block of an assistant message: markdown prose the viewer renders, or a pipe table the
/// page renders in its own table style.
enum Block {
    Text(String),
    Table(MarkdownTable),
}

/// A markdown pipe table, already parsed into cells.
struct MarkdownTable {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
    /// Column alignment from the delimiter row (`:---`, `:---:`, `---:`), one per column.
    aligns: Vec<Align>,
}

/// Splits an assistant message into prose blocks and pipe tables. Tables outside code fences are
/// lifted out verbatim, so [`render_chat_table`] can lay them out; everything else stays in its
/// original text, which the markdown viewer renders exactly as if the tables were still there.
fn split_blocks(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut prose = String::new();
    let mut lines = text.lines().peekable();
    // The current fenced code block's marker ("```" or "~~~"), when one is open. Tables inside
    // a fence are just text and must reach the viewer untouched.
    let mut fence: Option<(char, usize)> = None;

    let flush = |prose: &mut String, blocks: &mut Vec<Block>| {
        if !prose.trim().is_empty() {
            blocks.push(Block::Text(std::mem::take(prose)));
        }
    };

    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        // Fences: three or more backticks or tildes open a block (optionally with an info
        // string like ```rust), and a run of the same marker at least as long closes it.
        let c = trimmed.chars().next().unwrap_or(' ');
        let run = trimmed.chars().take_while(|&x| x == c).count();
        if (c == '`' || c == '~') && run >= 3 {
            let rest = &trimmed[run..];
            let closes = fence
                .as_ref()
                .is_some_and(|(open_c, open_count)| *open_c == c && run >= *open_count && rest.trim().is_empty());
            let opens = fence.is_none() && (rest.trim().is_empty() || !rest.contains(c));
            if closes || opens {
                fence = if closes { None } else { Some((c, run)) };
                prose.push_str(line);
                prose.push('\n');
                continue;
            }
        }
        if fence.is_none() {
            // A table starts at a line containing a pipe whose next line is a delimiter row.
            if line.contains('|') && lines.peek().is_some_and(|next| parse_aligns(next).is_some()) {
                let header = split_row(line);
                let aligns = parse_aligns(lines.next().expect("peeked")).expect("checked above");
                let mut rows = Vec::new();
                while let Some(row) = lines.peek() {
                    if !row.contains('|') || row.trim_start().starts_with("```") || row.trim_start().starts_with("~~~")
                    {
                        break;
                    }
                    let mut cells = split_row(lines.next().expect("peeked"));
                    cells.resize(header.len().max(cells.len()), String::new());
                    rows.push(cells);
                }
                let width = header.len().max(aligns.len());
                flush(&mut prose, &mut blocks);
                blocks.push(Block::Table(MarkdownTable {
                    header: {
                        let mut header = header;
                        header.resize(width, String::new());
                        header
                    },
                    rows: rows
                        .into_iter()
                        .map(|mut row| {
                            row.resize(width, String::new());
                            row
                        })
                        .collect(),
                    aligns: {
                        let mut aligns = aligns;
                        aligns.resize(width, Align::LEFT);
                        aligns
                    },
                }));
                continue;
            }
        }
        prose.push_str(line);
        prose.push('\n');
    }
    flush(&mut prose, &mut blocks);
    blocks
}

/// Splits one pipe-table row into trimmed cells, honoring `\|` escapes.
fn split_row(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    // A trailing pipe only ends the row when it is not itself escaped.
    let line = if line.ends_with("|") && !line.ends_with("\\|") {
        &line[..line.len() - 1]
    } else {
        line
    };
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            if c == '|' {
                current.push('|');
            } else {
                current.push('\\');
                current.push(c);
            }
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '|' {
            cells.push(std::mem::take(&mut current).trim().to_string());
        } else {
            current.push(c);
        }
    }
    if escaped {
        current.push('\\');
    }
    cells.push(current.trim().to_string());
    cells
}

/// The column alignment a delimiter row declares: `Some(aligns)` only when every cell is a
/// `:---`, `:---:`, `---:` or `---` run of dashes, so a plain text line with a pipe is never
/// mistaken for one.
fn parse_aligns(line: &str) -> Option<Vec<Align>> {
    let cells = split_row(line);
    // The outer cells of a split are empty when the row is framed by pipes; interior empties
    // make it not a delimiter row.
    if cells.iter().any(|cell| cell.is_empty()) {
        return None;
    }
    let mut aligns = Vec::new();
    for cell in &cells {
        let dashes = cell.chars().filter(|&c| c == '-').count();
        if dashes == 0 || !cell.chars().all(|c| c == '-' || c == ':') {
            return None;
        }
        let left = cell.starts_with(':');
        let right = cell.ends_with(':');
        aligns.push(match (left, right) {
            (true, true) => Align::Center,
            (false, true) => Align::RIGHT,
            _ => Align::LEFT,
        });
    }
    Some(aligns)
}

/// One answer's pipe table, drawn as a card in the app's own table style. Column widths are
/// measured from the cells themselves — one line of text per cell, capped at [`TABLE_COLUMN_MAX`]
/// and scaled down to fit the transcript — so the table hugs its content instead of negotiating
/// widths through a sizing pass. Rows grow when a capped column wraps its text.
fn render_chat_table(ui: &mut egui::Ui, table: &MarkdownTable, id: egui::Id, p: &Palette) {
    use egui_extras::{Column, TableBuilder};

    // The ideal one-line width of each column, padding included.
    let measured: Vec<f32> = (0..table.header.len())
        .map(|index| {
            let mut width = chat_table_cell_width(ui, &chat_table_text(&table.header[index]), TableFont::Header)
                + 0.4 * chat_table_text(&table.header[index]).chars().count() as f32;
            for row in &table.rows {
                let cell = row.get(index).map(String::as_str).unwrap_or("");
                width = width.max(chat_table_cell_width(ui, cell, TableFont::from_cell(cell)));
            }
            (width + 12.0).min(TABLE_COLUMN_MAX)
        })
        .collect();

    // Fit to content, but never wider than the cap: when the measured columns still exceed the
    // room the table has, they give up width evenly and their text wraps.
    let available = ui.available_width().min(TABLE_MAX_WIDTH);
    let total: f32 = measured.iter().sum();
    let widths: Vec<f32> = if total > available {
        let scale = available / total;
        measured.iter().map(|w| (w * scale).max(48.0)).collect()
    } else {
        measured
    };

    // Row heights from the wrapped text, so a capped column grows its row instead of clipping.
    let row_heights: Vec<f32> = table
        .rows
        .iter()
        .map(|row| {
            let mut height: f32 = 26.0;
            for (index, cell) in row.iter().enumerate() {
                let width = widths.get(index).copied().unwrap_or(120.0) - 12.0;
                let height_needed = ui
                    .painter()
                    .layout(
                        chat_table_text(cell),
                        TableFont::from_cell(cell).font(),
                        egui::Color32::WHITE,
                        width.max(24.0),
                    )
                    .rect
                    .height();
                height = height.max(height_needed + 10.0);
            }
            height
        })
        .collect();

    ui.add_space(space::XXS);
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::M)
        .inner_margin(margin_xy(space::S, space::XS))
        .show(ui, |ui| {
            ui.set_max_width(available);
            let mut builder = TableBuilder::new(ui)
                .id_salt(id)
                .vscroll(false)
                .striped(false)
                .auto_shrink([true, true])
                .cell_layout(egui::Layout::left_to_right(Align::Center));
            for width in &widths {
                builder = builder.column(Column::exact(*width));
            }
            builder
                .header(24.0, |mut header| {
                    for (index, cell) in table.header.iter().enumerate() {
                        let align = table.aligns.get(index).copied().unwrap_or(Align::LEFT);
                        header.col(|ui| {
                            chat_table_cell(ui, cell, align, true, p);
                            // The hairline under the header, drawn per cell so it spans the
                            // whole table however wide its columns ended up.
                            let rect = ui.max_rect();
                            ui.painter()
                                .hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(1.0, p.border));
                        });
                    }
                })
                .body(|body| {
                    body.heterogeneous_rows(row_heights.into_iter(), |mut row| {
                        let cells = &table.rows[row.index()];
                        for (index, cell) in cells.iter().enumerate() {
                            let align = table.aligns.get(index).copied().unwrap_or(Align::LEFT);
                            row.col(|ui| chat_table_cell(ui, cell, align, false, p));
                        }
                    });
                });
        });
    ui.add_space(space::XXS);
}

/// The fonts a table cell renders with, shared by the width measuring and the rendering.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TableFont {
    Header,
    Body,
    Code,
}

impl TableFont {
    /// The font a cell's text renders with, from the cell's own markdown.
    fn from_cell(cell: &str) -> Self {
        if is_code_cell(cell) { Self::Code } else { Self::Body }
    }

    fn font(&self) -> egui::FontId {
        match self {
            Self::Header => egui::FontId::proportional(11.0),
            Self::Body => egui::FontId::proportional(13.0),
            Self::Code => egui::FontId::monospace(12.0),
        }
    }
}

/// Whether a whole cell is a `` `code` `` span, which renders as a monospace chip.
fn is_code_cell(text: &str) -> bool {
    text.len() >= 2 && text.starts_with('`') && text.ends_with('`') && !text[1..text.len() - 1].contains('`')
}

/// The text a cell shows: a code span without its backticks, plain text with the leftover
/// inline markdown markers stripped.
fn chat_table_text(cell: &str) -> String {
    let cell = cell.trim();
    if is_code_cell(cell) {
        cell[1..cell.len() - 1].to_string()
    } else {
        cell.replace('`', "").replace("**", "")
    }
}

/// The width a cell occupies on one line, chip margins included.
fn chat_table_cell_width(ui: &egui::Ui, text: &str, font: TableFont) -> f32 {
    let (text, extra) = if font == TableFont::Code {
        (text.to_string(), 8.0)
    } else {
        (text.to_string(), 0.0)
    };
    ui.painter()
        .layout_no_wrap(text, font.font(), egui::Color32::WHITE)
        .rect
        .width()
        + extra
}

/// One table cell: uppercase letter-spaced header text, or a body cell where a whole-cell
/// `` `code` `` span renders as a monospace chip and everything else as plain text. Labels wrap,
/// since the row heights already account for the columns they land in.
fn chat_table_cell(ui: &mut egui::Ui, cell: &str, align: Align, header: bool, p: &Palette) {
    let code = !header && is_code_cell(cell);
    let text = chat_table_text(cell);
    let layout = match align {
        Align::RIGHT => Layout::right_to_left(Align::Center),
        Align::Center => Layout::left_to_right(Align::Center).with_main_align(Align::Center),
        _ => Layout::left_to_right(Align::Center),
    };
    ui.with_layout(layout, |ui| {
        if header {
            ui.label(
                RichText::new(text.to_uppercase())
                    .semibold()
                    .size(11.0)
                    .extra_letter_spacing(0.4)
                    .color(p.muted),
            );
        } else if code {
            egui::Frame::new()
                .fill(p.tint(p.text, p.panel, 0.10))
                .corner_radius(radius::S)
                .inner_margin(margin_xy(4.0, 2.0))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(
                        RichText::new(text).monospace().size(12.0).color(p.text),
                    ));
                });
        } else {
            ui.add(egui::Label::new(RichText::new(text).size(13.0).color(p.text)));
        }
    });
}

/// One transcript line: the user's prompt as a neutral bubble on the right, the assistant's answer
/// as markdown straight on the transcript surface, and each tool call as a compact card. The turn
/// boundary is carried by the row backgrounds — no speaker labels.
fn render_message(ui: &mut egui::Ui, message: &ChatMessage, render: &mut Render<'_>) {
    let Render {
        card_width,
        caches,
        textures,
        checking,
        p,
        clicked,
    } = render;
    let card_width = *card_width;
    match message.role {
        Role::User => {
            // The user's prompt is the turn boundary: a distinct neutral gray block — never a
            // status or accent color — with one band of padding so the text does not touch the
            // highlighted block edge, in plain text on the default foreground. A little extra
            // air above it, so question and answer read as separate blocks.
            ui.add_space(space::S);
            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                let mut corner = egui::CornerRadius::same(radius::L);
                corner.se = radius::S;
                egui::Frame::new()
                    .fill(p.tint(p.text, p.card, 0.09))
                    .corner_radius(corner)
                    .inner_margin(margin_xy(space::M, space::S))
                    .show(ui, |ui| {
                        ui.set_max_width((card_width * 0.78).min(520.0));
                        // Attached images sit in a row above the text of the message.
                        if !message.images.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = space::S;
                                for image in &message.images {
                                    thumbnail(ui, textures, image, MESSAGE_THUMB);
                                }
                            });
                            ui.add_space(space::XS);
                        }
                        ui.label(RichText::new(&message.text).size(13.0).color(p.text));
                    });
            });
        }
        Role::Assistant => {
            // The assistant's answer stays on the regular transcript surface — no card, no border,
            // no label; the markdown itself is the presentation. It breathes away from the tool
            // rows above it like the user's prompt does.
            ui.add_space(space::S);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.set_max_width(card_width.max(240.0));
                markdown_theme(ui, p);
                // Every message renders in its own id space. egui gives the anonymous
                // child uis of one parent the same stable id, and the viewer keys its
                // tables by that ui id (`ui.id().with("_table").with(n)` in
                // egui_commonmark, where `n` restarts at 0 per message), so two messages'
                // tables would otherwise share one `Grid` id and their rows be laid out
                // on top of each other. The salt is the same message hash the cache uses,
                // so identical texts still share a cache while getting separate ids.
                let key = text_key(&message.text);
                ui.push_id(("ai-chat-markdown", key), |ui| {
                    // Pipe tables are pulled out of the markdown and rendered by [`render_chat_table`]
                    // in the app's own table style; the viewer gets the prose between them.
                    for (index, block) in split_blocks(&message.text).into_iter().enumerate() {
                        match block {
                            Block::Text(text) => {
                                // The cache is keyed by the block, not its index alone, so a
                                // trimmed or reloaded transcript can never bind a layout to the
                                // wrong message. It stores no layout of its own — plain `show`
                                // keeps only scroll and link-hook state — so a stable width is
                                // all it needs to stay valid.
                                let block_key = text_key(&format!("{index}\u{1}{text}"));
                                egui_commonmark::CommonMarkViewer::new().show(
                                    ui,
                                    caches.entry(block_key).or_default(),
                                    &text,
                                );
                            }
                            Block::Table(table) => {
                                render_chat_table(ui, &table, egui::Id::new(("ai-chat-table", key, index)), p);
                            }
                        }
                    }
                });
            });
        }
        Role::Tool => {
            let Some(call) = &message.call else { return };
            // The assistant's activity, kept deliberately quiet: a plain muted line on the
            // transcript surface — no card — that only grows buttons when a write waits for the
            // user's decision.
            ui.add_space(space::XXS);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                ui.add_space(space::S);
                if message.denied {
                    ui.label(RichText::new("●").size(9.0).color(p.error));
                } else if message.pending && checking.contains(&call.id) {
                    // The RBAC precheck is still in flight; hold the buttons until it answers.
                    ui.add(egui::Spinner::new().size(11.0).color(p.muted));
                } else if message.pending {
                    ui.label(RichText::new("●").size(9.0).color(p.warning));
                } else {
                    match message.ok {
                        None => {
                            ui.add(egui::Spinner::new().size(11.0).color(p.muted));
                        }
                        Some(ok) => {
                            ui.label(RichText::new("●").size(9.0).color(if ok {
                                p.ok.gamma_multiply(0.7)
                            } else {
                                p.error.gamma_multiply(0.8)
                            }));
                        }
                    }
                }
                ui.label(RichText::new(&call.name).monospace().size(11.0).color(p.muted));
                // The summary and its status continue the tool name on the same line, so the
                // whole row reads as one assistant-side activity, never as user text.
                ui.add(egui::Label::new(RichText::new(&message.summary).size(11.0).color(p.muted)).truncate())
                    .on_hover_text(&message.summary);
                if message.pending && checking.contains(&call.id) {
                    ui.label(RichText::new("Checking permissions…").size(11.0).color(p.muted));
                } else if message.pending {
                    ui.label(RichText::new("Needs approval").size(11.0).color(p.muted));
                } else if message.denied {
                    ui.label(RichText::new("Denied by RBAC").size(11.0).color(p.muted))
                        .on_hover_text(&message.text);
                } else {
                    match message.ok {
                        None => ui.label(RichText::new("Running…").size(11.0).color(p.muted)),
                        Some(true) => ui
                            .label(RichText::new("Done").size(11.0).color(p.ok.gamma_multiply(0.7)))
                            .on_hover_text(tooltip_body(&message.text)),
                        Some(false) => ui
                            .label(
                                RichText::new(format!("Failed: {}", brief(&message.text)))
                                    .size(11.0)
                                    .color(p.error.gamma_multiply(0.8)),
                            )
                            .on_hover_text(tooltip_body(&message.text)),
                    };
                }
            });
            if message.pending && !checking.contains(&call.id) {
                ui.horizontal(|ui| {
                    ui.add_space(space::M);
                    ui.spacing_mut().item_spacing.x = space::S;
                    ui.label(
                        RichText::new("This write needs your approval.")
                            .size(11.5)
                            .color(p.warning),
                    );
                    if ui.add(super::Button::new("Approve", p).small().primary()).clicked() {
                        clicked.push((true, call.clone()));
                    }
                    if super::small_button(ui, "Reject", p).clicked() {
                        clicked.push((false, call.clone()));
                    }
                });
            }
        }
    }
}

/// The thinking indicator, the transcript's last line while the assistant's turn is in flight:
/// three accent dots that bob and fade in sequence — the wave travels left to right, lifting each
/// dot's height, size and opacity on a phase offset — on the transcript surface like the
/// assistant's own rows. The repaint loop in [`poll`] keeps frames coming while the turn runs.
fn thinking(ui: &mut egui::Ui, p: &Palette) {
    ui.add_space(space::S);
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        let time = ui.input(|i| i.time) as f32;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.label(RichText::new("Thinking").size(13.0).color(p.muted));
            let (rect, _) = ui.allocate_exact_size(egui::vec2(24.0, 16.0), egui::Sense::hover());
            let center_y = rect.center().y + 1.0;
            for i in 0..3 {
                // A smooth 0..1 pulse per dot, phase-shifted so the wave rolls left to right.
                let wave = (time * 3.2 - i as f32 * 0.7).sin() * 0.5 + 0.5;
                // The leading dot also brightens toward the accent's full strength, and the
                // trailing one stays visible instead of dropping out entirely.
                let alpha = 0.30 + 0.70 * wave;
                let radius = 2.0 + 1.1 * wave;
                ui.painter().circle_filled(
                    egui::pos2(rect.left() + 3.0 + i as f32 * 7.5, center_y - 2.2 * wave),
                    radius,
                    p.accent.gamma_multiply(alpha),
                );
            }
        });
    });
}

/// The first line of a tool result, capped, for the compact status text.
fn brief(text: &str) -> String {
    const CAP: usize = 96;
    let first = text.lines().next().unwrap_or_default().trim();
    let mut out: String = first.chars().take(CAP).collect();
    if first.chars().count() > CAP {
        out.push('…');
    }
    out
}

/// A tool result for a tooltip, capped so a huge result stays responsive.
fn tooltip_body(text: &str) -> String {
    const CAP: usize = 4000;
    if text.chars().count() <= CAP {
        return text.to_string();
    }
    format!("{}\n…", text.chars().take(CAP).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::AttachedImage;

    fn attachment(data: &str) -> AttachedImage {
        AttachedImage {
            media_type: "image/png".into(),
            data: data.into(),
        }
    }

    fn user_message(text: &str, images: Vec<AttachedImage>) -> ChatMessage {
        ChatMessage {
            role: Role::User,
            text: text.into(),
            images,
            summary: String::new(),
            call: None,
            ok: None,
            pending: false,
            denied: false,
        }
    }

    fn tool_message(call: ToolCall, pending: bool) -> ChatMessage {
        ChatMessage {
            role: Role::Tool,
            text: String::new(),
            summary: String::new(),
            call: Some(call),
            ok: if pending { None } else { Some(true) },
            pending,
            denied: false,
            images: Vec::new(),
        }
    }

    #[test]
    fn build_turns_carries_user_images_through() {
        let image = attachment("aGk=");
        let messages = vec![user_message("look at this", vec![image.clone()])];
        assert_eq!(
            build_turns(&messages),
            vec![crate::ai::ChatTurn::User {
                text: "look at this".into(),
                images: vec![image],
            }]
        );
    }

    #[test]
    fn chat_messages_round_trip_through_json_with_images() {
        let messages = vec![
            user_message("look at this", vec![attachment("aGk=")]),
            tool_message(
                ToolCall {
                    id: "t1".into(),
                    name: "scale".into(),
                    arguments: serde_json::json!({"replicas": 2}),
                },
                true,
            ),
        ];
        let json = serde_json::to_string(&messages).unwrap();
        let back: Vec<ChatMessage> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, messages);
    }

    #[test]
    fn a_chat_file_without_the_images_field_still_loads() {
        let json =
            r#"[{"role":"User","text":"hello","summary":"","call":null,"ok":null,"pending":false,"denied":false}]"#;
        let back: Vec<ChatMessage> = serde_json::from_str(json).unwrap();
        assert_eq!(back.len(), 1);
        assert!(back[0].images.is_empty());
    }

    #[test]
    fn the_safe_id_replaces_odd_characters_and_keeps_ids_distinct() {
        let id = safe_id("arn:aws:eks:us-east-1:1/cluster-name");
        assert!(id.starts_with("arn_aws_eks_us_east_1_1_cluster_name"));
        assert_eq!(safe_id("prod"), safe_id("prod"));
        assert_ne!(safe_id("prod"), safe_id("prod.east"));
        // The stem is capped, and the hash suffix keeps ids that share their stem apart.
        let long = "x".repeat(120);
        let other = format!("{long}y");
        assert!(safe_id(&long).len() < 80);
        assert_ne!(safe_id(&long), safe_id(&other));
    }

    #[test]
    fn history_is_truncated_and_heavy_images_drop_whole_exchange_groups() {
        let big = "a".repeat(IMAGE_BUDGET / 2 + 1024);
        let calls = ToolCall {
            id: "t1".into(),
            name: "scale".into(),
            arguments: serde_json::json!({}),
        };
        let messages = vec![
            user_message("old", vec![attachment(&big)]),
            tool_message(calls.clone(), false),
            user_message("newer", vec![attachment(&big)]),
            user_message("newest", Vec::new()),
        ];
        let kept = trimmed(&messages);
        // The old exchange — the user message and the tool round it started — leaves as one
        // piece, so what stays never begins with a tool result whose turn was cut.
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].text, "newer");
        assert_eq!(kept[0].role, Role::User);
        // A light transcript keeps everything.
        let light = vec![user_message("one", Vec::new()), user_message("two", Vec::new())];
        let kept = trimmed(&light);
        assert_eq!(kept.len(), 2);
    }

    #[test]
    fn history_keeps_only_the_last_two_hundred_messages() {
        let messages: Vec<ChatMessage> = (0..201)
            .map(|index| user_message(&format!("message {index}"), Vec::new()))
            .collect();
        let kept = trimmed(&messages);
        assert_eq!(kept.len(), MAX_HISTORY);
        assert_eq!(kept[0].text, "message 1");
        assert_eq!(kept.last().unwrap().text, "message 200");
    }

    #[test]
    fn a_tool_result_is_never_sent_without_the_turn_carrying_its_call() {
        // A transcript that starts mid-exchange, as an older message-wise trim could have left
        // it: the tool result is there, its calling turn is not.
        let messages = vec![
            tool_message(
                ToolCall {
                    id: "r1".into(),
                    name: "scale".into(),
                    arguments: serde_json::json!({}),
                },
                false,
            ),
            user_message("and then?", Vec::new()),
        ];
        let turns = build_turns(&messages);
        // The result still goes out only after an assistant turn that carries its call, so no
        // provider can reject the conversation.
        assert!(matches!(
            &turns[0],
            crate::ai::ChatTurn::Assistant { tool_calls, .. } if tool_calls.iter().any(|call| call.id == "r1")
        ));
        assert!(matches!(&turns[1], crate::ai::ChatTurn::ToolResult { .. }));
    }

    #[test]
    fn older_tool_results_are_compacted_but_the_newest_stay_full() {
        use crate::ai::ChatTurn;
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "get_resource".into(),
            arguments: serde_json::json!({}),
        };
        let big = "x".repeat(COMPACT_RESULT_CAP + 500);
        let mut turns: Vec<ChatTurn> = (0..12)
            .map(|i| ChatTurn::ToolResult {
                call: call(&format!("t{i}")),
                ok: true,
                body: big.clone(),
            })
            .collect();
        // The assistant answered after these results, so it has read them all.
        turns.push(ChatTurn::Assistant {
            text: "here is what I found".into(),
            tool_calls: Vec::new(),
        });
        compact_old_tool_results(&mut turns);
        // The oldest 12-8 results are capped; the newest eight keep their full detail.
        for (index, turn) in turns.iter().enumerate().take(12) {
            let ChatTurn::ToolResult { body, .. } = turn else {
                panic!("tool result expected")
            };
            if index < 4 {
                assert!(
                    body.chars().count() < big.chars().count(),
                    "result {index} should be capped"
                );
                assert!(body.ends_with("\n…[older result trimmed to keep the context small]"));
            } else {
                assert_eq!(body, &big, "result {index} should stay full");
            }
        }
        // A short conversation is left untouched: a small result keeps its exact body.
        let mut turns: Vec<ChatTurn> = (0..RECENT_TOOL_RESULTS)
            .map(|i| ChatTurn::ToolResult {
                call: call(&format!("s{i}")),
                ok: true,
                body: "done".into(),
            })
            .collect();
        compact_old_tool_results(&mut turns);
        assert!(
            turns
                .iter()
                .all(|turn| matches!(&turn, ChatTurn::ToolResult { body, .. } if body == "done"))
        );
    }

    #[test]
    fn results_the_assistant_has_not_read_yet_are_never_compacted_as_old() {
        use crate::ai::ChatTurn;
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "get_metrics".into(),
            arguments: serde_json::json!({}),
        };
        let result = |id: &str, body: &str| ChatTurn::ToolResult {
            call: call(id),
            ok: true,
            body: body.into(),
        };
        // One round of twenty reads, as the prompt's "batch independent read calls" produces: an
        // earlier answered round, then the batch whose results the assistant is about to read.
        let big = "x".repeat(13_000);
        let mut turns = vec![
            ChatTurn::User {
                text: "first".into(),
                images: Vec::new(),
            },
            ChatTurn::Assistant {
                text: String::new(),
                tool_calls: vec![call("old")],
            },
            result("old", &big),
            ChatTurn::Assistant {
                text: "answered".into(),
                tool_calls: Vec::new(),
            },
            ChatTurn::User {
                text: "which workload uses the most?".into(),
                images: Vec::new(),
            },
            ChatTurn::Assistant {
                text: String::new(),
                tool_calls: (0..20).map(|i| call(&format!("b{i}"))).collect(),
            },
        ];
        turns.extend((0..20).map(|i| result(&format!("b{i}"), &big)));
        compact_old_tool_results(&mut turns);
        // Every result of the unread batch arrives whole, the first ones included.
        for turn in &turns[6..] {
            let ChatTurn::ToolResult { body, .. } = turn else {
                panic!("tool result expected")
            };
            assert_eq!(body.len(), big.len(), "an unread result must reach the model whole");
        }
        // The round answered before it is old news and is capped as before.
        let ChatTurn::ToolResult { body, .. } = &turns[2] else {
            panic!("tool result expected")
        };
        assert!(body.ends_with("\n…[older result trimmed to keep the context small]"));

        // A batch too heavy to send whole shares the newest results' budget, and says it was cut.
        let huge = "y".repeat(crate::ai::TOOL_BODY_CAP);
        let mut turns = vec![ChatTurn::Assistant {
            text: String::new(),
            tool_calls: (0..20).map(|i| call(&format!("h{i}"))).collect(),
        }];
        turns.extend((0..20).map(|i| result(&format!("h{i}"), &huge)));
        compact_old_tool_results(&mut turns);
        let total: usize = turns
            .iter()
            .map(|turn| match turn {
                ChatTurn::ToolResult { body, .. } => {
                    assert!(body.contains("result cut short"));
                    body.len()
                }
                _ => 0,
            })
            .sum();
        assert!(total <= RECENT_TOOL_RESULTS * crate::ai::TOOL_BODY_CAP + 20 * 200);
    }

    #[test]
    fn the_history_cap_never_cuts_inside_an_exchange() {
        let call = |i: usize| ToolCall {
            id: format!("c{i}"),
            name: "get_metrics".into(),
            arguments: serde_json::json!({}),
        };
        // Three questions, each starting 120 tool calls: the count cut lands mid-group.
        let mut messages = Vec::new();
        for question in 0..3 {
            messages.push(user_message(&format!("question {question}"), Vec::new()));
            messages.extend((0..120).map(|i| tool_message(call(question * 1000 + i), false)));
        }
        let kept = trimmed(&messages);
        assert_eq!(kept[0].role, Role::User, "what stays begins at a user message");
        assert_eq!(kept[0].text, "question 2");
        assert_eq!(kept.len(), 121);
        // One group alone over the cap stays whole instead of losing its question.
        let mut single = vec![user_message("only question", Vec::new())];
        single.extend((0..(MAX_HISTORY + 20)).map(|i| tool_message(call(i), false)));
        let kept = trimmed(&single);
        assert_eq!(kept.len(), single.len());
        assert_eq!(kept[0].text, "only question");
    }

    #[test]
    fn calls_caught_in_flight_resolve_when_their_conversation_is_restored() {
        let in_flight = |name: &str| ChatMessage {
            role: Role::Tool,
            text: String::new(),
            summary: String::new(),
            call: Some(ToolCall {
                id: name.into(),
                name: name.into(),
                arguments: serde_json::json!({}),
            }),
            ok: None,
            pending: false,
            denied: false,
            images: Vec::new(),
        };
        let mut messages = vec![
            user_message("go", Vec::new()),
            in_flight("get_pod_logs"),
            in_flight("scale"),
        ];
        restore_pending(&mut messages);
        // Neither card may keep spinning: nothing will ever report on those calls again.
        assert_eq!(messages[1].ok, Some(false));
        assert_eq!(messages[1].text, "interrupted before it finished");
        assert_eq!(messages[2].ok, Some(false));
        assert!(
            messages[2].text.contains("may still have been applied"),
            "an approved write's outcome is unknown"
        );
        // A finished call keeps its result.
        let mut done = vec![tool_message(
            ToolCall {
                id: "d".into(),
                name: "get_pod_logs".into(),
                arguments: serde_json::json!({}),
            },
            false,
        )];
        done[0].text = "log line".into();
        restore_pending(&mut done);
        assert_eq!(done[0].ok, Some(true));
        assert_eq!(done[0].text, "log line");
    }

    #[test]
    fn deleting_a_session_whose_file_is_gone_still_unlists_it() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "phantom-cluster";
        let mut chat = ChatState {
            messages: vec![user_message("soon gone", Vec::new())],
            ..Default::default()
        };
        assert!(save_session(base.path(), cluster, &mut chat));
        std::fs::remove_file(session_path(base.path(), cluster, &chat.session)).unwrap();
        assert!(delete_session(base.path(), cluster, &chat.session));
        assert!(read_index(base.path(), cluster).is_empty());
    }

    #[test]
    fn split_blocks_lifts_pipe_tables_out_of_prose() {
        let text = "Node usage:\n\n| Node | CPU |\n| --- | ---: |\n| `a-1` | 743m |\n\nDone.";
        let blocks = split_blocks(text);
        assert_eq!(blocks.len(), 3, "prose, table, prose");
        assert!(matches!(&blocks[1], Block::Table(table) if table.header == vec!["Node", "CPU"]));
        let Block::Table(table) = &blocks[1] else { panic!() };
        assert_eq!(table.aligns, vec![Align::LEFT, Align::RIGHT]);
        assert_eq!(table.rows, vec![vec!["`a-1`", "743m"]]);
        // Prose without any table stays one block.
        assert_eq!(split_blocks("just text").len(), 1);
    }

    #[test]
    fn split_blocks_never_touches_tables_inside_a_fence() {
        let text = "```\n| A | B |\n| --- | --- |\n```\nafter";
        let blocks = split_blocks(text);
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Text(text) if text.contains("| --- |")));
    }

    #[test]
    fn split_rows_honor_escapes_and_framing_pipes() {
        assert_eq!(split_row("| a | b |"), vec!["a", "b"]);
        assert_eq!(split_row("a | b"), vec!["a", "b"]);
        assert_eq!(split_row("| a \\| b | c |"), vec!["a | b", "c"]);
        assert_eq!(split_row("| a |"), vec!["a"]);
    }

    #[test]
    fn a_delimiter_row_declares_alignments_and_plain_lines_fail() {
        assert_eq!(
            parse_aligns("| --- | :---: | ---: |"),
            Some(vec![Align::LEFT, Align::Center, Align::RIGHT])
        );
        assert_eq!(parse_aligns("--- | ---"), Some(vec![Align::LEFT, Align::LEFT]));
        assert_eq!(parse_aligns("| a | b |"), None, "words are not a delimiter row");
        assert_eq!(parse_aligns("| --- ||"), None, "an empty interior cell is not a column");
    }

    #[test]
    fn restored_pending_cards_keep_their_buttons_for_write_tools_only() {
        let write = tool_message(
            ToolCall {
                id: "w".into(),
                name: "scale".into(),
                arguments: serde_json::json!({}),
            },
            true,
        );
        let read = tool_message(
            ToolCall {
                id: "r".into(),
                name: "get_pod_logs".into(),
                arguments: serde_json::json!({}),
            },
            true,
        );
        let mut messages = vec![user_message("go", Vec::new()), write, read];
        restore_pending(&mut messages);
        // The write tool keeps waiting for approval; the read tool that never ran is resolved.
        assert!(messages[1].pending);
        assert!(!messages[2].pending);
        assert_eq!(messages[2].ok, Some(false));
    }

    #[test]
    fn stop_resolves_every_open_tool_card_and_ends_the_turn() {
        let pending_write = tool_message(
            ToolCall {
                id: "w".into(),
                name: "scale".into(),
                arguments: serde_json::json!({}),
            },
            true,
        );
        // A read tool still running: neither pending nor done yet.
        let running_read = ChatMessage {
            role: Role::Tool,
            text: String::new(),
            summary: String::new(),
            call: Some(ToolCall {
                id: "r".into(),
                name: "get_pod_logs".into(),
                arguments: serde_json::json!({}),
            }),
            ok: None,
            pending: false,
            denied: false,
            images: Vec::new(),
        };
        let mut chat = ChatState {
            messages: vec![
                user_message("go", Vec::new()),
                ChatMessage {
                    role: Role::Assistant,
                    text: String::new(),
                    summary: String::new(),
                    call: None,
                    ok: None,
                    pending: false,
                    denied: false,
                    images: Vec::new(),
                },
                pending_write,
                running_read,
            ],
            ..Default::default()
        };
        stop(&mut chat);
        // Every open tool card ended: the write that never ran and the read still running.
        for message in &chat.messages[2..4] {
            assert!(!message.pending);
            assert_eq!(message.ok, Some(false));
            assert_eq!(message.text, "The user stopped before this action ran.");
        }
        // The in-flight slots are empty and the transcript closes with the note, so the next
        // turn builds cleanly: its tool results still follow the turn carrying their calls.
        assert!(chat.step.is_none());
        assert!(chat.running.is_empty());
        assert!(chat.prechecks.is_empty());
        assert!(chat.choices.is_empty());
        assert!(!chat.want_turn);
        assert!(!chat.awaiting);
        assert_eq!(chat.iterations, 0);
        assert!(chat.error.is_none());
        assert!(chat.dirty);
        assert_eq!(chat.messages.last().unwrap().text, "Stopped.");
        let turns = build_turns(&chat.messages);
        assert!(
            matches!(turns.last(), Some(crate::ai::ChatTurn::Assistant { tool_calls, .. }) if tool_calls.is_empty())
        );
    }

    // --- Sessions ---

    #[test]
    fn a_session_round_trips_through_file_and_index() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "round-trip-cluster";
        let mut chat = ChatState {
            messages: vec![user_message("why is nginx crashing?", Vec::new())],
            ..Default::default()
        };
        assert!(save_session(base.path(), cluster, &mut chat));

        // The index lists it, newest first, with the first user message as its title.
        let index = read_index(base.path(), cluster);
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].id, chat.session);
        assert_eq!(index[0].title, "why is nginx crashing?");

        // A load binds to the saved session and its transcript.
        let loaded = ChatState::load_from(base.path(), cluster);
        assert_eq!(loaded.session, chat.session);
        assert_eq!(loaded.messages, chat.messages);
        assert!(!loaded.dirty);
    }

    #[test]
    fn a_legacy_single_file_migrates_into_the_new_layout() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "legacy-cluster";
        let legacy = legacy_path(base.path(), cluster);
        let body = serde_json::json!({"version": 1, "messages": [user_message("the old conversation", Vec::new())]});
        std::fs::create_dir_all(base.path()).unwrap();
        std::fs::write(&legacy, serde_json::to_vec_pretty(&body).unwrap()).unwrap();

        // The legacy file loads as the initial session, marked dirty so the next save migrates it.
        let mut chat = ChatState::load_from(base.path(), cluster);
        assert_eq!(chat.messages.len(), 1);
        assert!(chat.dirty);
        assert!(chat.legacy_migrate);

        // The first save writes the session into the new layout and deletes the legacy file.
        assert!(save_session(base.path(), cluster, &mut chat));
        assert!(!chat.legacy_migrate);
        assert!(!legacy.exists());
        let index = read_index(base.path(), cluster);
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].title, "the old conversation");
        let reloaded = ChatState::load_from(base.path(), cluster);
        assert_eq!(reloaded.messages, chat.messages);
    }

    #[test]
    fn new_session_and_load_session_swap_transcripts() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "switch-cluster";
        let mut chat = ChatState {
            messages: vec![user_message("first conversation", Vec::new())],
            ..Default::default()
        };
        assert!(save_session(base.path(), cluster, &mut chat));
        let first_id = chat.session.clone();
        let first_messages = chat.messages.clone();

        // A new session starts empty under a fresh id; the old one keeps its index entry.
        ChatState::new_session(cluster, &mut chat);
        assert_ne!(chat.session, first_id);
        assert!(chat.messages.is_empty());
        assert!(!chat.dirty);
        chat.messages = vec![user_message("second conversation", Vec::new())];
        assert!(save_session(base.path(), cluster, &mut chat));
        let index = read_index(base.path(), cluster);
        assert_eq!(index.len(), 2);
        assert_eq!(index[0].id, chat.session, "the newest session is listed first");

        // Loading the first session back restores its transcript and resets the loop's slots.
        load_session_from(base.path(), cluster, &mut chat, &first_id);
        assert_eq!(chat.session, first_id);
        assert_eq!(chat.messages, first_messages);
        assert!(chat.step.is_none());
        assert!(chat.running.is_empty());
        assert!(chat.prechecks.is_empty());
        assert!(chat.choices.is_empty());
        assert!(!chat.want_turn);
        assert!(!chat.awaiting);
        assert!(chat.error.is_none());
        assert!(!chat.dirty);
    }

    #[test]
    fn saving_past_the_session_cap_deletes_the_oldest_files() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "prune-cluster";
        for i in 0..(MAX_SESSIONS as u64 + 5) {
            // Deterministic ids and start times, oldest first.
            let mut chat = ChatState {
                session: format!("session-{i}"),
                session_started: 1_000_000_000_000 + i * 1_000,
                messages: vec![user_message(&format!("chat {i}"), Vec::new())],
                ..Default::default()
            };
            assert!(save_session(base.path(), cluster, &mut chat));
        }
        let index = read_index(base.path(), cluster);
        assert_eq!(index.len(), MAX_SESSIONS);
        assert_eq!(index[0].id, "session-54", "the newest session survives");
        assert_eq!(index.last().unwrap().id, "session-5", "the oldest five were pruned");
        for i in 0..5u64 {
            assert!(!session_path(base.path(), cluster, &format!("session-{i}")).exists());
        }
        assert!(session_path(base.path(), cluster, "session-54").exists());
    }

    #[test]
    fn empty_sessions_stay_out_of_the_index_until_they_hold_a_message() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "empty-cluster";
        let mut chat = ChatState::default();

        // A cleared conversation saves its empty file, but the index does not list it.
        chat.clear();
        assert!(save_session(base.path(), cluster, &mut chat));
        assert!(session_path(base.path(), cluster, &chat.session).exists());
        assert!(read_index(base.path(), cluster).is_empty());

        // The first message lists it.
        chat.messages = vec![user_message("now there is talk", Vec::new())];
        assert!(save_session(base.path(), cluster, &mut chat));
        let index = read_index(base.path(), cluster);
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].id, chat.session);

        // Clearing again drops it back out, without deleting the file.
        chat.clear();
        assert!(save_session(base.path(), cluster, &mut chat));
        assert!(read_index(base.path(), cluster).is_empty());
        assert!(session_path(base.path(), cluster, &chat.session).exists());
    }

    #[test]
    fn titles_come_from_the_first_user_message_and_are_capped() {
        let messages = vec![
            ChatMessage {
                role: Role::Assistant,
                text: "an answer nobody asked for".into(),
                summary: String::new(),
                call: None,
                ok: None,
                pending: false,
                denied: false,
                images: Vec::new(),
            },
            user_message("the actual question", Vec::new()),
        ];
        assert_eq!(session_title(&messages), "the actual question");
        let long: String = "x".repeat(TITLE_CAP + 10);
        let messages = vec![user_message(&long, Vec::new())];
        let title = session_title(&messages);
        assert_eq!(title.chars().count(), TITLE_CAP + 1);
        assert!(title.ends_with('…'));
        // A conversation without a user message yet falls back to the placeholder.
        assert_eq!(session_title(&[]), "New chat");
    }

    #[test]
    fn relative_time_stays_short() {
        let now = now_millis();
        assert_eq!(relative_time(now), "just now");
        assert_eq!(relative_time(now - 5 * 60_000), "5m ago");
        assert_eq!(relative_time(now - 2 * 3_600_000), "2h ago");
        assert_eq!(relative_time(now - 3 * 86_400_000), "3d ago");
        // Anything older than a week is a short date, and the calendar converter is sane.
        assert_eq!(
            relative_time(now - 8 * 86_400_000),
            short_date((now - 8 * 86_400_000) / 86_400_000)
        );
        assert_eq!(short_date(0), "1970-01-01");
        assert_eq!(short_date(19_723), "2024-01-01");
    }
}
