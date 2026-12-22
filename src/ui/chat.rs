//! The AI assistant page: a chat with the open cluster through the agent in [`crate::ai`].
//!
//! The agent loop is a UI-driven step machine: the transcript is the state, [`poll`] moves it
//! forward one task at a time, and write tools wait for the user's approval card in [`page`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use eframe::egui::{self, Align, Color32, Key, Layout, RichText, Stroke};
use egui_commonmark::CommonMarkCache;
use serde::{Deserialize, Serialize};

use crate::ai::agent::{AgentContext, Todo, TodoStatus, system_prompt};
use crate::ai::stream::{StreamEvent, StreamedTurn};
use crate::ai::tools::{Decision, ToolOptions};
use crate::ai::{AttachedImage, Provider, Risk, ToolCall, TurnOutput};
use crate::app::{Action, App, ClusterView, ConnState};
use crate::catalog::ClusterEntry;
use crate::k8s::conn::Connection;
use crate::k8s::kinds::{self, Page};
use crate::k8s::portforward::Target;
use crate::settings::{ChatMode, Settings};
use crate::task::{self, Task};
use crate::theme::Palette;
use crate::theme::Weight as _;

use super::{glyph, margin, margin_xy, radius, size, space};

/// How many tool rounds one request may take before the assistant gives up.
const MAX_ITERATIONS: usize = 20;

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
const MODEL_SELECT_WIDTH: f32 = 300.0;

/// Equal hit targets for the history, new-chat and clear actions in the Chat header.
const HEADER_ACTION_WIDTH: f32 = 56.0;

/// The width of the composer's popovers — the model menu and the context detail — shared so the
/// two panels read as one column, ZCode's shape for both.
const POPUP_WIDTH: f32 = 320.0;

/// A popover's content width: [`POPUP_WIDTH`] less the popup frame's margin on each side. The
/// frame's margin is `spacing.menu_margin`, which the theme sets to one [`space::S`].
const POPUP_CONTENT: f32 = POPUP_WIDTH - 2.0 * space::S;

/// One row's height in the composer's popovers, ZCode's menu rhythm.
const POPUP_ROW: f32 = 28.0;

/// The cap, in points, on the model list inside its popup: the catalog can run long, and the menu
/// scrolls like ZCode's instead of growing past the screen.
const POPUP_LIST_MAX: f32 = 320.0;

/// A row of the context detail's section list, in points.
const CONTEXT_ROW: f32 = 24.0;

/// The cap, in points, on one table column: content wider than this wraps inside the column, so
/// one long name cannot stretch an answer's table across the whole transcript.
const TABLE_COLUMN_MAX: f32 = 320.0;
/// Wider columns can wrap down to this width before the table needs horizontal scrolling.
const TABLE_COLUMN_MIN: f32 = 96.0;

/// The longest edge an attached image keeps; anything longer is downscaled before it is staged.
const MAX_EDGE: u32 = 2000;

/// The longest edge the display texture of an attached image keeps. The staged data the model
/// reads stays at its own [`MAX_EDGE`]; this only bounds the GPU-side copy, which no chat card
/// renders larger than.
const TEXTURE_MAX_EDGE: u32 = 1024;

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

/// One frame's scroll geometry, recorded by [`page`] for the scroll harness tests.
#[derive(Debug, Clone)]
pub struct ScrollProbe {
    /// The viewport's top edge within the content.
    pub view_top: f32,
    /// The content's full height.
    pub content_height: f32,
    /// The viewport's height.
    pub viewport_height: f32,
    /// Whether the transcript pinned itself to the bottom this frame.
    pub following: bool,
    /// Each message's start offset within the content, in render order.
    pub message_tops: Vec<f32>,
}

/// The scroll drift probe: one [`ScrollProbe`] per frame, read by the scroll harness tests. A
/// transcript that rests put agrees with itself frame over frame.
pub static SCROLL_PROBE: std::sync::Mutex<Vec<ScrollProbe>> = std::sync::Mutex::new(Vec::new());

/// Where the scroll probe spills its batches, for diagnosing a bounce on a real display from
/// that display's own frame geometry.
const SCROLL_LOG_PATH: &str = "/tmp/kaleido-scroll-probe.log";

static SCROLL_PROBE_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turns on [`SCROLL_PROBE`] for the scroll harness tests. Off by default: recording costs a lock
/// and an allocation every frame the transcript draws.
pub fn enable_scroll_probe() {
    SCROLL_PROBE_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the transcript spills its probe to [`SCROLL_LOG_PATH`]: only when Kaleido is started
/// with `KALEIDO_SCROLL_PROBE` set, to diagnose a bounce on a real display.
fn scroll_log_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("KALEIDO_SCROLL_PROBE").is_some())
}

fn scroll_probe_enabled() -> bool {
    SCROLL_PROBE_ENABLED.load(std::sync::atomic::Ordering::Relaxed) || scroll_log_enabled()
}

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
const TEXTURE_CACHE_MAX: usize = 16;

/// How many markdown layout caches the transcript keeps. The syntax and theme sets behind
/// [`CommonMarkCache`] are shared process-wide, so a cache is small — but its scroll and
/// link-hook state still adds up over a long session. The oldest goes when a new block first
/// renders, the same age-order rule the texture cache uses.
const MARKDOWN_CACHE_MAX: usize = 64;

/// The share of the context window's token budget past which the next turn is preceded by an
/// automatic compaction: the transcript is summarized so the request fits again.
const COMPACT_THRESHOLD: f32 = 0.85;

/// How many compaction attempts may fail in a row before the loop gives up and sends the
/// transcript in full; the char-based caps in [`compact_old_tool_results`] stay as the backstop.
const COMPACT_MAX_FAILURES: u32 = 3;

/// How many exchange groups of the live conversation survive a compaction beside the summary.
const COMPACT_KEEP_GROUPS: usize = 4;

/// Per-message caps for the plain-text dump the summarizer reads.
const DUMP_MESSAGE_CAP: usize = 4_000;
const DUMP_TOOL_CAP: usize = 800;

/// The whole dump's cap; the newest messages survive it, the oldest go.
const DUMP_TOTAL_CAP: usize = 60_000;

/// The cap, in points, on an expanded tool result's scroll area, so one huge result cannot
/// stretch the transcript.
const RESULT_BODY_MAX: f32 = 240.0;

/// The cap, in characters, on the argument preview an approval card shows.
const ARGS_PREVIEW_CAP: usize = 600;

/// The chat's reading scale, after ZCode's `text-ui-*` tokens: the base is the message body,
/// the caption is supporting copy one step down, `SM` is secondary and `XS` is badge-scale
/// metadata. Chat is a reading surface, so it runs a step larger than the surrounding chrome.
const TEXT_BASE: f32 = 14.0;
const TEXT_CAPTION: f32 = 13.0;
const TEXT_SM: f32 = 12.0;
const TEXT_XS: f32 = 10.5;
/// Code, paths and command text: one point under the body, as ZCode's inline code is.
const TEXT_MONO: f32 = 12.5;
/// Markdown headings: h1 and h2 step up from the body; h3–h6 share the body size, as ZCode's
/// reading hierarchy does. The viewer derives h2–h6 from the Heading and Body sizes.
const HEADING_1: f32 = 18.0;

/// The reading line height, as a multiple of the font size. ZCode runs message prose at 1.75; the
/// app's interface chrome stays at the font's own tight row height, so this is set only inside the
/// chat's markdown theme.
const LINE_HEIGHT_RATIO: f32 = 1.6;

/// The width the user bubble may reach, as a share of the transcript's content width. ZCode caps
/// the bubble at `max-w-xl` (576).
const USER_BUBBLE_MAX: f32 = 560.0;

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
    /// The model's private reasoning for this reply, when the provider streamed one.
    #[serde(default)]
    pub reasoning: Option<String>,
    /// Token usage the provider reported for this reply, for the footer line under it.
    #[serde(default)]
    pub usage: Option<TurnUsage>,
}

/// Token usage of one assistant reply, as the provider reported it — the wire-neutral pair the
/// transcript's usage footer shows. A serde shape of its own (rather than
/// [`crate::ai::stream::Usage`], which is not `serde`) because it is persisted with the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnUsage {
    #[serde(default)]
    pub input_tokens: u32,
    #[serde(default)]
    pub output_tokens: u32,
    /// Prompt tokens served from the provider's cache, when it reports them — the context
    /// ring's popup turns this into a cache-hit rate. Serde-defaulted: providers that report
    /// no cache simply carry zero.
    #[serde(default)]
    pub cache_read_tokens: u32,
}

/// An estimated per-section account of what the last request carried, for the context ring's
/// popup. Providers report only a total, so each section is measured as characters over four —
/// close enough to rank the sections, never sold as exact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBreakdown {
    pub system_tokens: u32,
    pub tools_tokens: u32,
    pub messages_tokens: u32,
}

/// The scope of an approval click on a write tool's card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Run this one call.
    Once,
    /// Run it, and stop asking for this tool for the rest of the session.
    Session,
    /// Run it, and remember the tool as allowed for every future session too.
    Always,
    /// Refuse the call.
    Deny,
}

/// What the turn in flight has streamed so far, rebuilt from the events drained this frame. The
/// page renders it live while the task slot holds the turn's authoritative result.
pub struct StreamingScratch {
    pub text: String,
    pub reasoning: String,
    /// Tool calls whose arguments are still arriving; committed calls become transcript
    /// messages when the turn resolves.
    pub tools: Vec<PartialToolCall>,
    /// Markdown layout cache for the in-flight preview, scratch on purpose: the preview's text
    /// changes every frame, so caching it in the persistent `caches` map would add one entry
    /// per frame with zero reuse — committed messages keep using `caches`.
    pub cache: CommonMarkCache,
    /// When the turn started, for the elapsed timer in the working slot.
    pub started: Instant,
}

/// One streamed tool call whose arguments are still being assembled.
pub struct PartialToolCall {
    pub id: String,
    pub name: String,
    pub args: String,
    /// The provider said this call's arguments are complete; the committed call still has to
    /// arrive with the turn's result.
    pub done: bool,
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
    /// The task plan the model maintained in the session; absent in older files, which load
    /// with no plan — a serde default keeps them readable instead of forcing a version bump.
    #[serde(default)]
    todos: Vec<Todo>,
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
    /// The composer's text. A [`ThaiBuffer`], so a Thai `ำ` is one character to delete and the
    /// caret lands where the user is typing (see [`crate::thai`]).
    pub input: crate::thai::ThaiBuffer,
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
    /// Approval clicks the page's cards queued, each with the scope the user chose; [`poll`]
    /// dispatches them.
    pub choices: Vec<(Choice, ToolCall)>,
    /// The LLM turn in flight, non-streaming fallback.
    pub step: Option<Task<TurnOutput>>,
    /// The LLM turn in flight, streaming: the result slot resolves once with the assembled
    /// turn, while the live pieces land in [`ChatState::streaming`].
    pub step_stream: Option<Task<StreamedTurn>>,
    /// Events of the streaming turn, drained non-blockingly each frame. Dropping it ends the
    /// turn with an error, which is exactly how [`ChatState::clear`] aborts one.
    pub stream_events: Option<std::sync::mpsc::Receiver<StreamEvent>>,
    /// The streaming turn's cooperative cancel flag; the Stop button sets it and the driver
    /// checks it between lines.
    pub stream_cancel: Option<Arc<AtomicBool>>,
    /// The streaming turn's live text, reasoning and partial calls, built from the drained
    /// events; cleared when the turn commits.
    pub streaming: Option<StreamingScratch>,
    /// Set by [`stop`] on a streamed turn, so its commit resolves everything as stopped even if
    /// the driver finished the stream before the cancel flag was read.
    pub stopped: bool,
    /// The last assistant reply's token usage.
    pub turn_usage: Option<TurnUsage>,
    /// The last request's per-section estimate, computed when the turn was sent.
    pub context_breakdown: Option<ContextBreakdown>,
    /// Input tokens of the last completed turn — the best estimate of the next request's size,
    /// and what auto-compaction is measured against.
    pub last_context_tokens: u32,
    /// The task plan the model maintains through `todo_write`, shown as a checklist card and
    /// persisted with the session.
    pub todos: Vec<Todo>,
    /// `explore` dispatches in flight, each with its round counter for the card's status line.
    pub exploring: Vec<(ToolCall, Arc<AtomicUsize>, Task<ToolOutcome>)>,
    /// The transcript summarizer in flight; the loop waits on it like on any tool.
    pub compact: Option<Task<String>>,
    /// Compaction attempts failed in a row; after [`COMPACT_MAX_FAILURES`] the loop sends the
    /// transcript in full and leaves the char-based caps as the only guard.
    pub compact_failures: u32,
    /// A manual compaction was asked from the history popup; the idle gate in [`poll_view`]
    /// picks it up.
    pub want_compact: bool,
    /// Whether each tool row and reasoning block is expanded, keyed by call id; memory only, so
    /// a reloaded transcript starts collapsed.
    pub expanded: HashMap<String, bool>,
    /// When the current turn started, for the working slot's elapsed timer on the non-streaming
    /// path; the streaming path keeps its own start in [`StreamingScratch::started`].
    pub turn_started: Option<Instant>,
    /// Tool executions in flight.
    pub running: Vec<(ToolCall, Task<ToolOutcome>)>,
    /// RBAC prechecks of write tools in flight, each with whether the call auto-runs when the
    /// check passes (the mode or a session grant approved it) or waits for the user's buttons.
    pub prechecks: Vec<(ToolCall, Task<serde_json::Value>, bool)>,
    /// Tools approved for the rest of this session; never persisted — a session's grants die
    /// with the session, unlike the always-allowed list in the settings.
    pub session_allow: HashSet<String>,
    /// Whether the transcript pins itself to its content's bottom. Wheeling up detaches it so
    /// the user can read history in peace; scrolling back to the bottom re-attaches it, and
    /// while attached every frame pins the view to the content's bottom, streaming growth
    /// included.
    pub follow: bool,
    /// A downward wheel armed the bottom re-attach; it lands when the view reaches the clamped
    /// bottom. Never persisted.
    pub wheel_down_pending: bool,
    /// Call ids whose RBAC precheck has completed, memory only. A card approved after a live
    /// precheck carries its id here, while a restored card's id is absent — how
    /// [`dispatch_choices`] tells the two apart and re-runs the check fail-closed before a
    /// restored approval executes.
    pub prechecked: HashSet<String>,
    /// Tool rounds spent on the current request.
    pub iterations: usize,
    /// Set when the step budget ran out: the next turn gets no tools and must summarize.
    pub wrap_up: bool,
    /// A batch of tool calls is resolving; when all are done, the assistant takes its next turn.
    pub awaiting: bool,
    pub error: Option<String>,
    /// Markdown layout per assistant message, keyed by a hash of the message's text.
    pub caches: HashMap<u64, CommonMarkCache>,
    /// The keys of [`ChatState::caches`], oldest first; the cap bounds the map like the texture
    /// cache above it.
    pub cache_order: VecDeque<u64>,
    /// The object "Ask AI about this object" pointed this conversation at, with the snapshot taken
    /// at that moment. It rides in the system prompt of every turn until the user drops the chip
    /// over the composer, so follow-up questions stay about the same object.
    pub focus: Option<crate::ai::brief::Focus>,
    /// The composer must take the focus on its next draw. Set when the page is opened from outside
    /// (the drawer's "Ask AI"), where the field does not exist yet in that frame.
    pub focus_input: bool,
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
            input: crate::thai::ThaiBuffer::default(),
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
            step_stream: None,
            stream_events: None,
            stream_cancel: None,
            streaming: None,
            stopped: false,
            turn_usage: None,
            context_breakdown: None,
            last_context_tokens: 0,
            todos: Vec::new(),
            exploring: Vec::new(),
            compact: None,
            compact_failures: 0,
            want_compact: false,
            expanded: HashMap::new(),
            turn_started: None,
            running: Vec::new(),
            prechecks: Vec::new(),
            session_allow: HashSet::new(),
            follow: false,
            wheel_down_pending: false,
            prechecked: HashSet::new(),
            iterations: 0,
            wrap_up: false,
            awaiting: false,
            error: None,
            caches: HashMap::new(),
            cache_order: VecDeque::new(),
            focus: None,
            focus_input: false,
        }
    }
}

impl ChatState {
    /// Forgets the conversation. Marks the state dirty and forces a save, so [`poll`] writes the
    /// emptied conversation over the saved file at once.
    pub fn clear(&mut self) {
        self.messages.clear();
        self.caches.clear();
        self.cache_order.clear();
        self.input.clear();
        self.attachments.clear();
        self.textures.clear();
        self.texture_order.clear();
        self.want_turn = false;
        self.choices.clear();
        self.step = None;
        // A streaming turn aborts by the channel closing: the sender fails its next send and
        // the driver ends the turn with an error into a slot nobody reads.
        self.step_stream = None;
        self.stream_events = None;
        self.stream_cancel = None;
        self.streaming = None;
        self.stopped = false;
        self.turn_usage = None;
        self.context_breakdown = None;
        self.last_context_tokens = 0;
        self.todos.clear();
        self.exploring.clear();
        self.compact = None;
        self.compact_failures = 0;
        self.want_compact = false;
        self.expanded.clear();
        self.turn_started = None;
        self.running.clear();
        self.prechecks.clear();
        self.session_allow.clear();
        self.prechecked.clear();
        self.follow = false;
        self.wheel_down_pending = false;
        self.iterations = 0;
        self.awaiting = false;
        self.error = None;
        self.focus = None;
        self.focus_input = false;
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
            && let Some((started, messages, todos)) = load_session_messages(base, cluster_id, &entry.id)
        {
            return Self {
                session: entry.id,
                session_started: started,
                messages,
                todos,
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
/// Approve and Reject buttons — its RBAC precheck is gone, and an approval on such a card is
/// re-gated in [`dispatch_choices`], which re-runs the permission decision against the current
/// mode and the RBAC check itself, so an approval made under one mode cannot execute under
/// another. Every other call without an outcome was in flight when its conversation was put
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
fn load_session_messages(base: &Path, cluster_id: &str, id: &str) -> Option<(u64, Vec<ChatMessage>, Vec<Todo>)> {
    let bytes = std::fs::read(session_path(base, cluster_id, id)).ok()?;
    let saved = serde_json::from_slice::<SavedSession>(&bytes).ok()?;
    let mut messages = trimmed(&saved.messages).to_vec();
    restore_pending(&mut messages);
    Some((saved.started, messages, saved.todos))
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
        "todos": chat.todos,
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
    let (started, messages, todos) = load_session_messages(base, cluster_id, id).unwrap_or_else(|| {
        tracing::warn!("a chat session was unreadable; loading it empty");
        (now_millis(), Vec::new(), Vec::new())
    });
    chat.caches.clear();
    chat.cache_order.clear();
    chat.textures.clear();
    chat.texture_order.clear();
    chat.input.clear();
    chat.attachments.clear();
    chat.pick = None;
    chat.want_turn = false;
    chat.choices.clear();
    chat.step = None;
    chat.step_stream = None;
    chat.stream_events = None;
    chat.stream_cancel = None;
    chat.streaming = None;
    chat.stopped = false;
    chat.turn_usage = None;
    chat.last_context_tokens = 0;
    chat.exploring.clear();
    chat.compact = None;
    chat.compact_failures = 0;
    chat.want_compact = false;
    chat.expanded.clear();
    chat.turn_started = None;
    chat.running.clear();
    chat.prechecks.clear();
    // A session's approval grants belong to that session; the loaded one starts clean.
    chat.session_allow.clear();
    chat.follow = false;
    chat.wheel_down_pending = false;
    chat.iterations = 0;
    chat.awaiting = false;
    chat.error = None;
    chat.focus = None;
    chat.focus_input = false;
    chat.session = id.to_string();
    chat.session_started = started;
    chat.messages = messages;
    chat.todos = todos;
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
    connections: Vec<crate::ai::Connection>,
    reveal_secrets: bool,
    /// The connected clusters' labels, in label order.
    clusters: Vec<String>,
    /// Whether the assistant streams its answers as they are generated.
    streaming: bool,
    /// The permission mode the write tools are decided under.
    mode: ChatMode,
}

/// Called once a frame from [`App::poll_background`]: takes finished tasks and keeps every
/// cluster's agent loop going while it has work — also for a cluster whose page is elsewhere.
/// Conversations that changed since their last save are written to disk here.
pub fn poll(app: &mut App, ctx: &egui::Context) {
    let read_only = app.settings.read_only;
    let inputs = Inputs {
        connections: app.settings.ai_attempts(),
        reveal_secrets: app.settings.ai_reveal_secrets,
        clusters: connected(app).into_iter().map(|(_, label)| label).collect(),
        streaming: app.settings.ai_streaming,
        mode: app.settings.chat_mode,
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

/// Drives one cluster's conversation: dispatches queued approvals, drains the streaming turn's
/// events, takes finished tasks and keeps the agent loop going while it has work.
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

    // The streaming turn's events, drained without blocking into the scratch the page renders.
    // The busy repaint keeps frames at 60 ms, so deltas land within one frame of arriving. The
    // receiver is taken out while draining, since folding the events touches the chat state.
    if chat.stream_events.is_some() {
        let receiver = chat.stream_events.take().expect("checked above");
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
        }
        for event in events {
            apply_stream_event(chat, event);
        }
        chat.stream_events = Some(receiver);
    }

    // The approval buttons the page queued.
    dispatch_choices(chat, ctx, scene.conn.clone(), inputs, settings);

    // The conversation's LLM turn, streaming: the slot resolves once with the assembled turn,
    // which commits the whole reply to the transcript.
    if let Some(result) = task::poll(&mut chat.step_stream) {
        match result {
            Ok(turn) => commit_streamed(chat, ctx, &scene, inputs, settings, turn),
            Err(error) => {
                // Keep the partial reply when the provider has already started streaming.
                if let Some(scratch) = chat.streaming.take()
                    && !scratch.text.trim().is_empty()
                {
                    chat.messages.push(assistant_message(scratch.text, None, None));
                    chat.dirty = true;
                }
                chat.error = Some(format!("AI request failed: {error:#}"));
                // A failed turn made no progress, so the round counter resets like the Ok
                // paths do; without this a retry after failures would inherit the dead turn's
                // count and trip the iteration cap early.
                chat.iterations = 0;
            }
        }
        chat.stream_events = None;
        chat.stream_cancel = None;
        chat.streaming = None;
        chat.stopped = false;
        chat.turn_started = None;
    }

    // The conversation's LLM turn, non-streaming fallback.
    if let Some(result) = task::poll(&mut chat.step) {
        match result {
            Ok(TurnOutput::Text(text)) => {
                chat.messages.push(assistant_message(text, None, None));
                chat.iterations = 0;
                chat.error = None;
                chat.dirty = true;
            }
            Ok(TurnOutput::ToolCalls { text, calls }) => {
                // The prose the model wrote alongside its calls stays in the transcript.
                if !text.trim().is_empty() {
                    chat.messages.push(assistant_message(text, None, None));
                }
                for call in calls {
                    dispatch_call(chat, ctx, &scene, inputs, settings, call);
                }
                chat.iterations += 1;
                chat.awaiting = true;
                chat.dirty = true;
            }
            Err(error) => chat.error = Some(format!("AI request failed: {error:#}")),
        }
        chat.turn_started = None;
    }

    // RBAC prechecks of write tools. A pass either keeps the message waiting for the user's
    // buttons or — when the mode or a session grant already approved it — runs the tool at once;
    // a denial resolves the card, so the assistant can explain and move on.
    let mut checked = Vec::new();
    chat.prechecks
        .retain_mut(|(call, precheck, auto)| match precheck.take() {
            Some(result) => {
                checked.push((call.clone(), result, *auto));
                false
            }
            None => true,
        });
    for (call, result, auto) in checked {
        let (allowed, failed, body) = match result {
            Ok(value) => {
                let body = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
                (value["allowed"].as_bool().unwrap_or(false), false, body)
            }
            Err(error) => (false, true, format!("{error:#}")),
        };
        if allowed {
            // Recorded so an approval click on this card is known to be a live one; a restored
            // card's id is absent here, which is what sends it back through the check in
            // [`dispatch_choices`] before its approval executes.
            chat.prechecked.insert(call.id.clone());
            if auto {
                // The mode or a session grant already approved this write; the RBAC check was the
                // only gate left and it just passed, so the tool runs without asking.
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

    // Explorer dispatches: the findings report lands like any tool result; the card's status
    // line reads the round counter while it runs.
    let mut explored = Vec::new();
    chat.exploring.retain_mut(|(call, _, running)| match running.take() {
        Some(result) => {
            explored.push((call.clone(), result));
            false
        }
        None => true,
    });
    for (call, result) in explored {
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

    // The transcript summarizer: on success the conversation restarts from the summary; on
    // failure the count ticks up and the next turn goes out in full instead.
    if let Some(result) = task::poll(&mut chat.compact) {
        match result {
            Ok(summary) => apply_compaction(chat, &summary),
            Err(error) => {
                chat.compact_failures += 1;
                chat.error = Some(format!("Context compaction failed: {error:#}"));
            }
        }
    }

    // Every call of the batch has ended: the assistant reads the results and takes its next turn,
    // unless the request has been going around too long or the context needs a summary first.
    let settled = chat.awaiting
        && chat.step.is_none()
        && chat.step_stream.is_none()
        && chat.compact.is_none()
        && chat.prechecks.is_empty()
        && chat.running.is_empty()
        && chat.exploring.is_empty()
        && !chat.messages.iter().any(|msg| msg.pending);
    if settled {
        if chat.iterations >= MAX_ITERATIONS {
            // Out of steps: one last turn without tools, so the findings so far are reported
            // instead of being dropped.
            chat.iterations = 0;
            chat.wrap_up = true;
            begin_turn(chat, ctx, scene.clone(), inputs);
        } else if should_auto_compact(chat, settings) {
            start_compaction(chat, ctx, inputs);
        } else {
            begin_turn(chat, ctx, scene.clone(), inputs);
        }
    }

    // A compaction asked from the history popup runs on the same idle gate.
    if chat.want_compact && !busy(chat) && !chat.messages.is_empty() {
        chat.want_compact = false;
        start_compaction(chat, ctx, inputs);
    }

    // A question sent from the page: the turn starts once the loop is idle. A transcript over
    // the compaction threshold is summarized first — want_turn survives, so the question goes
    // out when the summary is in.
    if chat.want_turn && !busy(chat) {
        if should_auto_compact(chat, settings) {
            start_compaction(chat, ctx, inputs);
        } else {
            chat.want_turn = false;
            begin_turn(chat, ctx, scene, inputs);
        }
    }
}

/// Whether a task of the agent loop is in flight.
fn busy(chat: &ChatState) -> bool {
    chat.step.is_some()
        || chat.step_stream.is_some()
        || chat.compact.is_some()
        || !chat.running.is_empty()
        || !chat.prechecks.is_empty()
        || !chat.exploring.is_empty()
}

/// Aborts the turn in flight, from the Stop button on the composer. Every tool card the turn
/// started resolves as not run, the in-flight slots empty and a short note lands in the
/// transcript, so the user can ask again at once.
fn stop(chat: &mut ChatState) {
    // Tasks already spawned into `step`, `running`, `prechecks` and `exploring` are dropped, not
    // cancelled: they finish into slots nobody reads, and their results never reach the
    // transcript. A call that is executing therefore still completes in the cluster, so its card
    // must not claim it never ran — an approved write may well have been applied.
    let mut executing: Vec<String> = chat.running.iter().map(|(call, _)| call.id.clone()).collect();
    executing.extend(chat.exploring.iter().map(|(call, _, _)| call.id.clone()));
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
    chat.running.clear();
    chat.prechecks.clear();
    chat.exploring.clear();
    chat.choices.clear();
    chat.want_turn = false;
    // A manual compaction asked but not yet started dies with the turn too, or the idle gate
    // would start one right after the stop the user just made.
    chat.want_compact = false;
    chat.awaiting = false;
    chat.iterations = 0;
    chat.error = None;
    // A compaction can be stopped like anything else: its task is dropped and the transcript
    // stays as it was.
    chat.compact = None;
    if chat.step_stream.is_some() {
        // A streamed turn is cancelled cooperatively: the flag ends the driver's read loop at
        // the next line and the partial turn commits below over the next frames, keeping what
        // is already on screen. Dropping the receiver instead would throw it away — and the
        // commit resolves the trailing note's place, so only one note goes in, once.
        if chat.stopped {
            return;
        }
        chat.stopped = true;
        if let Some(cancel) = &chat.stream_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        chat.messages.push(assistant_message("Stopped.".into(), None, None));
        chat.dirty = true;
        return;
    }
    chat.step = None;
    chat.messages.push(assistant_message("Stopped.".into(), None, None));
    chat.dirty = true;
}

/// Runs the approval buttons the page queued. A denial ends the call; a "this session" or
/// "always" choice also grants the tool for the rest of the session, on top of the persistent
/// grant the always choice lands in the settings. An approval runs the tool, unless its RBAC
/// precheck is still in flight, in which case the choice waits for the next frame. An approval
/// on a restored card is re-gated first: the permission decision runs again against the current
/// mode (a Plan load resolves the card denied), and because the restored card's RBAC precheck
/// never ran, the check is spawned now — fail-closed — before anything executes.
fn dispatch_choices(
    chat: &mut ChatState,
    ctx: &egui::Context,
    conn: Option<Arc<Connection>>,
    inputs: &Inputs,
    settings: &Settings,
) {
    let choices = std::mem::take(&mut chat.choices);
    if choices.is_empty() {
        return;
    }
    chat.dirty = true;
    for (choice, call) in choices {
        if choice == Choice::Deny {
            resolve_call(&mut chat.messages, &call.id, |msg| {
                msg.pending = false;
                msg.ok = Some(false);
                msg.text = "The user declined this action.".into();
            });
            continue;
        }
        // A session grant covers the whole conversation from here on, whatever happens to this
        // one call's precheck below; the RBAC precheck still gates the run itself.
        if matches!(choice, Choice::Session | Choice::Always) {
            chat.session_allow.insert(call.name.clone());
        }
        // The page shows no buttons while the precheck runs, but a click that raced it must not
        // run the tool before the check has answered: hold the choice and try again next frame.
        if chat.prechecks.iter().any(|(waiting, _, _)| waiting.id == call.id) {
            chat.choices.push((choice, call));
            continue;
        }
        // A restored card was approved under whatever mode was live when its conversation was
        // saved, so both gates re-apply before anything executes; a live card skips this, its
        // precheck passed moments ago under the mode that is still current.
        if let Some(def) = crate::ai::tools::tool(&call.name).filter(|def| def.write) {
            let always_allow: HashSet<String> = settings.ai_allow_always.iter().cloned().collect();
            if crate::ai::tools::decide(inputs.mode, &def, &chat.session_allow, &always_allow) == Decision::Deny {
                // The same refusal a fresh call gets in this mode, so the model proposes
                // instead of retrying something the mode will never allow.
                resolve_call(&mut chat.messages, &call.id, |msg| {
                    msg.pending = false;
                    msg.ok = Some(false);
                    msg.text = plan_deny_message();
                });
                continue;
            }
            if !chat.prechecked.contains(&call.id) {
                // The precheck died with the previous app run, so it runs now with auto set: a
                // pass executes the tool, a deny or failure resolves the card without a run.
                match conn.clone() {
                    Some(conn) => {
                        let name = call.name.clone();
                        let arguments = call.arguments.clone();
                        let precheck =
                            Task::spawn(
                                ctx,
                                async move { crate::ai::tools::check(&conn, &name, &arguments).await },
                            );
                        chat.prechecks.push((call, precheck, true));
                    }
                    None => {
                        resolve_call(&mut chat.messages, &call.id, |msg| {
                            msg.pending = false;
                            msg.ok = Some(false);
                            msg.text = "the cluster disconnected".into();
                        });
                    }
                }
                continue;
            }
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
    if inputs.connections.is_empty() {
        chat.error = Some("Add an AI connection and API key in Preferences > AI.".into());
        return false;
    }

    let mut kinds: Vec<String> = conn
        .resources()
        .values()
        .map(|info| info.resource.kind.clone())
        .collect();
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
    let mut system = system_prompt(&AgentContext {
        cluster: scene.cluster,
        server_version: conn.server_version.clone(),
        page: scene.page,
        selection: scene.selection,
        namespaces,
        kinds,
        connected: inputs.clusters.join(", "),
        focus: chat.focus.as_ref().map(|focus| focus.brief.clone()),
    });
    // The mode rides along every turn: the model must know what it may do before it picks tools,
    // so a Plan-mode answer proposes instead of calling write tools it would be refused anyway.
    system.push_str("\n\nPermission mode\n- ");
    system.push_str(match inputs.mode {
        ChatMode::Plan => "Plan: you cannot modify the cluster; propose changes instead of calling write tools.",
        ChatMode::Build => {
            "Build: write tools are shown to the user for approval before they run; say exactly what will change and why."
        }
        ChatMode::Yolo => {
            "Yolo: write tools run automatically after the cluster's RBAC check; only call them when the user asked for the change."
        }
    });
    // The plan stands where the model last left it; without this it would re-derive or forget it
    // across turns, since the checklist lives outside the transcript.
    let plan = crate::ai::agent::todo_context(&chat.todos);
    if !plan.is_empty() {
        system.push_str("\n\nCurrent plan\n");
        system.push_str(&plan);
        system.push_str(
            "\nKeep the plan current with todo_write as you work: mark items completed and add new ones as the request grows.",
        );
    }

    let wrap_up = std::mem::take(&mut chat.wrap_up);
    if wrap_up {
        system.push_str(
            "\n\nStep budget\n- The step budget for this request is used up. Call no tools. Report what you found so far with the evidence, what you could not determine, and which checks to run next.",
        );
    }
    let turns = build_turns(&chat.messages);
    let tools = if wrap_up {
        Vec::new()
    } else {
        crate::ai::tools::registry()
    };
    // The context ring's popup: an honest estimate (characters over four) of what the request
    // carried per section, since providers report only the total. Computed while the parts are
    // at hand; the real total arrives with the turn's usage.
    let tools_chars: usize = tools
        .iter()
        .map(|def| {
            def.description.len()
                + serde_json::to_string(&def.parameters)
                    .map(|text| text.len())
                    .unwrap_or(0)
        })
        .sum();
    let messages_chars: usize = turns
        .iter()
        .map(|turn| match turn {
            crate::ai::ChatTurn::User { text, .. } => text.len(),
            crate::ai::ChatTurn::Assistant { text, tool_calls } => {
                text.len()
                    + tool_calls
                        .iter()
                        .map(|call| call.arguments.to_string().len())
                        .sum::<usize>()
            }
            crate::ai::ChatTurn::ToolResult { body, .. } => body.len(),
        })
        .sum();
    chat.context_breakdown = Some(ContextBreakdown {
        system_tokens: (system.len() as f32 / 4.0).ceil() as u32,
        tools_tokens: (tools_chars as f32 / 4.0).ceil() as u32,
        messages_tokens: (messages_chars as f32 / 4.0).ceil() as u32,
    });
    let connections = inputs.connections.clone();
    chat.turn_started = Some(Instant::now());
    if inputs.streaming {
        // The sender moves into the task; the receiver stays here and is drained every frame.
        // Dropping the receiver ends the turn with an error, which is the abort path.
        let (sender, receiver) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        chat.stream_events = Some(receiver);
        chat.stream_cancel = Some(cancel.clone());
        chat.streaming = Some(StreamingScratch {
            text: String::new(),
            reasoning: String::new(),
            tools: Vec::new(),
            cache: CommonMarkCache::default(),
            started: Instant::now(),
        });
        chat.step_stream = Some(Task::spawn(ctx, async move {
            crate::ai::stream::agent_turn_stream(connections, system, turns, tools, sender, cancel).await
        }));
    } else {
        chat.step = Some(Task::spawn(ctx, async move {
            crate::ai::with_failover(connections, |connection, key| {
                let model = connection.chat_model().to_owned();
                crate::ai::agent_turn(
                    connection.provider,
                    connection.endpoint,
                    model,
                    key,
                    system.clone(),
                    &turns,
                    &tools,
                )
            })
            .await
        }));
    }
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
        Page::IstioDashboard => "Istio dashboard".into(),
        Page::IstioUpgrade => "Istio upgrade".into(),
        Page::Chat => "AI assistant chat".into(),
        Page::LoadTest => "Load test".into(),
        Page::SecurityAdvisor => "Security advisor".into(),
        Page::SecurityCis => "CIS benchmarks".into(),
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
                    // The composer holds the text the way HarfBuzz shapes it, so the caret lands
                    // right; the model reads it as the user typed it (see `crate::thai`).
                    text: crate::thai::compose(&message.text),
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

/// An assistant message with no call attached, the transcript's answer shape.
fn assistant_message(text: String, reasoning: Option<String>, usage: Option<TurnUsage>) -> ChatMessage {
    ChatMessage {
        role: Role::Assistant,
        text,
        summary: String::new(),
        call: None,
        ok: None,
        pending: false,
        denied: false,
        images: Vec::new(),
        reasoning,
        usage,
    }
}

/// Folds one streamed event into the scratch the page renders. Committed calls, the finish
/// metadata and provider errors are ignored here: they all arrive authoritative with the turn's
/// result, and the Err return is the only place an error is shown (see [`poll_view`]).
fn apply_stream_event(chat: &mut ChatState, event: StreamEvent) {
    let Some(scratch) = &mut chat.streaming else {
        return;
    };
    match event {
        StreamEvent::TextDelta { delta } => scratch.text.push_str(&delta),
        StreamEvent::ReasoningDelta { delta } => scratch.reasoning.push_str(&delta),
        StreamEvent::ToolInputStart { id, name } => {
            // A provider that repeats the start for one id would fork the partial call, with
            // later deltas feeding the first twin while the card renders the second; one entry
            // per id keeps the preview honest.
            if scratch.tools.iter().any(|call| call.id == id) {
                return;
            }
            scratch.tools.push(PartialToolCall {
                id,
                name,
                args: String::new(),
                done: false,
            });
        }
        StreamEvent::ToolInputDelta { id, delta } => {
            if let Some(call) = scratch.tools.iter_mut().find(|call| call.id == id) {
                call.args.push_str(&delta);
            }
        }
        StreamEvent::ToolInputEnd { id } => {
            if let Some(call) = scratch.tools.iter_mut().find(|call| call.id == id) {
                call.done = true;
            }
        }
        StreamEvent::ToolCall(_) | StreamEvent::Finish { .. } | StreamEvent::Error(_) => {}
    }
}

/// Commits a finished streamed turn to the transcript: the answer with its reasoning and usage,
/// then each committed call dispatched like the non-streaming path's. A stopped turn keeps its
/// partial text but starts nothing new — the user stopped waiting, and nothing runs after a stop.
fn commit_streamed(
    chat: &mut ChatState,
    ctx: &egui::Context,
    scene: &Scene,
    inputs: &Inputs,
    settings: &Settings,
    turn: StreamedTurn,
) {
    if turn.cancelled || chat.stopped {
        // The Stop button's note is already the transcript's last line; lift it so the partial
        // answer and its calls land before it, then put it back at the end.
        let note = chat
            .messages
            .last()
            .is_some_and(|message| message.role == Role::Assistant && message.text == "Stopped.");
        if note {
            chat.messages.pop();
        }
        if !turn.text.trim().is_empty() || !turn.reasoning.trim().is_empty() {
            chat.messages.push(assistant_message(
                turn.text,
                (!turn.reasoning.trim().is_empty()).then_some(turn.reasoning),
                None,
            ));
        }
        for mut call in turn.calls {
            make_call_id_unique(chat, &mut call);
            chat.messages.push(ChatMessage {
                role: Role::Tool,
                // The user stopped waiting: the committed call never started, and the honest
                // wording matches what [`stop`] put on the cards that were open at the time.
                text: "The user stopped before this action ran.".into(),
                summary: crate::ai::tools::approval_summary(&call.name, &call.arguments),
                call: Some(call.clone()),
                ok: Some(false),
                pending: false,
                denied: false,
                images: Vec::new(),
                reasoning: None,
                usage: None,
            });
        }
        if note {
            chat.messages.push(assistant_message("Stopped.".into(), None, None));
        }
        chat.dirty = true;
        chat.iterations = 0;
        chat.awaiting = false;
        return;
    }

    // The usage rides the turn: the footer reads it from the message, the meter and the
    // compaction trigger from the state.
    let StreamedTurn {
        text,
        reasoning,
        calls,
        usage: usage_raw,
        ..
    } = turn;
    let usage = usage_raw.map(|usage| TurnUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
    });
    if let Some(usage) = &usage {
        chat.turn_usage = Some(*usage);
        chat.last_context_tokens = usage.input_tokens;
    }
    if !text.trim().is_empty() || !reasoning.trim().is_empty() {
        chat.messages.push(assistant_message(
            text,
            (!reasoning.trim().is_empty()).then_some(reasoning),
            usage,
        ));
        chat.dirty = true;
    }
    let call_count = calls.len();
    for call in calls {
        dispatch_call(chat, ctx, scene, inputs, settings, call);
    }
    if call_count == 0 {
        chat.iterations = 0;
        chat.awaiting = false;
        chat.error = None;
    } else {
        chat.iterations += 1;
        chat.awaiting = true;
        chat.dirty = true;
    }
}

/// The refusal a write tool gets in Plan mode. Shared by [`dispatch_call`] and the re-gate in
/// [`dispatch_choices`], so a restored card's denial reads exactly like a fresh call's.
fn plan_deny_message() -> String {
    "Plan mode is read-only: the assistant cannot modify the cluster. Propose the change instead, or ask the user to switch modes."
        .into()
}

/// Pushes one committed tool call into the transcript and starts whatever should run for it.
/// `todo_write` and `explore` are intercepted here — they have no executor —, reads execute at
/// once, and writes go through the permission decision first: a deny resolves the card with the
/// reason, an allow runs the RBAC precheck and then the tool without asking (fail-closed: a
/// failed or denied check still stops the call), and an ask leaves the card for the user's
/// buttons. Returns whether the loop has to wait for this call.
fn dispatch_call(
    chat: &mut ChatState,
    ctx: &egui::Context,
    scene: &Scene,
    inputs: &Inputs,
    settings: &Settings,
    mut call: ToolCall,
) -> bool {
    make_call_id_unique(chat, &mut call);
    let summary = crate::ai::tools::approval_summary(&call.name, &call.arguments);

    // The plan tool belongs to the chat UI: apply it straight to the checklist state, and hand
    // the model back the shape it expects to read.
    if call.name == "todo_write" {
        let todos: Vec<Todo> = call.arguments["todos"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| serde_json::from_value(item.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        let summary_line = plan_summary(&todos);
        let old = std::mem::replace(&mut chat.todos, todos);
        let body = serde_json::json!({
            "oldTodos": old,
            "todos": chat.todos,
            "summary": summary_line,
        })
        .to_string();
        chat.messages.push(ChatMessage {
            role: Role::Tool,
            text: String::new(),
            summary: summary_line,
            call: Some(call.clone()),
            ok: None,
            pending: false,
            denied: false,
            images: Vec::new(),
            reasoning: None,
            usage: None,
        });
        resolve_call(&mut chat.messages, &call.id, |msg| {
            msg.ok = Some(true);
            msg.text = body;
        });
        chat.dirty = true;
        return false;
    }

    // The explorer dispatch runs through run_explore, which needs the provider credentials and
    // reports its loop progress through the counter the card's status line reads.
    if call.name == "explore" {
        chat.messages.push(ChatMessage {
            role: Role::Tool,
            text: String::new(),
            summary,
            call: Some(call.clone()),
            ok: None,
            pending: false,
            denied: false,
            images: Vec::new(),
            reasoning: None,
            usage: None,
        });
        if let Some(conn) = scene.conn.clone() {
            let opts = ToolOptions {
                reveal_secrets: inputs.reveal_secrets,
                clusters: inputs.clusters.clone(),
            };
            let args = call.arguments.clone();
            let progress = Arc::new(AtomicUsize::new(0));
            let flag = progress.clone();
            let connections = inputs.connections.clone();
            let run = Task::spawn(ctx, async move {
                let report = crate::ai::with_failover(connections, |connection, key| {
                    let (conn, flag) = (conn.clone(), flag.clone());
                    let (opts, args) = (&opts, &args);
                    async move {
                        let model = connection.chat_model().to_owned();
                        crate::ai::tools::run_explore(
                            connection.provider,
                            connection.endpoint,
                            model,
                            key,
                            conn,
                            opts,
                            args,
                            flag,
                        )
                        .await
                    }
                })
                .await?;
                Ok(ToolOutcome { ok: true, body: report })
            });
            chat.exploring.push((call, progress, run));
            return true;
        }
        resolve_call(&mut chat.messages, &call.id, |msg| {
            msg.ok = Some(false);
            msg.text = "the cluster disconnected".into();
        });
        chat.dirty = true;
        return false;
    }

    let def = crate::ai::tools::tool(&call.name);
    let write = def.as_ref().is_some_and(|def| def.write);
    let always_allow: HashSet<String> = settings.ai_allow_always.iter().cloned().collect();
    // An unknown tool takes the read path, where the executor refuses it with a clear error.
    let decision = def
        .as_ref()
        .map(|def| crate::ai::tools::decide(inputs.mode, def, &chat.session_allow, &always_allow))
        .unwrap_or(Decision::Allow);

    if decision == Decision::Deny {
        // decide() refuses only a write tool in Plan mode — the allow-lists cannot widen what a
        // Plan load may do — so this refusal is always the Plan one, and the wording steers the
        // model to propose instead of retrying a call it will never be allowed to run.
        chat.messages.push(ChatMessage {
            role: Role::Tool,
            text: plan_deny_message(),
            summary,
            call: Some(call),
            ok: Some(false),
            pending: false,
            denied: false,
            images: Vec::new(),
            reasoning: None,
            usage: None,
        });
        chat.dirty = true;
        return false;
    }

    chat.messages.push(ChatMessage {
        role: Role::Tool,
        text: String::new(),
        summary,
        call: Some(call.clone()),
        ok: None,
        // Only the Ask decision waits for buttons; an allowed write's card shows the precheck's
        // spinner, a denied one the denial.
        pending: decision == Decision::Ask,
        denied: false,
        images: Vec::new(),
        reasoning: None,
        usage: None,
    });
    let auto = decision == Decision::Allow && write;
    if write {
        match &scene.conn {
            Some(conn) => {
                let conn = conn.clone();
                let name = call.name.clone();
                let arguments = call.arguments.clone();
                let precheck = Task::spawn(
                    ctx,
                    async move { crate::ai::tools::check(&conn, &name, &arguments).await },
                );
                chat.prechecks.push((call, precheck, auto));
                true
            }
            None => {
                resolve_call(&mut chat.messages, &call.id, |msg| {
                    msg.pending = false;
                    msg.ok = Some(false);
                    msg.text = "the cluster disconnected".into();
                });
                chat.dirty = true;
                false
            }
        }
    } else {
        match spawn_execute(scene.conn.clone(), ctx, inputs, call.clone()) {
            Some(run) => {
                chat.running.push((call, run));
                true
            }
            None => {
                resolve_call(&mut chat.messages, &call.id, |msg| {
                    msg.pending = false;
                    msg.ok = Some(false);
                    msg.text = "the cluster disconnected".into();
                });
                chat.dirty = true;
                false
            }
        }
    }
}

/// Providers without call ids reuse their fallbacks across turns, so make each id unique against
/// the transcript: results pair with the right card by it.
fn make_call_id_unique(chat: &ChatState, call: &mut ToolCall) {
    if call.id.is_empty()
        || chat
            .messages
            .iter()
            .any(|msg| msg.call.as_ref().is_some_and(|other| other.id == call.id))
    {
        let stem = if call.id.is_empty() { "call" } else { call.id.as_str() };
        call.id = format!("{stem}-{}", chat.messages.len());
    }
}

/// One line describing what a `todo_write` applied, for its card and its tool result.
fn plan_summary(todos: &[Todo]) -> String {
    let count = |status: TodoStatus| todos.iter().filter(|todo| todo.status == status).count();
    format!(
        "Plan updated: {} pending, {} in progress, {} completed",
        count(TodoStatus::Pending),
        count(TodoStatus::InProgress),
        count(TodoStatus::Completed)
    )
}

/// Whether the next turn must be preceded by a compaction: the last turn's input tokens passed
/// the window's threshold, no attempt budget is exhausted, and nothing is waiting on the user.
fn should_auto_compact(chat: &ChatState, settings: &Settings) -> bool {
    chat.compact.is_none()
        && chat.compact_failures < COMPACT_MAX_FAILURES
        && chat.last_context_tokens > 0
        && !chat.messages.iter().any(|message| message.pending)
        && chat.last_context_tokens as f32 > settings.ai_context_window as f32 * COMPACT_THRESHOLD
}

/// Spawns the transcript summarizer over a plain-text dump of the conversation. Runs only from
/// the idle gates in [`poll_view`]; the loop waits on it like on any tool, and the rebuilt
/// transcript lands in [`apply_compaction`].
fn start_compaction(chat: &mut ChatState, ctx: &egui::Context, inputs: &Inputs) {
    if chat.compact.is_some() || chat.messages.is_empty() {
        return;
    }
    let dump = compaction_dump(&chat.messages);
    let connections = inputs.connections.clone();
    chat.compact = Some(Task::spawn(ctx, async move {
        crate::ai::with_failover(connections, |connection, key| {
            let model = connection.chat_model().to_owned();
            crate::ai::complete(
                connection.provider,
                connection.endpoint,
                model,
                key,
                crate::ai::agent::compaction_prompt(),
                dump.clone(),
                crate::ai::AGENT_MAX_TOKENS,
            )
        })
        .await
    }));
}

/// Replaces the transcript with the summarizer's output: one user message carrying the summary,
/// then the last exchange groups whole, then a short note. The context estimate resets, so the
/// next real usage report re-arms the trigger instead of compacting in a loop.
fn apply_compaction(chat: &mut ChatState, raw: &str) {
    let summary = extract_tag(raw, "summary").unwrap_or_else(|| raw.trim());
    let mut messages = Vec::new();
    messages.push(ChatMessage {
        role: Role::User,
        text: format!("## Conversation summary\n\n{summary}"),
        summary: String::new(),
        call: None,
        ok: None,
        pending: false,
        denied: false,
        images: Vec::new(),
        reasoning: None,
        usage: None,
    });
    messages.extend(keep_last_groups(&chat.messages, COMPACT_KEEP_GROUPS));
    messages.push(assistant_message("Context compacted.".into(), None, None));
    chat.messages = messages;
    chat.caches.clear();
    chat.cache_order.clear();
    chat.last_context_tokens = 0;
    chat.compact_failures = 0;
    chat.error = None;
    chat.dirty = true;
}

/// The last `keep` exchange groups of a transcript, whole: the cut lands on a user message, so
/// no tool result loses the turn that carries its call (the same rule [`trimmed`] applies).
fn keep_last_groups(messages: &[ChatMessage], keep: usize) -> Vec<ChatMessage> {
    let users: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(index, message)| (message.role == Role::User).then_some(index))
        .collect();
    let start = if users.len() > keep {
        users[users.len() - keep]
    } else {
        0
    };
    messages[start..].to_vec()
}

/// The text between `<tag>` and `</tag>`; `None` when the model skipped the wrapper, in which
/// case the whole output is used.
fn extract_tag<'a>(raw: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = raw.find(&open)? + open.len();
    let end = raw[start..].find(&close)? + start;
    Some(raw[start..end].trim())
}

/// The transcript as plain text for the summarizer: one block per message, tool bodies capped.
/// Built from the tail, so when the whole dump exceeds [`DUMP_TOTAL_CAP`] the newest exchanges
/// are the ones that survive.
fn compaction_dump(messages: &[ChatMessage]) -> String {
    let mut dump = String::new();
    let mut budget = DUMP_TOTAL_CAP;
    for message in messages.iter().rev() {
        let block = match message.role {
            Role::User => format!("User: {}", cap(&message.text, DUMP_MESSAGE_CAP)),
            Role::Assistant => format!("Assistant: {}", cap(&message.text, DUMP_MESSAGE_CAP)),
            Role::Tool => {
                let name = message.call.as_ref().map_or("tool", |call| call.name.as_str());
                let outcome = match message.ok {
                    Some(true) => "ok",
                    Some(false) => "failed",
                    None => "no result",
                };
                format!(
                    "Tool {name} ({outcome}): {} {}",
                    message.summary,
                    cap(&message.text, DUMP_TOOL_CAP)
                )
            }
        };
        let weight = block.chars().count() + 2;
        if weight > budget {
            break;
        }
        budget -= weight;
        dump.insert_str(0, &format!("{block}\n\n"));
    }
    dump
}

/// `text` cut to `limit` characters without splitting one, plus an ellipsis.
fn cap(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

/// Suggestions offered while the transcript is empty: glyph, short title, and the full prompt
/// that fills the composer when the card is clicked.
const SUGGESTIONS: [(super::Icon, &str, &str); 8] = [
    (
        super::Icon::Search,
        "Crashing pods",
        "Why are pods crashing in namespace X?",
    ),
    (
        super::Icon::Scale,
        "Unavailable replicas",
        "Which deployments have unavailable replicas?",
    ),
    (super::Icon::Pulse, "Warning events", "Show recent warning events"),
    (
        super::Icon::Server,
        "Node pressure",
        "Which nodes have the most CPU pressure?",
    ),
    (
        super::Icon::Network,
        "Endpoint gaps",
        "Find services without ready endpoints",
    ),
    (
        super::Icon::Network,
        "Service traffic",
        "Summarize traffic to service X",
    ),
    (
        super::Icon::Istio,
        "Istio health",
        "Check Istio health and control plane versions",
    ),
    (
        super::Icon::Search,
        "Recent changes",
        "What changed in the cluster recently?",
    ),
];

/// The Assistant page: the conversation with this cluster, filling the central panel, with the
/// transcript in the middle and the composer card pinned under it.
pub fn page(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    _conn: &Arc<Connection>,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    if settings.ai_chat_font_family.is_some() {
        for font in ui.style_mut().text_styles.values_mut() {
            if font.family == egui::FontFamily::Proportional {
                font.family = crate::theme::chat_family();
            }
        }
    }
    let connection = settings.default_ai_connection();
    ui.horizontal(|ui| {
        ui.set_min_height(size::CONTROL);
        ui.spacing_mut().item_spacing.x = space::S;
        super::glyph::show(ui, super::Icon::Sparkle, glyph::SIZE, p.accent);
        ui.label(
            RichText::new("AI Assistant")
                .size(TEXT_BASE)
                .semibold()
                .family(chat_semibold(ui))
                .color(p.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.set_min_height(size::CONTROL);
            if connection.is_some() {
                if ui
                    .add(super::Button::new("Clear", p).min_width(HEADER_ACTION_WIDTH))
                    .clicked()
                {
                    view.chat.clear();
                }
                let new_chat = ui
                    .add(
                        super::Button::new("", p)
                            .icon(super::Icon::Plus)
                            .name("New chat")
                            .min_width(HEADER_ACTION_WIDTH),
                    )
                    .on_hover_text("New chat");
                if new_chat.clicked() {
                    ChatState::new_session(&view.entry.id.clone(), &mut view.chat);
                }
                history_button(ui, view, p);
                ui.add_space(space::S);
            }
            super::pill(ui, &format!("Context: {}", view.entry.context), p.ok, p)
                .on_hover_text(format!("Connected to Kubernetes context: {}", view.entry.context));
        });
    });
    ui.add_space(space::M);

    if connection.is_none() && view.chat.messages.is_empty() && !busy(&view.chat) {
        super::empty_with_icon(
            ui,
            "Set up AI Assistant",
            "Add an AI connection in Preferences to start chatting.",
            super::Icon::Sparkle,
            p,
        );
        setup_button(ui, p, actions);
        return;
    }

    // The transcript: whatever room the composer card leaves below it. The reservation is what
    // the card measured last frame — the card is drawn after the transcript, so this frame can
    // only know its previous size, and a one-frame lag is imperceptible while a stale
    // underestimate would clip the card's bottom or the error line.
    let height = (ui.available_height() - view.chat.composer_height).max(80.0);
    let own = ui.available_rect_before_wrap();
    let reach = (space::XL - space::S).max(0.0);
    let table_bounds = own.x_range().shrink(space::M);
    // Prose and the composer share one width, and that width is the panel's: the conversation
    // fills whatever the window gives it, so resizing the window resizes the transcript with it.
    // Only the panel's own side margin is kept, so the column never touches the window edge.
    let card_width = table_bounds.span().max(200.0);
    let inset = ((own.width() - card_width) / 2.0).max(0.0);
    let mut clicked: Vec<(Choice, ToolCall)> = Vec::new();
    let mut asked: Vec<TranscriptAction> = Vec::new();
    let transcript_id = egui::Id::unique(("ai-chat-transcript", view.entry.id.as_str()));
    // The scrollbar reaches into the panel's right margin so it sits space::S short of the window
    // edge, while the content is pushed back by the same amount and keeps the inset width — the
    // same mechanics as [`super::scroll_within`], with the wider gap the chat wants. The page
    // moves on below at its own width, so the composer stays where it was.
    {
        let mut transcript = ui.new_child(
            egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(own.min, own.max + egui::vec2(reach, 0.0))),
        );
        egui::ScrollArea::vertical()
            .id_salt(transcript_id)
            .auto_shrink([false, false])
            .max_height(height)
            .content_margin(egui::Margin {
                left: inset as i8,
                right: (reach + inset) as i8,
                ..egui::Margin::ZERO
            })
            .show(&mut transcript, |ui| {
                ui.spacing_mut().item_spacing.y = space::M;
                if view.chat.messages.is_empty() && view.chat.streaming.is_none() {
                    if connection.is_some() {
                        empty_state(ui, view, p);
                    }
                    return;
                }
                let checking: Vec<String> = view.chat.prechecks.iter().map(|(call, _, _)| call.id.clone()).collect();
                let last_assistant = view
                    .chat
                    .messages
                    .iter()
                    .rposition(|message| message.role == Role::Assistant);
                let last_user = view
                    .chat
                    .messages
                    .iter()
                    .rposition(|message| message.role == Role::User);
                let idle = !busy(&view.chat);
                let in_flight = view.chat.step.is_some() || view.chat.step_stream.is_some();
                let ChatState {
                    messages,
                    caches,
                    cache_order,
                    textures,
                    texture_order,
                    streaming,
                    todos,
                    expanded,
                    exploring,
                    follow,
                    wheel_down_pending,
                    ..
                } = &mut view.chat;
                let mut render = Render {
                    card_width,
                    table_bounds,
                    caches,
                    cache_order,
                    textures: Textures {
                        map: textures,
                        order: texture_order,
                    },
                    checking: &checking,
                    expanded,
                    todos,
                    exploring,
                    last_assistant,
                    last_user,
                    idle: idle && connection.is_some(),
                    p,
                    clicked: &mut clicked,
                    asked: &mut asked,
                };
                let probing = scroll_probe_enabled();
                let mut message_tops = Vec::with_capacity(if probing { messages.len() + 1 } else { 0 });
                for (index, message) in messages.iter().enumerate() {
                    if probing {
                        message_tops.push(ui.cursor().top());
                    }
                    render_message(ui, index, message, &mut render);
                }
                if probing {
                    message_tops.push(ui.cursor().top());
                }
                // The turn in flight, shown where its answer will land: the streamed text as it
                // arrives, then the partial tool calls, then the working slot.
                if let Some(scratch) = streaming.as_mut()
                    && !scratch.text.trim().is_empty()
                {
                    let key = text_key(&scratch.text);
                    ui.add_space(space::S);
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.set_max_width(card_width.max(240.0));
                        markdown_theme(ui, p);
                        ui.push_id(("ai-chat-markdown", key), |ui| {
                            // An unfinished answer's last code fence is still open; closing it
                            // keeps the viewer from swallowing the tail as one raw block.
                            let text = close_fences(&scratch.text);
                            for (index, block) in split_blocks(&text).into_iter().enumerate() {
                                render_block_segment(ui, index, |ui| match block {
                                    // The scratch cache serves the whole preview: the text
                                    // changes every frame, so per-text entries in the
                                    // persistent `caches` would grow without bound and never
                                    // be reused — the committed message gets its entries then.
                                    Block::Text(text) => {
                                        egui_commonmark::CommonMarkViewer::new().show(ui, &mut scratch.cache, &text);
                                    }
                                    Block::Table(table) => {
                                        render_chat_table(ui, &table, table_bounds, p);
                                    }
                                    Block::Code(block) => code_card(ui, &block, p),
                                });
                            }
                        });
                    });
                }
                if let Some(scratch) = streaming.as_ref() {
                    for call in &scratch.tools {
                        partial_tool_row(ui, call, p);
                    }
                }
                if in_flight {
                    let started = streaming.as_ref().map(|scratch| scratch.started);
                    let reasoning = streaming
                        .as_ref()
                        .and_then(|scratch| reasoning_preview(&scratch.reasoning));
                    working_slot(ui, p, started, reasoning.as_deref());
                }
                // Bottom following, in our own hands rather than egui's stick_to_bottom: that
                // one re-engages only when the offset equals the max offset exactly, so a
                // sub-pixel content-height wobble at the bottom — fractional points-per-point
                // rounding — un-sticks the view and it never comes back until the user scrolls
                // again, which read as the transcript bouncing up on its own. Wheeling up
                // detaches; re-attaching is deliberately an event, never a position: a downward
                // wheel arms the attach and it lands only once the wheel has actually reached
                // the clamped bottom. Judging by position alone re-attached on the smallest
                // downward tick while reading near the tail, and the pin then yanked the view
                // back down — a snap trap that fought every small scroll around the end.
                let in_transcript =
                    ui.input(|i| i.pointer.interact_pos().is_some_and(|pos| ui.clip_rect().contains(pos)));
                let wheel_y = ui.input(|i| i.smooth_scroll_delta.y);
                if in_transcript && wheel_y > 0.0 {
                    *follow = false;
                    *wheel_down_pending = false;
                }
                if in_transcript && !*follow && wheel_y < 0.0 {
                    *wheel_down_pending = true;
                }
                if *wheel_down_pending && ui.min_rect().bottom() - ui.clip_rect().bottom() <= 1.0 {
                    *follow = true;
                    *wheel_down_pending = false;
                }
                if *follow {
                    ui.scroll_to_cursor(Some(Align::Max));
                }
                // The scroll probe the harness tests read, spilled to a log file in batches so
                // a bounce on a real display can be diagnosed from its own frame geometry.
                if probing {
                    let mut probe = SCROLL_PROBE.lock().expect("scroll probe");
                    if probe.len() < 10_000 {
                        probe.push(ScrollProbe {
                            view_top: ui.clip_rect().top(),
                            content_height: ui.min_rect().height(),
                            viewport_height: ui.clip_rect().height(),
                            following: *follow,
                            message_tops,
                        });
                    }
                    if scroll_log_enabled() && probe.len() >= 1_200 {
                        if let Ok(meta) = std::fs::metadata(SCROLL_LOG_PATH)
                            && meta.len() > 8 * 1024 * 1024
                        {
                            probe.clear();
                            return;
                        }
                        let millis = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or_default();
                        let dump = probe
                            .iter()
                            .map(|s| {
                                format!(
                                    "t={millis} view_top={:.2} content={:.2} viewport={:.2} following={}",
                                    s.view_top, s.content_height, s.viewport_height, s.following
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        probe.clear();
                        let _ = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(SCROLL_LOG_PATH)
                            .and_then(|mut file| {
                                use std::io::Write as _;
                                writeln!(file, "--- batch {millis} ---\n{dump}")
                            });
                    }
                }
            });
        // The page moves on at its own width: a parent that sized itself to the child would grow
        // wider by `reach` every frame, and the composer must follow the column's width, not the
        // reach.
        let used = transcript.min_rect();
        let bottom = used.max.y.max(own.min.y);
        ui.advance_cursor_after_rect(egui::Rect::from_min_max(own.min, egui::pos2(own.max.x, bottom)));
    }

    // What the cards' buttons did this frame. A denial ends the call; an approval either hands
    // open_port_forward to the app's dialog or joins the choices [`poll`] dispatches.
    for (choice, call) in clicked {
        // A decision on a card always ends with the assistant reading the outcome. In a running
        // turn this is already set; a card restored from a saved conversation has no turn behind
        // it, and without this its approved action would run and the chat would just stop.
        view.chat.awaiting = true;
        // The persistent grant rides an Action because only the app's apply owns the settings
        // file; the call itself then proceeds like a session approval, so this run never waits
        // on the save going through.
        if choice == Choice::Always {
            actions.push(Action::AddAlwaysAllow(call.name.clone()));
        }
        if choice == Choice::Deny {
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
            view.chat.choices.push((choice, call));
        }
    }

    // What the messages' hover bars asked for. Both act only on a settled transcript (the bars
    // only render when the loop is idle), so no in-flight slot can be caught mid-edit; the
    // turn's markdown caches are keyed by text, so the changed transcript re-lays itself out.
    for action in asked {
        match action {
            TranscriptAction::Retry(user_index) => {
                if user_index < view.chat.messages.len() && view.chat.messages[user_index].role == Role::User {
                    let question = view.chat.messages[user_index].clone();
                    view.chat.messages.truncate(user_index);
                    view.chat.messages.push(question);
                    view.chat.iterations = 0;
                    view.chat.error = None;
                    view.chat.dirty = true;
                    view.chat.want_turn = true;
                    // A new answer is coming: follow it from wherever the transcript was.
                    view.chat.follow = true;
                }
            }
            TranscriptAction::Edit(user_index) => {
                if user_index < view.chat.messages.len() && view.chat.messages[user_index].role == Role::User {
                    view.chat.input = crate::thai::ThaiBuffer::new(view.chat.messages[user_index].text.clone());
                    view.chat.messages.truncate(user_index);
                    view.chat.dirty = true;
                    ui.memory_mut(|mem| mem.request_focus(egui::Id::unique((INPUT_ID, view.entry.id.as_str()))));
                }
            }
        }
    }

    let Some(connection) = connection else {
        let top = ui.cursor().top();
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Add an AI connection in Preferences to continue chatting.").color(p.muted));
        });
        setup_button(ui, p, actions);
        view.chat.composer_height = ui.cursor().top() - top;
        return;
    };

    // The composer card: staged images over the text field, with attach, model and send under it.
    // A clear gap between the conversation and the composer keeps the two regions apart. The card
    // spans the transcript's column, so the two never drift out of line and both follow the window.
    ui.add_space(space::L);
    let column = egui::Rect::from_min_max(
        egui::pos2(ui.cursor().left() + inset, ui.cursor().top()),
        egui::pos2(ui.cursor().left() + inset + card_width, ui.max_rect().bottom()),
    );
    let mut column_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(column)
            .layout(Layout::top_down(Align::Min)),
    );
    let page = ui;
    let ui = &mut column_ui;
    let input_id = egui::Id::unique((INPUT_ID, view.entry.id.as_str()));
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
    //
    // ZCode's input shell: a raised card with `rounded-2xl` (its one approved 2xl control), a
    // hairline border that takes the accent while the field holds focus, and a soft shadow so the
    // composer reads as the floating anchor of the page.
    // A composer focus asked for from another page lands here, on the frame the field is drawn: the
    // request cannot be honoured in the frame that asked, since the field did not exist yet.
    if std::mem::take(&mut view.chat.focus_input) {
        ui.memory_mut(|mem| mem.request_focus(input_id));
    }
    let focused = ui.memory(|mem| mem.has_focus(input_id));
    let composer = egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(
            1.0,
            if focused {
                p.tint(p.accent, p.border, 0.55)
            } else {
                p.border.gamma_multiply(0.55)
            },
        ))
        .corner_radius(egui::CornerRadius::same(16))
        .shadow(egui::epaint::Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 0,
            color: egui::Color32::from_black_alpha(24),
        })
        .inner_margin(margin(space::M))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = space::S;

            // The object the question is about, when "Ask AI" opened the conversation from its
            // drawer: a chip that can be dropped, since the snapshot beside it is only a starting
            // point and the user may want to ask about the whole cluster again.
            if let Some(focus) = &view.chat.focus {
                let label = focus.label.clone();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    super::glyph::show(ui, super::Icon::Sparkle, glyph::SIZE_S, p.accent);
                    super::chip(ui, &label, p.accent)
                        .on_hover_text("This question is about this object. Click to copy its name.");
                    if super::mini_close(ui, "Ask about the whole cluster instead", p) {
                        view.chat.focus = None;
                    }
                });
            }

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
                        .size(TEXT_SM)
                        .color(p.muted),
                );
            }

            // The text field, two rows tall until it grows to about eight rows, then it scrolls.
            let row = ui.text_style_height(&egui::TextStyle::Body);
            let edit = egui::ScrollArea::vertical()
                .id_salt(egui::Id::unique(("ai-chat-edit-scroll", view.entry.id.as_str())))
                .max_height(row * 8.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut view.chat.input)
                            .hint_text("Ask the assistant…")
                            .id(input_id)
                            .frame(egui::Frame::NONE)
                            .font(chat_font(ui, TEXT_BASE))
                            .desired_width(ui.available_width())
                            .desired_rows(2),
                    )
                })
                .inner;
            // Provider errors read where the user is looking: inside the composer, under the field.
            if let Some(error) = &view.chat.error {
                ui.add_space(space::XXS);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::XS;
                    ui.label(RichText::new("●").size(9.0).color(p.error));
                    ui.add(egui::Label::new(RichText::new(error).size(TEXT_SM).color(p.error)).truncate())
                        .on_hover_text(error);
                });
            }

            if paste_attempt && edit.has_focus() {
                paste_image(&mut view.chat);
            }

            // The action row is one exact control-height rect, and both groups are laid out inside
            // that same rect: the left one from its left edge, the right one from its right edge.
            // Letting each group derive its own rect from the cursor put send and model a point
            // lower than attach, because the nested right-to-left ui rounded its available rect
            // differently. Sharing the rect makes every control centre on one line by construction.
            let row_rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), size::CONTROL));
            {
                let mut left = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(row_rect)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                // Attach images from disk.
                let attach = left
                    .add(
                        super::Button::new("", p)
                            .icon(super::Icon::Plus)
                            .name("Attach images")
                            .square(),
                    )
                    .on_hover_text("Attach images");
                mode_switch(&mut left, row_rect.top(), settings.chat_mode, p, actions);
                if attach.clicked() && view.chat.pick.is_none() {
                    if view.chat.attachments.len() >= MAX_ATTACHMENTS {
                        view.chat.error = Some(format!("At most {MAX_ATTACHMENTS} images can be attached at once."));
                    } else {
                        view.chat.pick = Some(Task::spawn(left.ctx(), async {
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
            }
            {
                let ui = &mut ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(row_rect)
                        .layout(Layout::right_to_left(Align::Center)),
                );
                // One request at a time: the assistant's turn, any tool run and any approval
                // card have to settle before the next question goes out. Images go out alone
                // too, when the user attached some without writing anything.
                let can_send =
                    (!view.chat.input.is_empty() || !view.chat.attachments.is_empty()) && !running && !pending;
                if running {
                    // The turn is in flight: this slot stops it instead of sending.
                    if ui
                        .add(super::Button::new("", p).icon(super::Icon::Stop).name("Stop").square())
                        .on_hover_text("Stop")
                        .clicked()
                    {
                        stop(&mut view.chat);
                    }
                } else {
                    // The send control is a rounded square on the shared control size, the same
                    // footprint as the attach button at the row's other end.
                    let send_button = send_button(ui, p, can_send);
                    let send =
                        can_send && (send_button.on_hover_text("Send").clicked() || (enter_send && edit.has_focus()));
                    if send {
                        let text = view.chat.input.trimmed();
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
                            reasoning: None,
                            usage: None,
                        });
                        // The turn starts in poll, which reads the settings and the key.
                        view.chat.want_turn = true;
                        // A new answer is coming: follow it from wherever the transcript was.
                        view.chat.follow = true;
                        ui.memory_mut(|mem| mem.request_focus(input_id));
                    }
                }
                model_select(ui, connection, p, actions);
                // The context ring: the last turn's input tokens against the window's
                // budget, so the auto-compaction the loop may run is never a surprise.
                // Always on the toolbar; the sections fill in with the first turn's report.
                let can_compact = !busy(&view.chat) && !view.chat.messages.is_empty();
                context_ring(
                    ui,
                    view.chat.last_context_tokens,
                    settings.ai_context_window,
                    view.chat.context_breakdown,
                    view.chat.turn_usage.map(|usage| usage.cache_read_tokens).unwrap_or(0),
                    can_compact.then_some(&mut view.chat.want_compact),
                    p,
                );
            }
            ui.advance_cursor_after_rect(row_rect);
        });
    view.chat.composer_height = space::S + composer.response.rect.height();
    // A little slack, so a rounding step can never clip the card's bottom border.
    view.chat.composer_height += space::XS;
    // The column was a child ui at the reading width; hand its height back to the page.
    page.advance_cursor_after_rect(column_ui.min_rect());
}

fn setup_button(ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    ui.vertical_centered(|ui| {
        ui.add_space(space::M);
        if ui.add(super::Button::new("Open AI Preferences", p).primary()).clicked() {
            actions.push(Action::ShowAiPreferences);
        }
    });
}

/// The composer's send control. It is shaped like the attach button beside it — a rounded square
/// on the shared control size, one radius step soft — and filled with the accent while there is
/// something to send, so the primary action reads as the same family rather than a lone circle.
fn send_button(ui: &mut egui::Ui, p: &Palette, enabled: bool) -> egui::Response {
    let side = size::CONTROL;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, "Send"));
    let fill = if enabled {
        p.solid(p.accent, p.on_accent)
    } else {
        p.tint(p.text, p.panel, 0.06)
    };
    let arrow = if enabled { p.on_accent } else { p.muted };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(radius::M), fill);
    super::Icon::ArrowUp.paint(ui.painter(), rect.center(), glyph::SIZE, arrow);
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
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
                .icon(super::Icon::History)
                .name("Chat history")
                .min_width(HEADER_ACTION_WIDTH),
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
        let text_galley = ui
            .painter()
            .layout_no_wrap("Start new chat".to_owned(), chat_font(ui, 12.5), p.accent);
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
            ui.label(RichText::new("No saved chats yet.").size(TEXT_SM).color(p.muted));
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
                Some(painter.layout_no_wrap("Current".to_owned(), chat_font(ui, 9.5), p.on_accent))
            } else {
                None
            };
            let badge_w = badge_galley.as_ref().map_or(0.0, |g| g.size().x + 2.0 * space::S);
            // Every row keeps room at its right edge for the delete button.
            let title_max = rect.width() - 2.0 * space::M - badge_w - space::S - DELETE_HIT - space::XS;
            let title_color = if active { p.accent } else { p.text };
            let title_galley = galley_truncated(painter, title, chat_font(ui, 13.0), title_color, title_max);
            let time_galley = painter.layout_no_wrap(relative_time(entry.started), chat_font(ui, 11.0), p.muted);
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
                egui::Id::unique(("history-delete", &cluster_id, entry.id.as_str())),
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
fn model_select(ui: &mut egui::Ui, connection: &crate::ai::Connection, p: &Palette, actions: &mut Vec<Action>) {
    let models = &connection.models;
    let default = &connection.model;
    let effective = connection.chat_model();
    if models.is_empty() {
        ui.label(RichText::new(effective).size(TEXT_SM).color(p.muted))
            .on_hover_text("Model (change it in Preferences > AI)");
        return;
    }
    let response = super::select_field(ui, effective, MODEL_SELECT_WIDTH, false, p);
    egui::Popup::menu(&response).width(POPUP_WIDTH).show(|ui| {
        // The menu shrinks to its content, so the column is a floor set here: this popover and
        // the context detail open at exactly the same width.
        ui.set_min_width(POPUP_CONTENT);
        ui.spacing_mut().item_spacing.y = 0.0;
        // Where the catalog came from, and the way to change it, like ZCode's model menu header.
        if popover_header(ui, connection.provider, p) {
            actions.push(Action::ShowAiPreferences);
            ui.close();
        }
        popover_divider(ui, p);
        ui.add_space(space::S);
        ui.label(RichText::new("Models").size(TEXT_XS).color(p.muted));
        ui.add_space(space::XS);
        // The catalog can run long; the popup scrolls like ZCode's model menu instead of growing
        // past the screen, and every row stays one truncated line.
        egui::ScrollArea::vertical().max_height(POPUP_LIST_MAX).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            let label = format!("Default ({default})");
            if popover_row(ui, &label, false, connection.chat_model.is_none(), p) {
                actions.push(Action::SetChatModel(None));
                ui.close();
            }
            for model in models {
                let chosen = connection.chat_model.as_deref() == Some(model.as_str());
                if popover_row(ui, model, model_takes_images(model), chosen, p) {
                    actions.push(Action::SetChatModel(Some(model.clone())));
                    ui.close();
                }
            }
        });
        ui.add_space(space::XS);
    });
}
/// A hairline across a composer popover, drawn as the one-point row it occupies.
fn popover_divider(ui: &mut egui::Ui, p: &Palette) {
    ui.add_space(space::XS);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, p.border.gamma_multiply(0.7)),
    );
}

/// The provider header of the model menu: its brand mark, name and a small "API" tag, with the
/// chevron that says it leads somewhere. True when clicked.
fn popover_header(ui: &mut egui::Ui, provider: Provider, p: &Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(radius::M), p.hover());
    }
    let center_y = rect.center().y;
    let icon = 16.0;
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + space::S + icon / 2.0, center_y),
        egui::Vec2::splat(icon),
    );
    // The brand mark is a texture, so it needs a Ui of its own at the header's left edge; the
    // rest of the header is laid out by hand from the painter.
    ui.scope_builder(egui::UiBuilder::new().max_rect(icon_rect), |ui| {
        glyph::provider(ui, provider, icon, p.text);
    });
    // The icon's nested UI occupies the same row; restore the outer vertical cursor to the end
    // of the header so the divider below always lands between this row and the Models heading.
    ui.advance_cursor_after_rect(rect);
    let painter = ui.painter();
    let name = painter.layout_no_wrap(provider.name().to_owned(), chat_font(ui, 13.5), p.text);
    let name_x = icon_rect.right() + space::S;
    painter.galley(egui::pos2(name_x, center_y - name.size().y / 2.0), name.clone(), p.text);
    // The "API" tag: providers here are all API endpoints, said quietly beside the name.
    let tag = painter.layout_no_wrap("API".to_owned(), chat_font(ui, 9.5), p.muted);
    let tag_rect = egui::Rect::from_center_size(
        egui::pos2(
            name_x + name.size().x + space::S + tag.size().x / 2.0 + space::XXS,
            center_y,
        ),
        egui::vec2(tag.size().x + 2.0 * space::XS, tag.size().y + 2.0 * space::XXS),
    );
    painter.rect_stroke(
        tag_rect,
        egui::CornerRadius::same((tag_rect.height() / 2.0) as u8),
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        egui::pos2(tag_rect.center().x - tag.size().x / 2.0, center_y - tag.size().y / 2.0),
        tag.clone(),
        p.muted,
    );
    super::Icon::ChevronRight.paint(
        painter,
        egui::pos2(rect.right() - space::S - 5.0, center_y),
        12.0,
        p.muted,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, provider.name()));
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// One model in the menu: the id on a single truncated line, its capability tag right after it,
/// and a check on the current choice. True when clicked.
fn popover_row(ui: &mut egui::Ui, model: &str, vision: bool, chosen: bool, p: &Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), POPUP_ROW), egui::Sense::click());
    // The chosen row is a neutral raised fill with its text at full strength, ZCode's treatment:
    // the accent stays for actions, the check alone marks the choice.
    if chosen {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(radius::M), p.tint(p.text, p.card, 0.09));
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(radius::M), p.tint(p.text, p.card, 0.05));
    }
    let painter = ui.painter();
    let center_y = rect.center().y;
    let mut right = rect.right() - space::S;
    if chosen {
        let check = 13.0;
        super::Icon::Check.paint(painter, egui::pos2(right - check / 2.0, center_y), check, p.muted);
        right -= check + space::XS;
    }
    let left = rect.left() + space::S;
    // The tag follows the name on the same line, so it is measured first: the name takes what
    // the tag leaves.
    let tag = vision.then(|| painter.layout_no_wrap("Vision".to_owned(), chat_font(ui, 9.5), p.muted));
    let tag_width = tag.as_ref().map_or(0.0, |tag| tag.size().x + 2.0 * space::S + space::S);
    let galley = galley_truncated(
        painter,
        model,
        chat_font(ui, 13.0),
        p.text,
        (right - left - tag_width).max(0.0),
    );
    painter.galley(
        egui::pos2(left, center_y - galley.size().y / 2.0),
        galley.clone(),
        p.text,
    );
    if let Some(tag) = tag {
        let height = tag.size().y + 2.0 * space::XXS;
        let width = tag.size().x + 2.0 * space::S;
        let tag_rect = egui::Rect::from_center_size(
            egui::pos2(left + galley.size().x + space::S + width / 2.0, center_y),
            egui::vec2(width, height),
        );
        painter.rect_stroke(
            tag_rect,
            egui::CornerRadius::same((height / 2.0) as u8),
            Stroke::new(1.0, p.border),
            egui::StrokeKind::Inside,
        );
        painter.galley(
            egui::pos2(tag_rect.center().x - tag.size().x / 2.0, center_y - tag.size().y / 2.0),
            tag.clone(),
            p.muted,
        );
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, chosen, model));
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Whether a model id names a family that takes images. Provider catalogs carry no capability
/// flags, so this is a naming heuristic like every client's; an unknown id shows no tag rather
/// than a claim the model may not honour.
fn model_takes_images(model: &str) -> bool {
    let id = model.to_ascii_lowercase();
    const FAMILIES: [&str; 12] = [
        "claude", "gpt-4o", "gpt-4.1", "gpt-5", "gpt-6", "gemini", "gemma-3", "grok-4", "vision", "-vl", "llava",
        "pixtral",
    ];
    FAMILIES.iter().any(|family| id.contains(family))
}

/// The Plan/Build/Yolo segmented switch on the composer, ZCode's mode control: one bordered
/// container, the active segment tinted with the accent, every segment carrying its mode's hint.
/// Choosing persists through `Action::SetChatMode`; the session's approvals never touch it.
fn mode_switch(ui: &mut egui::Ui, top: f32, mode: ChatMode, p: &Palette, actions: &mut Vec<Action>) {
    // The switch is built to the shared control height: its border box is `size::CONTROL` tall
    // with a 2pt inset, so each segment is `CONTROL - 4` and the whole control lines up with the
    // attach, model and send buttons beside it instead of sitting 6pt short.
    const INSET: f32 = 2.0;
    let segment_height = size::CONTROL - 2.0 * INSET;
    // The switch is placed in its own control-height rect rather than the row's remaining space:
    // a frame drawn from the cursor inherited the taller remaining rect and its border landed a
    // point low, even though the segments inside were already the right size.
    let outer = egui::Rect::from_min_size(
        egui::pos2(ui.cursor().min.x, top),
        egui::vec2(switch_width(ui, p), size::CONTROL),
    );
    let mut slot = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(outer)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let ui = &mut slot;
    egui::Frame::new()
        .stroke(Stroke::new(1.0, p.border.gamma_multiply(0.55)))
        .corner_radius(egui::CornerRadius::same(radius::M))
        .inner_margin(margin_xy(INSET, INSET))
        .show(ui, |ui| {
            // The frame is exactly one control tall, so it lines up with the square buttons
            // beside it instead of inheriting a taller rect from the row it sits in.
            ui.set_height(segment_height);
            ui.spacing_mut().item_spacing.x = 0.0;
            let font = chat_font(ui, 11.5);
            for (position, candidate) in [ChatMode::Plan, ChatMode::Build, ChatMode::Yolo]
                .into_iter()
                .enumerate()
            {
                if position > 0 {
                    ui.add_space(1.0);
                }
                let active = candidate == mode;
                let label =
                    ui.painter()
                        .layout_no_wrap(candidate.label().to_owned(), font.clone(), egui::Color32::WHITE);
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(label.size().x + 2.0 * space::M, segment_height),
                    egui::Sense::click(),
                );
                let fill = if active {
                    p.tint(p.accent, p.card, 0.16)
                } else if response.hovered() {
                    p.tint(p.text, p.card, 0.08)
                } else {
                    egui::Color32::TRANSPARENT
                };
                if fill != egui::Color32::TRANSPARENT {
                    ui.painter()
                        .rect_filled(rect, egui::CornerRadius::same(radius::M), fill);
                }
                let color = if active {
                    p.accent
                } else if response.hovered() {
                    p.text
                } else {
                    p.muted
                };
                let text = ui
                    .painter()
                    .layout_no_wrap(candidate.label().to_owned(), font.clone(), color);
                ui.painter().galley(
                    egui::pos2(
                        rect.center().x - text.size().x / 2.0,
                        rect.center().y - text.size().y / 2.0,
                    ),
                    text,
                    color,
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), active, candidate.label())
                });
                let response = response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(candidate.hint());
                if response.clicked() && !active {
                    actions.push(Action::SetChatMode(candidate));
                }
            }
        });
    // The frame was laid out inside its own rect; hand the width it took back to the row.
    ui.advance_cursor_after_rect(outer);
}

/// The width the Plan/Build/Yolo switch needs: each segment's label plus its padding, the gaps
/// between segments, the frame's inset and its two borders.
fn switch_width(ui: &egui::Ui, p: &Palette) -> f32 {
    const INSET: f32 = 2.0;
    let font = chat_font(ui, 11.5);
    let mut width = 2.0 * INSET + 2.0;
    for (position, candidate) in [ChatMode::Plan, ChatMode::Build, ChatMode::Yolo]
        .into_iter()
        .enumerate()
    {
        let label = ui
            .painter()
            .layout_no_wrap(candidate.label().to_owned(), font.clone(), p.text)
            .size()
            .x;
        width += label + 2.0 * space::M;
        if position > 0 {
            width += 1.0;
        }
    }
    width
}

/// The context meter under the composer's field: a slim bar of the last turn's input tokens
/// against the window's budget, as a small ring beside the model select. Warns by color once
/// the auto-compaction threshold is in sight; the exact numbers live on the hover.
fn context_ring(
    ui: &mut egui::Ui,
    used: u32,
    window: u32,
    breakdown: Option<ContextBreakdown>,
    cache_read_tokens: u32,
    compact: Option<&mut bool>,
    p: &Palette,
) {
    let fraction = if window > 0 {
        (used as f32 / window as f32).min(1.0)
    } else {
        0.0
    };
    let radius = 7.0;
    let stroke_width = 2.5;
    let (rect, hover) = ui.allocate_exact_size(egui::vec2(size::CONTROL, size::CONTROL), egui::Sense::hover());
    let center = rect.center();
    let color = if fraction > COMPACT_THRESHOLD {
        p.warning
    } else {
        p.muted
    };
    // The ring's own hover backing: the pointer is on a button-sized target, and it should say
    // so before the popup opens.
    if hover.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(radius::S), p.hover());
    }
    // The empty track, then the progress arc from 12 o'clock clockwise. egui has no arc
    // primitive, so the sweep is drawn as short chord segments — at this radius they read as
    // one smooth ring.
    ui.painter()
        .circle_stroke(center, radius, Stroke::new(stroke_width, p.tint(p.text, p.card, 0.10)));
    let steps = ((fraction * 32.0).ceil() as usize).max(1);
    let start = -std::f32::consts::FRAC_PI_2;
    let sweep = std::f32::consts::TAU * fraction;
    let step = sweep / steps as f32;
    for i in 0..steps {
        let a0 = start + step * i as f32;
        let a1 = start + step * (i + 1) as f32;
        let from = center + radius * egui::vec2(a0.cos(), a0.sin());
        let to = center + radius * egui::vec2(a1.cos(), a1.sin());
        ui.painter().line_segment([from, to], Stroke::new(stroke_width, color));
    }
    // The popup holds a button, so it must stay open while the pointer travels from the ring to
    // it: the ring, the popup and the gap between them count as one hover target. After a click
    // on the button it stays shut until the pointer has left that target.
    let ctx = ui.ctx().clone();
    let rect_id = hover.id.with("popup-rect");
    let dismissed_id = hover.id.with("popup-dismissed");
    let last_rect: Option<egui::Rect> = ctx.data(|d| d.get_temp(rect_id));
    let near = match (ctx.pointer_hover_pos(), last_rect) {
        (Some(pos), Some(rect)) => hover.rect.union(rect).expand(2.0).contains(pos),
        _ => false,
    };
    let inside = hover.hovered() || near;
    let mut dismissed = inside && ctx.data(|d| d.get_temp::<bool>(dismissed_id)).unwrap_or(false);
    let shown = egui::Tooltip::for_widget(&hover)
        .width(POPUP_WIDTH)
        .popup
        .open(inside && !dismissed)
        .show(|ui| {
            // The same column as the model menu: this popover and that one open together at
            // [`POPUP_WIDTH`], and both floors keep the frame from shrinking to its text.
            ui.set_min_width(POPUP_CONTENT);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Context window").size(TEXT_BASE).semibold().color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} / {} ({:.1}%)",
                            k_tokens(used),
                            k_tokens(window),
                            fraction * 100.0
                        ))
                        .monospace()
                        .size(TEXT_SM)
                        .color(p.muted),
                    );
                });
            });
            ui.add_space(space::S);
            let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(bar, egui::CornerRadius::same(3), p.tint(p.text, p.card, 0.10));
            let filled =
                egui::Rect::from_min_size(bar.min, egui::vec2((bar.width() * fraction).max(3.0), bar.height()));
            // The bar is the accent while all is well and the warning colour once compaction is
            // in sight, matching the ring's own colour.
            ui.painter().rect_filled(
                filled,
                egui::CornerRadius::same(3),
                if fraction > COMPACT_THRESHOLD {
                    p.warning
                } else {
                    p.accent
                },
            );
            ui.add_space(space::S);
            match breakdown {
                Some(breakdown) => {
                    let total = (breakdown.system_tokens + breakdown.tools_tokens + breakdown.messages_tokens).max(1);
                    // Largest first, like ZCode's list: the section that costs the most is the one
                    // worth acting on.
                    let mut sections = [
                        ("Messages", breakdown.messages_tokens),
                        ("System prompt", breakdown.system_tokens),
                        ("Tools", breakdown.tools_tokens),
                    ];
                    sections.sort_by_key(|&(_, tokens)| std::cmp::Reverse(tokens));
                    for (label, tokens) in sections {
                        context_section(ui, label, tokens as f32 / total as f32, p);
                    }
                    if used > 0 && cache_read_tokens > 0 {
                        let hit = (cache_read_tokens as f32 / used as f32 * 100.0).min(100.0);
                        ui.add_space(space::XS);
                        popover_divider(ui, p);
                        ui.add_space(space::XS);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Average cache hit rate").size(TEXT_CAPTION).color(p.text));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{:.1}%", hit))
                                        .monospace()
                                        .size(TEXT_SM)
                                        .color(p.text),
                                );
                            });
                        });
                    }
                }
                None => {
                    ui.label(
                        RichText::new("The sections fill in once the first turn reports its context size.")
                            .size(TEXT_SM)
                            .color(p.muted),
                    );
                }
            }
            ui.add_space(space::XS);
            ui.label(
                RichText::new("The transcript is summarized past 85%.")
                    .size(TEXT_SM)
                    .color(p.muted),
            );
            // Summarize the transcript now instead of waiting for the ceiling. The loop picks the
            // flag up on the same idle gate as the automatic trigger.
            ui.add_space(space::S);
            popover_divider(ui, p);
            ui.add_space(space::S);
            ui.add_enabled(
                compact.is_some(),
                super::Button::new("Compact context", p).min_width(ui.available_width()),
            )
            .on_disabled_hover_text("Nothing to compact while the assistant is busy or the chat is empty")
            .clicked()
        });
    match shown {
        Some(popup) => {
            ctx.data_mut(|d| d.insert_temp(rect_id, popup.response.rect));
            if popup.inner {
                if let Some(compact) = compact {
                    *compact = true;
                }
                dismissed = true;
            }
        }
        None => ctx.data_mut(|d| d.remove::<egui::Rect>(rect_id)),
    }
    ctx.data_mut(|d| d.insert_temp(dismissed_id, dismissed));
}

/// One section of the context detail: a dot whose brightness tracks the section's share, the
/// section's name, and its percentage right-aligned — ZCode's row for the same breakdown. The
/// name stays muted and the number carries the weight, so a scan down the column finds the cost.
fn context_section(ui: &mut egui::Ui, label: &str, share: f32, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), CONTEXT_ROW), egui::Sense::hover());
    let painter = ui.painter();
    let center_y = rect.center().y;
    painter.circle_filled(
        egui::pos2(rect.left() + space::S + 3.0, center_y),
        3.0,
        p.accent.gamma_multiply(0.25 + 0.75 * share.clamp(0.0, 1.0)),
    );
    let name = painter.layout_no_wrap(label.to_owned(), chat_font(ui, 12.5), p.muted);
    painter.galley(
        egui::pos2(rect.left() + 2.0 * space::S + 8.0, center_y - name.size().y / 2.0),
        name,
        p.muted,
    );
    let value = painter.layout_no_wrap(format!("{:.1}%", share * 100.0), egui::FontId::monospace(11.5), p.text);
    painter.galley(
        egui::pos2(
            rect.right() - space::S - value.size().x,
            center_y - value.size().y / 2.0,
        ),
        value,
        p.text,
    );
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
    // The display copy stays under [`TEXTURE_MAX_EDGE`]: no chat card draws an image larger
    // than that, and the staged data the model reads is already capped on its own.
    let decoded = if decoded.width().max(decoded.height()) > TEXTURE_MAX_EDGE {
        decoded.resize(
            TEXTURE_MAX_EDGE,
            TEXTURE_MAX_EDGE,
            image::imageops::FilterType::Triangle,
        )
    } else {
        decoded
    };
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

/// The key a reasoning row is stored and interacted under. The message's index is part of it
/// because a turn that reasoned without writing prose — the common case when the model goes
/// straight to a tool call — has an empty answer, and two of those would otherwise hash the same
/// and collide on one egui widget id.
fn reasoning_key(index: usize, reasoning: &str) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    index.hash(&mut hasher);
    reasoning.hash(&mut hasher);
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

/// The transcript's empty state, after ZCode's draft screen: a centered greeting with the
/// assistant's mark above it, one quiet line of explanation, then the suggestions as a wrapping
/// row of outline pills — the same control language as the composer below.
///
/// When the drawer's "Ask AI" brought the user here, the greeting names the object instead and the
/// pills give way: the question is already drafted in the composer, and a pill would replace it.
fn empty_state(ui: &mut egui::Ui, view: &mut ClusterView, p: &Palette) {
    let Some(focus) = view.chat.focus.as_ref() else {
        for_cluster(ui, view, p);
        return;
    };
    let (label, brief) = (focus.label.clone(), focus.brief.clone());
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.12).clamp(space::XL, 120.0));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 14.0, p.tint(p.accent, p.bg, 0.12));
        super::Icon::Sparkle.paint(ui.painter(), rect.center(), 22.0, p.accent);
        ui.add_space(space::M);
        ui.label(
            RichText::new(format!("About {label}"))
                .size(22.0)
                .medium()
                .family(chat_semibold(ui))
                .color(p.text),
        );
        ui.add_space(space::XS);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "This snapshot is already in the prompt. Send the question below, or ask something else about it.",
                )
                .size(TEXT_CAPTION)
                .color(p.muted),
            )
            .wrap(),
        );
        ui.add_space(space::L);
        // The snapshot itself, as the assistant received it: the user can check what was read
        // without spending a turn on it, and see which fact the answer will build on.
        ui.scope(|ui| {
            ui.set_max_width(ui.available_width().min(720.0));
            egui::Frame::new()
                .fill(p.tint(p.text, p.panel, 0.03))
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(radius::L)
                .inner_margin(margin(space::L))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    // Left-aligned inside the card: the brief's own indentation is what shows which
                    // pods and warnings belong under which line, and centering would scramble it.
                    ui.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui.add(egui::Label::new(RichText::new(brief_text(&brief)).size(TEXT_SM).color(p.muted)).wrap());
                    });
                });
        });
    });
}

/// The snapshot as the empty state shows it: the markdown markers stripped, since the card is plain
/// text and a stray `###` would read as noise rather than as a heading.
fn brief_text(brief: &str) -> String {
    brief
        .lines()
        .map(|line| match line.strip_prefix("### ") {
            Some(title) => title.to_string(),
            // The layout drops leading spaces, so a nested bullet gets a visible indent marker
            // instead: it still reads as belonging to the line above it.
            None => match line.strip_prefix("  ") {
                Some(nested) => format!("    {nested}"),
                None => line.to_string(),
            },
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The greeting for a conversation about the whole cluster, with the suggestion pills.
fn for_cluster(ui: &mut egui::Ui, view: &mut ClusterView, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.22).clamp(space::XXL, 180.0));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(48.0, 48.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 14.0, p.tint(p.accent, p.bg, 0.12));
        super::Icon::Sparkle.paint(ui.painter(), rect.center(), 22.0, p.accent);
        ui.add_space(space::M);
        ui.label(
            RichText::new("Ask about this cluster")
                .size(22.0)
                .medium()
                .family(chat_semibold(ui))
                .color(p.text),
        );
        ui.add_space(space::XS);
        ui.add(
            egui::Label::new(
                RichText::new(
                    "The assistant investigates with read-only tools and brings write actions to you for approval.",
                )
                .size(TEXT_CAPTION)
                .color(p.muted),
            )
            .wrap(),
        );
        ui.add_space(space::XL);
        // The pills flow across the column in rows, wrapping at its full width.
        let gap = space::S;
        let total = ui.available_width();
        let mut row: Vec<(super::Icon, &str, &str)> = Vec::new();
        let mut row_w = 0.0;
        for suggestion in SUGGESTIONS {
            let width = suggestion_pill_width(ui, suggestion.1, p);
            if !row.is_empty() && row_w + gap + width > total {
                suggestion_row(ui, &row, p, view, gap);
                row.clear();
                row_w = 0.0;
            }
            row_w += if row.is_empty() { width } else { gap + width };
            row.push(suggestion);
        }
        if !row.is_empty() {
            suggestion_row(ui, &row, p, view, gap);
        }
    });
}

/// One row of suggestion pills, centered in the column.
fn suggestion_row(ui: &mut egui::Ui, row: &[(super::Icon, &str, &str)], p: &Palette, view: &mut ClusterView, gap: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        let widths: Vec<f32> = row
            .iter()
            .map(|(_, title, _)| suggestion_pill_width(ui, title, p))
            .collect();
        let total: f32 = widths.iter().sum::<f32>() + gap * (row.len() as f32 - 1.0);
        let side = ((ui.available_width() - total) / 2.0).max(0.0);
        ui.add_space(side);
        for ((icon, title, prompt), width) in row.iter().zip(widths) {
            if suggestion_pill(ui, *icon, title, width, p).clicked() {
                view.chat.input = crate::thai::ThaiBuffer::new(*prompt);
                ui.memory_mut(|mem| mem.request_focus(egui::Id::unique((INPUT_ID, view.entry.id.as_str()))));
            }
        }
    });
    ui.add_space(space::S);
}

/// How wide one suggestion pill is: the glyph, the gaps, the label and ZCode's `px-3` padding.
fn suggestion_pill_width(ui: &egui::Ui, title: &str, _p: &Palette) -> f32 {
    let label = ui
        .painter()
        .layout_no_wrap(title.to_owned(), chat_font(ui, TEXT_CAPTION), egui::Color32::WHITE);
    (label.size().x + glyph::SIZE + 2.0 * space::M + space::S + 4.0).ceil()
}

/// One suggestion as an outline pill, matching the composer's controls: the glyph in the muted
/// color, the label at caption size, a hairline border that takes the accent under the pointer.
fn suggestion_pill(ui: &mut egui::Ui, icon: super::Icon, title: &str, width: f32, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, size::CONTROL), egui::Sense::click());
    let hovered = response.hovered();
    let fill = if hovered {
        p.tint(p.text, p.card, 0.06)
    } else {
        p.tint(p.text, p.panel, 0.02)
    };
    ui.painter().rect(
        rect,
        radius::M,
        fill,
        Stroke::new(
            1.0,
            if hovered {
                p.tint(p.text, p.border, 0.45)
            } else {
                p.border
            },
        ),
        egui::StrokeKind::Inside,
    );
    let color = if hovered { p.text } else { p.muted };
    let icon_left = rect.left() + space::M;
    icon.paint(
        ui.painter(),
        egui::pos2(icon_left + glyph::SIZE / 2.0, rect.center().y),
        glyph::SIZE,
        color,
    );
    let label = ui
        .painter()
        .layout_no_wrap(title.to_owned(), chat_font(ui, TEXT_CAPTION), color);
    ui.painter().galley(
        egui::pos2(
            icon_left + glyph::SIZE + space::S,
            rect.center().y - label.size().y / 2.0,
        ),
        label,
        color,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Ask: {title}"))
}

/// What rendering one transcript line needs from the chat state, bundled to keep
/// [`render_message`]'s arguments short.
struct Render<'a> {
    /// The reading width, measured before the scrollbar.
    card_width: f32,
    table_bounds: egui::Rangef,
    caches: &'a mut HashMap<u64, CommonMarkCache>,
    /// The age order of [`Render::caches`], so the map stays under [`MARKDOWN_CACHE_MAX`].
    cache_order: &'a mut VecDeque<u64>,
    textures: Textures<'a>,
    /// Calls whose RBAC precheck is still running; their cards hold the buttons back.
    checking: &'a [String],
    /// Which tool row and reasoning block is expanded, keyed by call id; memory only.
    expanded: &'a mut HashMap<String, bool>,
    /// The current task plan, read live so the `todo_write` card updates as the model rewrites it.
    todos: &'a [Todo],
    /// The `explore` dispatches in flight, with their round counters for the status lines.
    exploring: &'a [(ToolCall, Arc<AtomicUsize>, Task<ToolOutcome>)],
    /// Index of the last assistant message, for its hover action bar.
    last_assistant: Option<usize>,
    /// Index of the last user message, for its hover action bar.
    last_user: Option<usize>,
    /// Whether the agent loop is idle; the hover bars only render on a settled transcript, so
    /// retry and edit can never race an in-flight turn's slots.
    idle: bool,
    p: &'a Palette,
    /// Approval buttons clicked this frame, reported back to [`page`].
    clicked: &'a mut Vec<(Choice, ToolCall)>,
    /// Hover-bar requests from this frame, reported back to [`page`].
    asked: &'a mut Vec<TranscriptAction>,
}

/// What the transcript's hover bars asked for, reported back to [`page`].
enum TranscriptAction {
    /// Run the last question again: its answer is dropped, the question re-sent.
    Retry(usize),
    /// Put the last question back into the composer for editing.
    Edit(usize),
}

/// The markdown theme adapter: maps the resolved palette to the text style and visuals the
/// markdown viewer reads, so an answer's headings, links, quotes and code match the theme. It is
/// deterministic and side-effect free — it reads only the palette passed in, nothing else.
fn chat_font(ui: &egui::Ui, size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::TextStyle::Body.resolve(ui.style()).family)
}

fn chat_semibold(ui: &egui::Ui) -> egui::FontFamily {
    if egui::TextStyle::Body.resolve(ui.style()).family == crate::theme::chat_family() {
        crate::theme::chat_semibold_family()
    } else {
        crate::theme::semibold()
    }
}

fn markdown_theme(ui: &mut egui::Ui, p: &Palette) {
    // ZCode's reading hierarchy: h1/h2 step up from the body, h3–h6 share the body size and let
    // weight carry the difference. The viewer derives h3–h6 from the Heading and Body sizes.
    let heading = chat_font(ui, HEADING_1);
    let body = chat_font(ui, TEXT_BASE);
    let style = ui.style_mut();
    // Headings and strong text: bold is applied by the viewer; the theme picks the color and size.
    style.text_styles.insert(egui::TextStyle::Heading, heading);
    style.text_styles.insert(egui::TextStyle::Body, body);
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, egui::FontId::monospace(TEXT_MONO));
    // Inline code carries a tag-like chip on the raised surface — ZCode's `markdown-inline-code`
    // is its `tag` color. egui paints that chip as an unrounded rect at the glyph's own row
    // height, so it can never be as soft as CSS's rounded span; keeping the tint low is what stops
    // a sentence of identifiers from reading as a row of filled blocks. Monospace plus the size
    // step already says "code", so the fill only needs to hint at the tag.
    style.visuals.code.bg_color = p.tint(p.text, p.panel, 0.05);
    style.visuals.extreme_bg_color = p.tint(p.text, p.bg, 0.10);
    // Links and block quotes: links take the accent and egui underlines them; quotes fall back to
    // the muted color.
    style.visuals.hyperlink_color = p.accent;
    style.visuals.weak_text_color = Some(p.muted);
    // Long resource names, hashes and inline code should stay inside the transcript width.
    style.wrap_mode = Some(egui::TextWrapMode::Wrap);
    // Reading text breathes more than interface chrome does: ZCode runs message prose at a 1.75
    // line height. The vendored viewer resolves this extra spacing into an explicit line height
    // on every run it emits (see `vendor/cm-backend/src/misc.rs`) — without that, egui never
    // applies it to `RichText` and an answer's lines sit at the font's tight default pitch.
    style.spacing.extra_text_line_spacing = TEXT_BASE * (LINE_HEIGHT_RATIO - 1.0);
    // The gap between paragraphs, list blocks and other top-level blocks.
    style.spacing.item_spacing.y = space::S;
}

/// One block of an assistant message: markdown prose the viewer renders, a pipe table or a code
/// block the page renders in its own style.
enum Block {
    Text(String),
    Table(MarkdownTable),
    Code(CodeBlock),
}

/// A fenced code block, rendered as a card of its own rather than by the markdown viewer: the
/// viewer's block is laid out inside whatever row it appears in, so an indented one lands on the
/// item's text and a top-level one carries none of the app's chrome. The card is the same one a
/// tool result uses, so code reads the same wherever it appears.
struct CodeBlock {
    /// The fence's info string, e.g. `json`: the syntax to highlight with. Empty for none.
    lang: String,
    /// The block's lines, without the fence markers.
    code: String,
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
///
/// A fenced block indented under a list item is lifted out too, de-indented, and sent on as a block
/// of its own: the viewer lays a list item's content out inside `horizontal_wrapped`, so a fence
/// left in place becomes a code widget inside that row and paints over the item's text.
fn split_blocks(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut prose = String::new();
    let mut lines = text.lines().peekable();

    let flush = |prose: &mut String, blocks: &mut Vec<Block>| {
        if !prose.trim().is_empty() {
            blocks.push(Block::Text(std::mem::take(prose)));
        }
    };

    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        // Fences: three or more backticks or tildes open a block (optionally with an info
        // string like ```rust), and a run of the same marker at least as long closes it.
        let c = trimmed.chars().next().unwrap_or(' ');
        let run = trimmed.chars().take_while(|&x| x == c).count();
        if (c == '`' || c == '~') && run >= 3 {
            let info = trimmed[run..].trim();
            if !info.contains(c) {
                // Every fence becomes a card of its own: the viewer's own block carries none of
                // the app's chrome, and a fence indented under a list item is laid out inside
                // that item's row, where it paints over the item's text.
                let mut code = String::new();
                let mut closed = false;
                for next in lines.by_ref() {
                    let next_trimmed = next.trim_start();
                    let next_indent = next.len() - next_trimmed.len();
                    let closed_run = next_trimmed.chars().take_while(|&x| x == c).count();
                    if closed_run >= run && next_trimmed[closed_run..].trim().is_empty() {
                        closed = true;
                        break;
                    }
                    // The block's own indent comes off with the fence's, so a nested block lines
                    // up the same as a top-level one.
                    let mut dedented = next.to_string();
                    dedented.drain(..next_indent.min(indent));
                    code.push_str(&dedented);
                    code.push('\n');
                }
                // An unterminated fence belongs to an answer still streaming: the card draws what
                // has arrived, and the closing line lands in it a frame later.
                let _ = closed;
                flush(&mut prose, &mut blocks);
                blocks.push(Block::Code(CodeBlock {
                    lang: info.to_string(),
                    code,
                }));
                continue;
            }
        }
        // A table starts at a line containing a pipe whose next line is a delimiter row.
        if line.contains('|') && lines.peek().is_some_and(|next| parse_aligns(next).is_some()) {
            let header = split_row(line);
            let aligns = parse_aligns(lines.next().expect("peeked")).expect("checked above");
            let mut rows = Vec::new();
            while let Some(row) = lines.peek() {
                if !row.contains('|') || row.trim_start().starts_with("```") || row.trim_start().starts_with("~~~") {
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

/// Renders one markdown block in its own full-width vertical segment. egui rounds widget
/// positions to physical pixels, and at a fractional points-per-point the rounding of a wrap
/// layout's cursor — which decides how much width the next element gets — moves with the scroll
/// offset. A block laid out in such a leftover row gets a different width, and with it a
/// different height, from one frame to the next, and the whole transcript below it jumps by
/// that block's height. A dedicated full-width segment pins every block's width, so its height
/// depends only on its content.
fn render_block_segment(ui: &mut egui::Ui, index: usize, render: impl FnOnce(&mut egui::Ui)) {
    let top = ui.cursor().top();
    let left = ui.cursor().left();
    let width = ui.available_width();
    // The child's bounds must reach past the viewport, unbounded below: the content ui's own
    // max_rect only extends to what the previous frame measured, and it moves with the scroll
    // offset — a block rendered beyond that moving bound would get a degenerate rect, measure
    // near-zero, and the transcript's height would collapse and recover frame by frame.
    let rect = egui::Rect::from_min_max(egui::pos2(left, top), egui::pos2(left + width, f32::INFINITY));
    let mut child = ui.new_child(egui::UiBuilder::new().id_salt(index).max_rect(rect));
    render(&mut child);
    // The parent moves on by the block's real height, taken from the child's own bounds, so
    // the content's measured height always includes every block, every frame.
    ui.advance_cursor_after_rect(child.min_rect());
}

fn fit_table_columns(preferred: &[f32], available: f32) -> Vec<f32> {
    let total: f32 = preferred.iter().sum();
    if total <= available {
        let extra = (available - total) / preferred.len() as f32;
        return preferred.iter().map(|width| width + extra).collect();
    }

    let minimum: f32 = preferred.iter().map(|width| width.min(TABLE_COLUMN_MIN)).sum();
    let flexible = total - minimum;
    let share = if flexible > 0.0 {
        ((available - minimum) / flexible).clamp(0.0, 1.0)
    } else {
        0.0
    };
    preferred
        .iter()
        .map(|&width| {
            let min = width.min(TABLE_COLUMN_MIN);
            min + (width - min) * share
        })
        .collect()
}

fn render_chat_table(parent: &mut egui::Ui, table: &MarkdownTable, bounds: egui::Rangef, p: &Palette) {
    let cell_pad = space::M;
    let preferred: Vec<f32> = (0..table.header.len())
        .map(|index| {
            let mut width = chat_table_cell_width(parent, &table.header[index], TableFont::Header);
            for row in &table.rows {
                let cell = &row[index];
                width = width.max(chat_table_cell_width(parent, cell, TableFont::from_cell(cell)));
            }
            (width + 2.0 * cell_pad).min(TABLE_COLUMN_MAX)
        })
        .collect();

    let frame = egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::L);
    let border_width = frame.total_margin().sum().x;
    let reading_column = parent.available_rect_before_wrap().x_range();
    let natural = preferred.iter().sum::<f32>() + border_width;
    let outer_width = reading_column.span().max(natural).min(bounds.span());
    if outer_width <= border_width {
        return;
    }
    let rightmost_left = (bounds.max - outer_width).max(bounds.min);
    let left = (reading_column.center() - outer_width / 2.0).clamp(bounds.min, rightmost_left);
    let available = outer_width - border_width;
    let widths = fit_table_columns(&preferred, available);
    let table_width = widths.iter().sum::<f32>().max(available);

    parent.add_space(space::XS);
    let top = parent.cursor().top();
    let rect = egui::Rect::from_min_max(egui::pos2(left, top), egui::pos2(left + outer_width, f32::INFINITY));
    let mut table_ui = parent.new_child(egui::UiBuilder::new().max_rect(rect));

    // A table wider than the column scrolls sideways. The app's scroll bars float with zero
    // dormant opacity, so a bar that is not hovered is invisible — which on a table reads as
    // clipped data. This one scope keeps its bar drawn, so the overflow is always announced.
    frame.show(&mut table_ui, |ui| {
        ui.set_width(available);
        ui.scope(|ui| {
            let scroll = &mut ui.style_mut().spacing.scroll;
            scroll.floating_allocated_width = scroll.bar_width;
            scroll.dormant_handle_opacity = 0.55;
            scroll.dormant_background_opacity = 0.10;
            egui::ScrollArea::horizontal()
                .id_salt("ai-chat-table-x")
                .content_margin(egui::Margin::ZERO)
                .auto_shrink([false, true])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    ui.set_width(table_width);
                    // The rows are laid out by hand — every cell in an exact-size child of known
                    // bounds — rather than by egui_extras' TableBuilder. That one skips rows
                    // outside the visible clip range even with virtual scrolling off, so a table
                    // inside the transcript's own scroll area would allocate only its visible
                    // rows, and the transcript's measured height would collapse and recover as the
                    // table crossed the viewport edge — which the scroll position then rode like a
                    // spring.
                    let left = ui.cursor().left();
                    let top = ui.cursor().top();
                    let mut offsets: Vec<f32> = Vec::with_capacity(widths.len());
                    let mut x = 0.0;
                    for width in &widths {
                        offsets.push(x);
                        x += width;
                    }
                    let row = |ui: &mut egui::Ui, top: f32, cells: &[String], header: bool| {
                        // Measure and paint the same wrapped galleys, including wrapped headers.
                        let mut height = if header { size::TABLE_HEADER } else { size::TABLE_ROW };
                        let cells: Vec<_> = cells
                            .iter()
                            .zip(&widths)
                            .map(|(cell, width)| {
                                let font = if header {
                                    TableFont::Header
                                } else {
                                    TableFont::from_cell(cell)
                                };
                                let wrap_width = (width - 2.0 * cell_pad).max(1.0);
                                let color = if header { p.muted } else { p.text };
                                let galley =
                                    ui.painter()
                                        .layout(chat_table_text(cell), font.font(ui), color, wrap_width);
                                height = height.max(galley.size().y + 2.0 * space::S);
                                (font, wrap_width, galley)
                            })
                            .collect();
                        for (index, (font, width, galley)) in cells.into_iter().enumerate() {
                            let cell_rect = egui::Rect::from_min_size(
                                egui::pos2(left + offsets[index] + cell_pad, top),
                                egui::vec2(width, height),
                            );
                            let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(cell_rect));
                            chat_table_cell(&mut cell_ui, galley, table.aligns[index], font, p);
                        }
                        ui.advance_cursor_after_rect(egui::Rect::from_min_size(
                            egui::pos2(left, top),
                            egui::vec2(table_width, height),
                        ));
                        height
                    };

                    // ZCode's table: a border under every row and none under the last, the header
                    // in the weakest text color, and no vertical rules at all.
                    let header_height = row(ui, top, &table.header, true);
                    ui.painter().hline(
                        left..=left + table_width,
                        top + header_height - 1.0,
                        Stroke::new(1.0, p.border),
                    );
                    let mut y = top + header_height;
                    for (row_index, cells) in table.rows.iter().enumerate() {
                        let last = row_index + 1 == table.rows.len();
                        y += row(ui, y, cells, false);
                        if !last {
                            ui.painter()
                                .hline(left..=left + table_width, y - 1.0, Stroke::new(1.0, p.border));
                        }
                    }
                });
        });
    });
    // Reserve the table's height without widening the prose layout that contains it.
    parent.advance_cursor_after_rect(egui::Rect::from_min_max(
        egui::pos2(reading_column.min, top),
        egui::pos2(reading_column.max, table_ui.min_rect().bottom()),
    ));
    parent.add_space(space::XS);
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

    fn font(&self, ui: &egui::Ui) -> egui::FontId {
        match self {
            Self::Header => chat_font(ui, TEXT_CAPTION),
            Self::Body => chat_font(ui, TEXT_BASE),
            Self::Code => egui::FontId::monospace(TEXT_SM),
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

/// The width of the rendered text before wrapping, excluding cell padding.
fn chat_table_cell_width(ui: &egui::Ui, text: &str, font: TableFont) -> f32 {
    ui.painter()
        .layout_no_wrap(chat_table_text(text), font.font(ui), egui::Color32::WHITE)
        .rect
        .width()
}

/// One table cell: a plain header label, or a body cell where a whole-cell `` `code` `` span
/// renders as a monospace chip and everything else as plain text. Labels wrap, since the row
/// heights already account for the columns they land in.
fn chat_table_cell(ui: &mut egui::Ui, galley: Arc<egui::Galley>, align: Align, font: TableFont, p: &Palette) {
    let layout = match align {
        Align::RIGHT => Layout::right_to_left(Align::Center),
        Align::Center => Layout::left_to_right(Align::Center).with_main_align(Align::Center),
        _ => Layout::left_to_right(Align::Center),
    };
    ui.with_layout(layout, |ui| {
        if font == TableFont::Code {
            // The chip hugs its text: painted behind the finished label at the label's own height
            // plus a little padding, not stretched to the cell. A whole-cell `code` span is a tag
            // on the value, and a fill the height of the row reads as a selected cell.
            let fill = p.tint(p.text, p.panel, 0.07);
            let background = ui.painter().add(egui::Shape::Noop);
            let label = ui.add(egui::Label::new(galley));
            let chip = egui::Rect::from_min_max(
                label.rect.min - egui::vec2(4.0, 1.0),
                label.rect.max + egui::vec2(4.0, 1.0),
            );
            ui.painter().set(
                background,
                egui::Shape::rect_filled(chip, egui::CornerRadius::same(radius::S), fill),
            );
        } else {
            ui.add(egui::Label::new(galley));
        }
    });
}

/// One transcript line: the user's prompt as a rounded bubble on the right, the assistant's
/// answer as flat markdown straight on the transcript surface, and each tool call as one quiet
/// summary row that expands to its body card. The turn boundary is carried by alignment and
/// spacing — no speaker labels.
fn render_message(ui: &mut egui::Ui, index: usize, message: &ChatMessage, render: &mut Render<'_>) {
    let Render {
        card_width,
        table_bounds,
        caches,
        cache_order,
        textures,
        checking,
        expanded,
        todos,
        exploring,
        last_assistant,
        last_user,
        idle,
        p,
        clicked,
        asked,
    } = render;
    let card_width = *card_width;
    let table_bounds = *table_bounds;
    match message.role {
        Role::User => {
            // The user's prompt is the turn boundary: a distinct neutral bubble on the right —
            // never a status or accent color. ZCode's treatment: a `surface` fill, a hairline
            // border, and a `rounded-xl` shell whose top-right corner is squared off as the "this
            // is the question" tail. A little extra air above it, so question and answer read as
            // separate blocks.
            ui.add_space(space::S);
            let top = ui.cursor().top();
            ui.with_layout(Layout::top_down(Align::Max), |ui| {
                // ZCode's bubble: `rounded-xl` with the top-right corner pulled in to `rounded-sm`,
                // which reads as the bubble's tail pointing back at the composer.
                let mut corner = egui::CornerRadius::same(radius::L);
                corner.ne = radius::S;
                egui::Frame::new()
                    .fill(p.tint(p.text, p.bg, 0.06))
                    .corner_radius(corner)
                    .inner_margin(margin_xy(space::L, space::M))
                    .show(ui, |ui| {
                        ui.set_max_width((card_width * 0.78).min(USER_BUBBLE_MAX));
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
                        ui.add(egui::Label::new(RichText::new(&message.text).size(TEXT_BASE).color(p.text)).wrap());
                    });
            });
            // On the last question, a quiet Edit action under the bubble: it goes back into the
            // composer with the exchange dropped, for a rewritten send. Its space is held open
            // like the answer's bar, so hovering never moves the transcript.
            let band = message_band(ui, top);
            let last = *last_user == Some(index);
            hover_action_row(ui, band, last && *idle, last, Align::Max, |ui| {
                if ui.add(super::Button::new("Edit", p)).clicked() {
                    asked.push(TranscriptAction::Edit(index));
                }
            });
        }
        Role::Assistant => {
            // The assistant's answer stays on the regular transcript surface — no card, no
            // border, no label; the markdown itself is the presentation. It breathes away from
            // the tool rows above it like the user's prompt does.
            ui.add_space(space::S);
            let top = ui.cursor().top();
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                ui.set_max_width(card_width.max(240.0));
                // The message index separates widget state even when texts share a markdown cache.
                let key = text_key(&message.text);
                if let Some(reasoning) = &message.reasoning
                    && !reasoning.trim().is_empty()
                {
                    // The reasoning row needs its own key. `key` hashes the answer's text, and a
                    // turn that only reasoned — no prose, just a tool call — has an empty text:
                    // two such turns hash the same, so their rows registered one widget id and
                    // egui flagged the second as a duplicate (the red "Second use of widget ID"
                    // box). The index makes the key unique within the transcript; the reasoning
                    // text keeps it stable across a reordering-free reload.
                    let reasoning_key = reasoning_key(index, reasoning);
                    reasoning_block(ui, reasoning, reasoning_key, expanded, p);
                }
                markdown_theme(ui, p);
                ui.push_id(("ai-chat-markdown", index, key), |ui| {
                    // Pipe tables are pulled out of the markdown and rendered by [`render_chat_table`]
                    // in the app's own table style; the viewer gets the prose between them.
                    for (index, block) in split_blocks(&message.text).into_iter().enumerate() {
                        render_block_segment(ui, index, |ui| match block {
                            Block::Text(text) => {
                                // The cache is keyed by the block, not its index alone, so a
                                // trimmed or reloaded transcript can never bind a layout to the
                                // wrong message. It stores no layout of its own — plain `show`
                                // keeps only scroll and link-hook state — so a stable width is
                                // all it needs to stay valid.
                                let block_key = text_key(&format!("{index}\u{1}{text}"));
                                // The same age-order cap the texture cache applies: the oldest
                                // layout state goes when a new block first renders.
                                if !caches.contains_key(&block_key) {
                                    cache_order.push_back(block_key);
                                    while cache_order.len() > MARKDOWN_CACHE_MAX {
                                        let Some(oldest) = cache_order.pop_front() else {
                                            break;
                                        };
                                        caches.remove(&oldest);
                                    }
                                }
                                let cache = caches.entry(block_key).or_default();
                                egui_commonmark::CommonMarkViewer::new().show(ui, cache, &text);
                            }
                            Block::Table(table) => {
                                render_chat_table(ui, &table, table_bounds, p);
                            }
                            Block::Code(block) => code_card(ui, &block, p),
                        });
                    }
                });
                // The usage footer: what the turn cost, in the smallest type on the page, set off
                // from the answer's last paragraph so it reads as metadata rather than prose.
                if let Some(usage) = &message.usage {
                    ui.add_space(space::XS);
                    ui.label(
                        RichText::new(format!(
                            "{} in · {} out",
                            k_tokens(usage.input_tokens),
                            k_tokens(usage.output_tokens)
                        ))
                        .size(TEXT_XS)
                        .color(p.muted),
                    );
                }
            });
            // On the last answer, quiet Copy and Retry actions under it: the transcript keeps
            // its full text either way; retry re-sends the question above it. The row's space is
            // held open whether or not the bar shows, and at its full button height, so hovering
            // the answer never moves the transcript.
            let band = message_band(ui, top);
            let last = *last_assistant == Some(index);
            hover_action_row(ui, band, last && *idle, true, Align::Min, |ui| {
                if ui.add(super::Button::new("Copy", p)).clicked() {
                    super::copy(ui.ctx(), message.text.clone(), "answer");
                }
                if ui.add(super::Button::new("Retry", p)).clicked()
                    && let Some(user_index) = *last_user
                {
                    asked.push(TranscriptAction::Retry(user_index));
                }
            });
        }
        Role::Tool => {
            let Some(call) = &message.call else { return };
            // The assistant's activity, kept deliberately quiet: one flat summary row on the
            // transcript surface — no card — that brightens under the pointer and expands to a
            // body card. Only a write waiting for the user grows buttons.
            ui.add_space(space::XXS);
            let running = message.ok.is_none() && !message.pending && !message.denied;
            let time = ui.input(|i| i.time) as f32;
            // The label breathes between the muted and the full foreground while the call runs;
            // a two-tone sweep, so movement is visible without a spinner in every row.
            let label_color = if running {
                p.tint(p.text, p.muted, 0.30 + 0.50 * ((time * 2.4).sin() * 0.5 + 0.5))
            } else {
                p.muted
            };
            let has_body = !message.text.trim().is_empty();
            let open = expanded.entry(call.id.clone()).or_insert(false);
            // The hover fill must go under the row's text, so it is reserved before the row is
            // laid out and painted into once the pointer position is known.
            let fill_idx = ui.painter().add(egui::Shape::Noop);
            let summary = row_summary(message, call, todos);
            let status = row_status(message, call, exploring, checking, label_color, p);
            // The status and the chevron are what the row has to keep whole, so their width is
            // measured first and the summary takes only what is left. Truncating the summary
            // against the full row width let a long one — an explore goal, typically — push the
            // status, and with it the failure reason, off the column's right edge.
            let status_w = status.as_ref().map_or(0.0, |status| {
                ui.painter()
                    .layout_no_wrap(status.text.clone(), chat_font(ui, TEXT_CAPTION), egui::Color32::WHITE)
                    .size()
                    .x
                    + space::S
            });
            let chevron_w = if has_body { 16.0 + space::S } else { 0.0 };
            let summary_room = (ui.available_width() - status_w - chevron_w - 3.0 * space::S).max(48.0);
            let row_rect = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    ui.add_space(space::S);
                    super::glyph::show(ui, tool_icon(&call.name), glyph::SIZE, label_color);
                    // The category is the row's own label; a summary that already opens with it would
                    // say it twice ("List  List Deployment.apps objects"), so only the summary shows.
                    if !leads_with_category(&summary, call) {
                        ui.label(
                            RichText::new(tool_category(&call.name))
                                .size(TEXT_BASE)
                                .color(label_color),
                        );
                    }
                    // The summary takes its natural width, capped at what the status and chevron
                    // leave — so a short one stays tight against the category and a long one ends
                    // where the status begins instead of pushing it off the row.
                    if !summary.is_empty() {
                        let label = ui
                            .scope(|ui| {
                                ui.set_max_width(summary_room);
                                ui.add(
                                    egui::Label::new(RichText::new(&summary).size(TEXT_BASE).color(label_color))
                                        .truncate()
                                        .wrap_mode(egui::TextWrapMode::Truncate),
                                )
                            })
                            .inner;
                        label.on_hover_text(&summary);
                    }
                    if let Some(status) = status {
                        if status.spinner {
                            ui.add(egui::Spinner::new().size(11.0).color(p.muted));
                        }
                        ui.add(egui::Label::new(
                            RichText::new(status.text.clone())
                                .size(TEXT_CAPTION)
                                .color(status.color),
                        ))
                        .on_hover_text(status.tooltip);
                    }
                    // Room for the chevron, painted in after the row's hover state is known.
                    if has_body {
                        ui.allocate_exact_size(egui::vec2(16.0, row_height()), egui::Sense::hover());
                    }
                })
                .response
                .rect;
            // The band is the row's own rect, not `top..ui.cursor().top()`: the cursor has already
            // moved past the item spacing that follows the row, so that band is a whole gap taller
            // than the row and its fill sits low — which reads as the glyph and label being pushed
            // up inside the highlight rather than centred in it.
            let band = egui::Rect::from_min_max(
                egui::pos2(ui.min_rect().left(), row_rect.top() - space::XXS),
                egui::pos2(ui.min_rect().right(), row_rect.bottom()),
            );
            let row = ui.interact(
                band,
                egui::Id::unique(("ai-chat-tool-row", &call.id)),
                egui::Sense::click(),
            );
            // Only a row that opens a result card is a link; a call with no body stays a plain
            // summary. The hand is set here, after the row's labels were registered, because a
            // selectable label claims the text cursor as it registers and would otherwise win
            // over the row's own cursor.
            if has_body && row.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if row.hovered() {
                ui.painter().set(
                    fill_idx,
                    egui::Shape::rect_filled(band, egui::CornerRadius::same(radius::M), p.hover()),
                );
            }
            if has_body && (row.hovered() || *open) {
                let chevron = if *open {
                    super::Icon::ChevronUp
                } else {
                    super::Icon::ChevronDown
                };
                chevron.paint(
                    ui.painter(),
                    egui::pos2(band.right() - space::M - 5.0, band.center().y),
                    10.0,
                    if row.hovered() { p.text } else { p.muted },
                );
            }
            if has_body && row.clicked() {
                *open = !*open;
            }
            // The plan card renders its checklist right under the row, always from the latest
            // state, so it updates live as the model rewrites the plan.
            if call.name == "todo_write" && message.ok == Some(true) {
                todo_checklist(ui, todos, p);
            }
            if *open && has_body {
                result_card(ui, message, call, p);
                // The expanded body ends a little clear of the next row, so the card reads as this
                // call's detail rather than as the beginning of what follows.
                ui.add_space(space::S);
            }
            if message.pending && !checking.contains(&call.id) {
                approval_card(ui, message, call, clicked, p);
            }
        }
    }
}

/// The band one message's render covered, for its hover interactions: the full content width
/// from the line's top to the cursor where the render ended.
fn message_band(ui: &egui::Ui, top: f32) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(ui.min_rect().left(), top),
        egui::pos2(ui.min_rect().right(), ui.cursor().top()),
    )
}

/// The height held open under a message for its hover action bar, shown or not. It is the
/// buttons' own height ([`size::CONTROL`]): reserving less than they need made the message grow
/// the moment the bar appeared, and with the transcript following its tail that pushed every line
/// above it up by the difference — the jolt this reservation exists to prevent.
const ACTION_ROW_RESERVED: f32 = size::CONTROL;
/// How tall the floating action row under the last question is, riding mostly on the spacing
/// that already follows the bubble.
const ACTION_ROW_OVERLAY: f32 = size::CONTROL;
/// How far the floating row rides up onto the bubble's own bottom edge.
const ACTION_ROW_OVERLAP: f32 = 2.0;

/// Draws the hover action bar under a message (`Align::Max` puts the buttons on the right, under
/// a right-aligned bubble). With `reserve`, the row's height is held open in the flow whether or
/// not the buttons show: a bar that only grew while hovered pushed the transcript down, dropped
/// the pointer out of the band, hid itself again, and flickered for as long as it sat near the
/// message's bottom edge. Reserving is only paid where a bar can actually appear — the last
/// answer at the transcript's tail; everywhere else the bar floats over the spacing that already
/// follows the message, so ordinary gaps between messages stay tight. The hover zone covers the
/// bar too: a pointer resting on the buttons has not left the message.
fn hover_action_row(
    ui: &mut egui::Ui,
    band: egui::Rect,
    visible: bool,
    reserve: bool,
    align: Align,
    buttons: impl FnOnce(&mut egui::Ui),
) {
    let height = if reserve {
        ACTION_ROW_RESERVED
    } else {
        ACTION_ROW_OVERLAY
    };
    let row_rect = egui::Rect::from_min_size(
        egui::pos2(
            band.left(),
            band.bottom() - if reserve { 0.0 } else { ACTION_ROW_OVERLAP },
        ),
        egui::vec2(band.width(), height),
    );
    // The zone is hit-tested geometrically, not through [`egui::Ui::interact`]: the bar's own
    // buttons are drawn on top of the zone, and egui only marks a hover-only widget hovered
    // when it sits above the top-most interactive widget under the pointer (see egui's
    // interaction snapshot). A pointer resting on a button would therefore drop the zone's
    // hover, hide the bar, reveal it again under the pointer, and flicker forever.
    let hovered = ui.rect_contains_pointer(band.union(row_rect));
    if reserve {
        ui.allocate_space(egui::vec2(band.width(), ACTION_ROW_RESERVED));
    }
    if visible && hovered {
        let draw = |ui: &mut egui::Ui| {
            let layout = match align {
                Align::Max => Layout::right_to_left(Align::Center),
                _ => Layout::left_to_right(Align::Center),
            };
            ui.with_layout(layout, |ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                // The buttons sit a step in from the band's edge, not flush against it.
                ui.add_space(space::S);
                buttons(ui);
            });
        };
        if reserve {
            ui.scope_builder(egui::UiBuilder::new().max_rect(row_rect), draw);
        } else {
            // The floating bar borrows a child ui at its rect but never hands the child's
            // bounds back to the parent's layout: its own appearance must not shift anything.
            let mut row = ui.new_child(egui::UiBuilder::new().max_rect(row_rect));
            draw(&mut row);
        }
    }
}

/// The status the end of a tool row carries: the word (or reason) that says how the call ended,
/// with the color it is drawn in. `None` when the row has nothing to add.
struct RowStatus {
    text: String,
    color: Color32,
    /// A still-running precheck draws a spinner before the text.
    spinner: bool,
    /// What the pointer shows over the status, when it says more than the text does.
    tooltip: String,
}

/// The status a tool row ends with, in the order the states matter: a waiting write, a refusal, a
/// live explorer round, then the outcome. Shared by the row's layout and the row's paint.
fn row_status(
    message: &ChatMessage,
    call: &ToolCall,
    exploring: &[(ToolCall, Arc<AtomicUsize>, Task<ToolOutcome>)],
    checking: &[String],
    label_color: Color32,
    p: &Palette,
) -> Option<RowStatus> {
    let status = |text: String, color: Color32| {
        Some(RowStatus {
            text,
            color,
            spinner: false,
            tooltip: tooltip_body(&message.text),
        })
    };
    if message.pending && checking.contains(&call.id) {
        // The RBAC precheck is still in flight; hold the buttons until it answers.
        return Some(RowStatus {
            text: "Checking permissions…".into(),
            color: p.muted,
            spinner: true,
            tooltip: String::new(),
        });
    }
    if message.pending {
        return status("Needs approval".into(), p.warning);
    }
    if message.denied {
        return status("Denied by RBAC".into(), p.error.gamma_multiply(0.8));
    }
    if call.name == "explore" && message.ok.is_none() {
        // The dispatch reports its round as it sweeps; the counter reads live. The cap is the
        // explorer's own, so the line tracks it if it ever moves.
        let round = exploring
            .iter()
            .find(|(waiting, _, _)| waiting.id == call.id)
            .map_or(1, |(_, progress, _)| progress.load(Ordering::Relaxed) + 1);
        return status(
            format!(
                "Exploring… (round {round}/{})",
                crate::ai::tools::EXPLORE_MAX_ITERATIONS
            ),
            label_color,
        );
    }
    match message.ok {
        None => status("Running…".into(), label_color),
        Some(true) => status("Done".into(), p.ok.gamma_multiply(0.7)),
        // The reason goes in the tooltip, not the row: a provider failure is a sentence, and a
        // sentence in the row would push everything else off it. This matches ZCode, where the
        // summary row carries a short state and the detail lives in the expanded body.
        Some(false) => status("Failed".into(), p.error.gamma_multiply(0.8)),
    }
}

/// The height of one tool row's reserved chevron slot.
fn row_height() -> f32 {
    18.0
}

/// The row's one-line summary. The registry's summaries are already one line for every tool
/// except the two the chat owns: the plan tool reports from the latest checklist, and the
/// explorer's brief is shown instead of an argument dump.
fn row_summary(message: &ChatMessage, call: &ToolCall, todos: &[Todo]) -> String {
    match call.name.as_str() {
        "todo_write" => {
            if message.ok == Some(true) {
                plan_summary(todos)
            } else {
                "Writing the plan".into()
            }
        }
        "explore" => cap(call.arguments["prompt"].as_str().unwrap_or_default(), 80),
        _ => message.summary.clone(),
    }
}

/// Whether a summary already opens with the row's category, so the row does not say it twice.
/// A registry summary reads "List Deployment.apps objects" and the row's own label is "List", so
/// showing both produced "List  List Deployment.apps objects". The summary is left exactly as the
/// registry wrote it — "Plan updated: 2 pending" keeps its wording, since only the leading
/// duplicate is what the row drops.
fn leads_with_category(summary: &str, call: &ToolCall) -> bool {
    let category = tool_category(&call.name);
    let rest = summary.trim_start();
    rest.get(..category.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(category))
        && rest[category.len()..].starts_with(char::is_whitespace)
}

/// The category label a tool's row carries, derived from its name — the compact vocabulary the
/// transcript scans by.
fn tool_category(name: &str) -> &'static str {
    match name {
        "list_clusters" | "list_kinds" | "list_resources" | "list_helm_releases" => "List",
        "get_resource" => "Read",
        "get_pod_logs" => "Logs",
        "get_events" => "Events",
        "get_metrics" => "Metrics",
        "query_traffic" => "Traffic",
        "service_map" => "Service map",
        "get_helm_release" | "helm_rollback" | "helm_uninstall" => "Helm",
        "istio_status" => "Istio",
        "find_references" => "References",
        "can_i" => "Permissions",
        "todo_write" => "Plan",
        "explore" => "Explore",
        "scale" => "Scale",
        "restart" => "Restart",
        "delete" => "Delete",
        "patch" => "Patch",
        "apply_yaml" => "Apply",
        "cordon" | "uncordon" | "drain" => "Node",
        "suspend_cronjob" | "trigger_cronjob" => "CronJob",
        "exec_pod" => "Exec",
        "open_port_forward" => "Forward",
        _ => "Tool",
    }
}

/// The glyph before a tool row's category label, drawn from the app's own icon set — no icon
/// dependency is added for these.
fn tool_icon(name: &str) -> super::Icon {
    match name {
        "list_clusters" | "list_kinds" | "list_resources" | "list_helm_releases" => super::Icon::Grid,
        "get_resource" | "explore" | "find_references" => super::Icon::Search,
        "istio_status" => super::Icon::Istio,
        "get_pod_logs" | "exec_pod" => super::Icon::Terminal,
        "get_events" | "get_metrics" => super::Icon::Pulse,
        "query_traffic" | "service_map" | "open_port_forward" => super::Icon::Network,
        "get_helm_release" | "helm_rollback" | "helm_uninstall" => super::Icon::Helm,
        "can_i" => super::Icon::Shield,
        "todo_write" => super::Icon::Check,
        "scale" => super::Icon::Scale,
        "restart" => super::Icon::Reload,
        "delete" => super::Icon::Trash,
        "patch" | "apply_yaml" => super::Icon::Edit,
        "cordon" | "uncordon" | "drain" => super::Icon::Drain,
        "suspend_cronjob" | "trigger_cronjob" => super::Icon::Play,
        _ => super::Icon::Sliders,
    }
}

/// The height of the "Thought process" trigger row, and the band its hover fill covers.
const REASONING_ROW: f32 = 26.0;

/// The model's reasoning, collapsed to one quiet row; expanding shows the raw trace in the
/// left-rail indent — a step in from the margin behind a vertical line — capped and scrollable.
fn reasoning_block(ui: &mut egui::Ui, reasoning: &str, key: u64, expanded: &mut HashMap<String, bool>, p: &Palette) {
    let open = expanded.entry(format!("reason:{key}")).or_insert(false);
    // The trigger is one exact-height row, allocated before anything is drawn in it. A
    // `ui.horizontal` that grew to the row height after its children were placed left the glyph
    // and label sitting at the row's top, and the band measured from `cursor().top()` carried the
    // item spacing that follows the row — so the hover fill hung a gap below the text and the row
    // read as top-aligned. One rect for the hit area, the fill and the layout centres all three.
    let (band, row) = ui.allocate_exact_size(egui::vec2(ui.available_width(), REASONING_ROW), egui::Sense::click());
    let hovered = row.hovered();
    let color = if hovered || *open { p.text } else { p.muted };
    if hovered {
        ui.painter()
            .rect_filled(band, egui::CornerRadius::same(radius::S), p.hover());
    }
    let mut content = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(band)
            .layout(Layout::left_to_right(Align::Center)),
    );
    content.spacing_mut().item_spacing.x = space::S;
    content.add_space(space::S);
    super::glyph::show(&mut content, super::Icon::Sparkle, glyph::SIZE_S, color);
    content.add(egui::Label::new(RichText::new("Thought process").size(TEXT_BASE).color(color)).selectable(false));
    // The hand is set after the label is drawn: a selectable label asks for the text cursor as it
    // registers, so setting it before would leave the I-beam over the words and the hand only on
    // the empty part of the row.
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if hovered || *open {
        let chevron = if *open {
            super::Icon::ChevronUp
        } else {
            super::Icon::ChevronDown
        };
        chevron.paint(
            ui.painter(),
            egui::pos2(band.right() - space::M - 5.0, band.center().y),
            10.0,
            color,
        );
    }
    if row.clicked() {
        *open = !*open;
    }
    if !*open {
        return;
    }
    ui.horizontal(|ui| {
        ui.add_space(space::S);
        // The indent line runs the full height of the trace, whatever the scroll shows.
        let left = ui.cursor().left();
        let top = ui.cursor().top();
        egui::ScrollArea::vertical()
            .id_salt(egui::Id::unique(("ai-chat-reasoning", key)))
            .max_height(180.0)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add_space(14.0);
                ui.add(egui::Label::new(RichText::new(reasoning).size(TEXT_CAPTION).color(p.muted)).wrap());
            });
        let bottom = ui.cursor().top();
        ui.painter()
            .vline(left + 7.0, top..=bottom.max(top), Stroke::new(1.0, p.border));
    });
    // A little air under the open trace, so it does not run into whatever follows.
    ui.add_space(space::S);
}

/// The approval card of a write tool waiting for the user's decision: a warning-tinted card with
/// the summary line, the tool's risk chip, the arguments' compact preview, and the scopes the
/// user can grant — this call, this tool for the session, this tool for every session, or a
/// refusal. A destructive call says so above the buttons, so the strength of the confirm line
/// matches what the call can take away.
fn approval_card(
    ui: &mut egui::Ui,
    message: &ChatMessage,
    call: &ToolCall,
    clicked: &mut Vec<(Choice, ToolCall)>,
    p: &Palette,
) {
    let def = crate::ai::tools::tool(&call.name);
    egui::Frame::new()
        .fill(p.tint(p.warning, p.card, 0.10))
        .stroke(Stroke::new(1.0, p.tint(p.warning, p.card, 0.45)))
        .corner_radius(egui::CornerRadius::same(radius::L))
        .inner_margin(margin(space::M))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = space::S;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                ui.add(
                    egui::Label::new(RichText::new(&message.summary).size(TEXT_BASE).semibold().color(p.text)).wrap(),
                );
                // The registry's risk rides the card, so the decision is made with the
                // severity in view rather than by the tool name alone; Low shows no chip,
                // which is itself the signal that nothing beyond an ordinary write is asked.
                match def.as_ref().map(|def| def.risk) {
                    Some(Risk::Critical) => risk_chip(ui, "Critical risk", p.warning),
                    Some(Risk::High) => risk_chip(ui, "High risk", p.warning),
                    Some(Risk::Medium) => risk_chip(ui, "Medium risk", p.muted),
                    Some(Risk::Low) | None => {}
                }
            });
            ui.label(RichText::new(&call.name).monospace().size(TEXT_SM).color(p.muted));
            let preview = cap(
                &serde_json::to_string_pretty(&call.arguments).unwrap_or_default(),
                ARGS_PREVIEW_CAP,
            );
            egui::ScrollArea::vertical()
                .id_salt(egui::Id::unique(("ai-chat-args", &call.id)))
                .max_height(96.0)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(preview).monospace().size(TEXT_SM).color(p.muted)).wrap());
                });
            if def.as_ref().is_some_and(|def| def.destructive) {
                ui.label(
                    RichText::new("This destructive action needs your approval.")
                        .size(TEXT_SM)
                        .color(p.warning),
                );
            }
            ui.add_space(space::XS);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                if ui.add(super::Button::new("Allow once", p).primary()).clicked() {
                    clicked.push((Choice::Once, call.clone()));
                }
                if ui.add(super::Button::new("Always (this session)", p)).clicked() {
                    clicked.push((Choice::Session, call.clone()));
                }
                if ui.add(super::Button::new("Always allow", p)).clicked() {
                    clicked.push((Choice::Always, call.clone()));
                }
                if ui.add(super::Button::new("Deny", p).danger()).clicked() {
                    clicked.push((Choice::Deny, call.clone()));
                }
            });
        });
}

/// One small chip on the approval card: a tinted rounded label in the given color, quiet enough
/// to sit on the summary line without competing with it.
fn risk_chip(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.14))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.4)))
        .corner_radius(egui::CornerRadius::same(radius::S))
        .inner_margin(margin_xy(6.0, 1.0))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(TEXT_XS).color(color));
        });
}

/// The `todo_write` card's body: the current plan as a checklist, always read from the latest
/// state, so the card updates live as the model rewrites the plan. One glyph per status — the
/// half for the item being worked, the check for the done ones — and the priority as a colored
/// chip on the right.
fn todo_checklist(ui: &mut egui::Ui, todos: &[Todo], p: &Palette) {
    if todos.is_empty() {
        return;
    }
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(radius::L))
        .inner_margin(margin(space::M))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = space::XS;
            for todo in todos {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    match todo.status {
                        TodoStatus::InProgress => {
                            ui.add(egui::Spinner::new().size(11.0).color(p.accent));
                        }
                        TodoStatus::Completed => {
                            ui.label(RichText::new("✓").size(TEXT_SM).color(p.ok.gamma_multiply(0.7)));
                        }
                        TodoStatus::Pending => {
                            ui.label(RichText::new("○").size(TEXT_SM).color(p.muted));
                        }
                    }
                    let color = if todo.status == TodoStatus::Completed {
                        p.muted
                    } else {
                        p.text
                    };
                    ui.add(egui::Label::new(RichText::new(&todo.content).size(TEXT_BASE).color(color)).wrap());
                    if todo.priority == crate::ai::agent::TodoPriority::High {
                        ui.label(RichText::new("high").size(TEXT_XS).color(p.warning));
                    } else if todo.priority == crate::ai::agent::TodoPriority::Low {
                        ui.label(RichText::new("low").size(TEXT_XS).color(p.muted));
                    }
                });
            }
        });
}

/// Whether this call's body renders as diff-ish lines: the two tools whose arguments are the
/// change itself.
fn is_diff_tool(call: &ToolCall) -> bool {
    call.name == "patch" || call.name == "apply_yaml"
}

/// The patch or YAML the call's arguments carry, for the diff-ish rendering.
fn diff_text(call: &ToolCall) -> String {
    if call.name == "patch" {
        serde_json::to_string_pretty(&call.arguments["patch"]).unwrap_or_default()
    } else {
        call.arguments["yaml"].as_str().unwrap_or_default().to_string()
    }
}

/// One diff-ish line: a +, a − or context, decided by the line's leading character.
fn diff_lines(text: &str) -> Vec<(char, String)> {
    text.lines()
        .map(|line| {
            let mark = if line.trim_start().starts_with('+') {
                '+'
            } else if line.trim_start().starts_with('-') {
                '-'
            } else {
                ' '
            };
            (mark, line.to_string())
        })
        .collect()
}

/// An expanded tool row's body: a rounded card with a hairline border holding the result in
/// monospace behind a scroll cap, a copy button — and for `patch`/`apply_yaml`, the arguments'
/// patch or YAML as diff-ish lines with a +/− badge instead of the raw body.
fn result_card(ui: &mut egui::Ui, message: &ChatMessage, call: &ToolCall, p: &Palette) {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(radius::L))
        .inner_margin(margin(space::M))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = space::S;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                match diff_counts(call) {
                    Some((added, removed)) => {
                        ui.label(RichText::new(format!("+{added}")).monospace().size(TEXT_SM).color(p.ok));
                        ui.label(
                            RichText::new(format!("−{removed}"))
                                .monospace()
                                .size(TEXT_SM)
                                .color(p.error),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new("RESULT")
                                .size(TEXT_XS)
                                .extra_letter_spacing(0.4)
                                .color(p.muted),
                        );
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(super::Button::new("", p).icon(super::Icon::Copy).name("Copy result"))
                        .on_hover_text("Copy result")
                        .clicked()
                    {
                        super::copy(ui.ctx(), message.text.clone(), "result");
                    }
                });
            });
            // The body scrolls only when it outgrows [`RESULT_BODY_MAX`]. The area is told not to
            // shrink horizontally, so it fills the card instead of hugging a short line: a shrunk
            // area puts its scroll bar somewhere in the middle of the card rather than at its edge.
            egui::ScrollArea::vertical()
                .id_salt(egui::Id::unique(("ai-chat-result", &call.id)))
                .auto_shrink([false, true])
                .max_height(RESULT_BODY_MAX)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if is_diff_tool(call) {
                        for (mark, line) in diff_lines(&diff_text(call)) {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = space::XXS;
                                let (glyph, color) = match mark {
                                    '+' => ("+", p.ok),
                                    '-' => ("−", p.error),
                                    _ => (" ", p.muted),
                                };
                                ui.label(RichText::new(glyph).monospace().size(TEXT_MONO).color(color));
                                ui.add(
                                    egui::Label::new(RichText::new(line).monospace().size(TEXT_MONO).color(p.text))
                                        .wrap(),
                                );
                            });
                        }
                    } else {
                        code_text(ui, &message.text, "", p);
                    }
                });
        });
}

/// A code body as the transcript shows it: monospaced, wrapped to the card, highlighted by the
/// fence's language when it has one. Shared by the result card and the answer's own code blocks so
/// the two always read alike.
fn code_text(ui: &mut egui::Ui, code: &str, lang: &str, p: &Palette) {
    let code = code.trim_end_matches('\n');
    if lang.is_empty() {
        ui.add(egui::Label::new(RichText::new(code).monospace().size(TEXT_MONO).color(p.text)).wrap());
        return;
    }
    // egui_extras memoizes the highlight per (code, language, theme), so this is cheap per frame.
    let theme = egui_extras::syntax_highlighting::CodeTheme::from_style(ui.style());
    let mut job = egui_extras::syntax_highlighting::highlight(ui.ctx(), ui.style(), &theme, code, lang);
    job.wrap.max_width = ui.available_width();
    ui.add(egui::Label::new(job).selectable(true));
}

/// A fenced code block as a card: the result card's chrome, with the fence's language where a tool
/// result carries its RESULT label. Used for every fence in an answer.
fn code_card(ui: &mut egui::Ui, block: &CodeBlock, p: &Palette) {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(egui::CornerRadius::same(radius::L))
        .inner_margin(margin(space::M))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = space::S;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(block.lang.to_uppercase())
                        .size(TEXT_XS)
                        .extra_letter_spacing(0.4)
                        .color(p.muted),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(super::Button::new("", p).icon(super::Icon::Copy).name("Copy code"))
                        .on_hover_text("Copy code")
                        .clicked()
                    {
                        super::copy(ui.ctx(), block.code.clone(), "code");
                    }
                });
            });
            egui::ScrollArea::vertical()
                .id_salt(egui::Id::unique(("ai-chat-code", text_key(&block.code))))
                .auto_shrink([false, true])
                .max_height(RESULT_BODY_MAX)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    code_text(ui, &block.code, &block.lang, p);
                });
        });
}

/// A still-streaming tool call: the same flat row as a committed one, shimmering, with the
/// argument fragments that have arrived so far. Not clickable — its body does not exist yet.
fn partial_tool_row(ui: &mut egui::Ui, call: &PartialToolCall, p: &Palette) {
    let time = ui.input(|i| i.time) as f32;
    let label_color = p.tint(p.text, p.muted, 0.30 + 0.50 * ((time * 2.4).sin() * 0.5 + 0.5));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        ui.add_space(space::S);
        super::glyph::show(ui, tool_icon(&call.name), glyph::SIZE, label_color);
        ui.label(
            RichText::new(tool_category(&call.name))
                .size(TEXT_BASE)
                .color(label_color),
        );
        let body = if call.done {
            "assembling arguments…".to_string()
        } else {
            cap(&call.args, 80)
        };
        ui.add(egui::Label::new(RichText::new(body).size(TEXT_SM).color(p.muted)).truncate());
    });
}

/// The working slot: a shimmer label and a monospace elapsed timer on a reserved minimum height,
/// so the transcript never jumps when the answer lands. While reasoning streams, its last lines
/// show under the label. The repaint loop in [`poll`] keeps frames coming while anything runs.
fn working_slot(ui: &mut egui::Ui, p: &Palette, started: Option<Instant>, reasoning: Option<&str>) {
    ui.add_space(space::S);
    ui.with_layout(Layout::top_down(Align::Min), |ui| {
        ui.set_min_height(22.0);
        let time = ui.input(|i| i.time) as f32;
        let shimmer = p.tint(p.text, p.muted, 0.30 + 0.50 * ((time * 2.4).sin() * 0.5 + 0.5));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.add(egui::Spinner::new().size(11.0).color(shimmer));
            ui.label(RichText::new("Working").size(TEXT_BASE).color(shimmer));
            if let Some(started) = started {
                let secs = started.elapsed().as_secs();
                // Tabular numbers: the timer never jiggles as its digits change.
                ui.label(
                    RichText::new(format!("{}:{:02}", secs / 60, secs % 60))
                        .monospace()
                        .size(TEXT_SM)
                        .color(p.muted),
                );
            }
        });
        if let Some(reasoning) = reasoning {
            for line in reasoning.lines() {
                ui.add(egui::Label::new(RichText::new(line).size(TEXT_SM).color(p.muted)).wrap());
            }
        }
    });
}

/// The +/− badge counts for a diff-ish call body, from the same leading-character rule the
/// lines themselves use.
fn diff_counts(call: &ToolCall) -> Option<(usize, usize)> {
    if !is_diff_tool(call) {
        return None;
    }
    let lines = diff_lines(&diff_text(call));
    Some((
        lines.iter().filter(|(mark, _)| *mark == '+').count(),
        lines.iter().filter(|(mark, _)| *mark == '-').count(),
    ))
}

/// Closes any unbalanced code fence in a partial answer, so the streaming markdown viewer never
/// renders the raw rest of the text as one giant code block.
fn close_fences(text: &str) -> String {
    if text.matches("```").count() % 2 == 1 {
        format!("{text}\n```")
    } else {
        text.to_string()
    }
}

/// The last couple of lines of a still-streaming reasoning trace, shown under the working slot.
fn reasoning_preview(reasoning: &str) -> Option<String> {
    let lines: Vec<&str> = reasoning.lines().filter(|line| !line.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(2);
    let joined = lines[start..].join("\n");
    (!joined.is_empty()).then(|| cap(&joined, 160))
}

/// A token count formatted with k units, as the usage footer and the context meter show it.
fn k_tokens(count: u32) -> String {
    if count >= 10_000 {
        format!("{:.0}k", count as f32 / 1_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f32 / 1_000.0)
    } else {
        count.to_string()
    }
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

    #[test]
    fn a_summary_in_another_script_never_splits_a_character() {
        let call = ToolCall {
            id: "1".into(),
            name: "list_resources".into(),
            arguments: serde_json::Value::Null,
        };
        // "List" is four bytes; both of these put the fourth inside a character.
        for summary in ["รายการ pod ทั้งหมด", "ab€ cd"] {
            assert!(!leads_with_category(summary, &call));
        }
        assert!(leads_with_category("List Pod objects", &call));
    }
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
            reasoning: None,
            usage: None,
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
            reasoning: None,
            usage: None,
        }
    }

    /// Every fence comes out as a code block of its own: the viewer's own block carries none of
    /// the app's chrome, and one indented under a list item is laid out inside that item's row,
    /// where it paints over the item's text.
    #[test]
    fn a_fence_between_paragraphs_comes_out_as_its_own_block() {
        let text =
            "1. A patch would be:\n\n   ```json\n   { \"cpu\": \"50m\" }\n   ```\n\n   (per container).\n\n2. Done.\n";
        let blocks = split_blocks(text);
        let code = blocks
            .iter()
            .find_map(|block| match block {
                Block::Code(code) => Some(code),
                _ => None,
            })
            .expect("the fence is a block of its own");
        assert_eq!(code.lang, "json");
        assert_eq!(
            code.code, "{ \"cpu\": \"50m\" }\n",
            "the content keeps its own indent off"
        );
        // The item's own prose stays above and below it, with no marker left behind.
        let prose: Vec<&String> = blocks
            .iter()
            .filter_map(|block| match block {
                Block::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        assert!(prose[0].contains("A patch would be"), "{prose:?}");
        assert!(prose.iter().any(|text| text.contains("per container")), "{prose:?}");
        assert!(
            prose.iter().all(|text| !text.contains("```")),
            "no marker reaches the prose: {prose:?}"
        );
    }

    /// A top-level fence is a card too, so code reads the same wherever an answer puts it.
    #[test]
    fn a_top_level_fence_is_a_card_with_its_language() {
        let text = "Before.\n\n```sh\nkubectl get pods\n```\n\nAfter.\n";
        let blocks = split_blocks(text);
        assert_eq!(blocks.len(), 3, "prose, code, prose");
        match &blocks[1] {
            Block::Code(code) => {
                assert_eq!(code.lang, "sh");
                assert_eq!(code.code, "kubectl get pods\n");
            }
            other => panic!("the fence is a code block, got {}", matches!(other, Block::Text(_))),
        }
    }

    /// A fence with no info string is still a card, just unhighlighted.
    #[test]
    fn an_unlabelled_fence_is_a_card_with_no_language() {
        let blocks = split_blocks("```\nplain\n```\n");
        match &blocks[0] {
            Block::Code(code) => {
                assert_eq!(code.lang, "");
                assert_eq!(code.code, "plain\n");
            }
            _ => panic!("the fence is a code block"),
        }
    }

    /// An answer still streaming has an open fence: the card takes what has arrived, so the tail
    /// is shown rather than swallowed as one raw block.
    #[test]
    fn an_unterminated_fence_still_becomes_a_card() {
        let blocks = split_blocks("Look:\n\n```json\n{\"a\": 1");
        let code = blocks
            .iter()
            .find_map(|block| match block {
                Block::Code(code) => Some(code),
                _ => None,
            })
            .expect("the open fence is a code block");
        assert_eq!(code.code, "{\"a\": 1\n");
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
            reasoning: None,
            usage: None,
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
    fn markdown_table_expands_and_reflows_when_the_transcript_resizes() {
        let ctx = egui::Context::default();
        let theme = crate::theme::theme("kaleido-dark");
        crate::theme::apply(&ctx, theme);
        let palette = &theme.palette;
        let table = MarkdownTable {
            header: ["Time", "Namespace", "Object", "Reason", "Summary"]
                .map(String::from)
                .to_vec(),
            rows: vec![vec![
                "15:49:10 / 15:32:30 / 15:15:50 / 14:59:09".into(),
                "`some-namespace-with-an-identifying-suffix`".into(),
                "DaemonSet controller-with-a-long-resource-name".into(),
                "Failed to create the resource".into(),
                "The deployment controller could not reconcile the requested workload.".into(),
            ]],
            aligns: vec![Align::LEFT; 5],
        };
        let render = |width: f32| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 400.0))),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let bounds = ui.available_rect_before_wrap().x_range().shrink(space::M);
                // What `page` hands the transcript: the panel's full width, margins aside.
                let reading_width = bounds.span();
                let left = bounds.center() - reading_width / 2.0;
                let mut rect = ui.available_rect_before_wrap();
                rect.set_left(left);
                rect.set_right(left + reading_width);
                let mut reading = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                render_block_segment(&mut reading, 0, |ui| render_chat_table(ui, &table, bounds, palette));
                assert!(reading.min_rect().width() <= reading_width + 1.0);
            });
            output.textures_delta.clear();
            output
                .shapes
                .into_iter()
                .find_map(|shape| match shape.shape {
                    egui::Shape::Rect(rect) if rect.fill == palette.card && rect.stroke.color == palette.border => {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .expect("table frame")
        };

        let wide = render(1500.0);
        let narrow = render(680.0);
        assert!(wide.width() > 1200.0, "wide table fills the pane: {wide:?}");
        assert!(
            narrow.width() <= 680.0 - 2.0 * space::M + 1.0,
            "narrow table: {narrow:?}"
        );
        assert!(narrow.height() > wide.height(), "rows should grow when the cells wrap");
        assert_eq!(render(1500.0), wide);
    }

    /// Runs one frame over `size` with the pointer parked at `pointer`, and returns the frame's
    /// output plus every text galley's rect — so a test can check where a row's text landed and
    /// what pointer the frame asked for.
    fn frame(
        ctx: &egui::Context,
        size: egui::Vec2,
        pointer: Option<egui::Pos2>,
        mut render: impl FnMut(&mut egui::Ui),
    ) -> (egui::FullOutput, Vec<egui::Rect>) {
        let mut events = Vec::new();
        if let Some(pos) = pointer {
            events.push(egui::Event::PointerMoved(pos));
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            events,
            ..Default::default()
        };
        let output = ctx.run_ui(input, &mut render);
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            text_rects(&clipped.shape, &mut texts);
        }
        let mut output = output;
        output.textures_delta.clear();
        (output, texts)
    }

    /// Every text galley's rect in one shape, recursing into shape groups.
    fn text_rects(shape: &egui::Shape, out: &mut Vec<egui::Rect>) {
        match shape {
            egui::Shape::Text(text) => out.push(text.galley.rect.translate(text.pos.to_vec2())),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    text_rects(shape, out);
                }
            }
            _ => {}
        }
    }

    fn chat_context() -> egui::Context {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, crate::theme::theme("kaleido-dark"));
        ctx
    }

    fn chat_palette() -> &'static Palette {
        &crate::theme::theme("kaleido-dark").palette
    }

    #[test]
    fn the_thought_process_row_centres_its_text_in_the_band() {
        let ctx = chat_context();
        let palette = chat_palette();
        let mut expanded = HashMap::new();
        for _ in 0..2 {
            let (_output, texts) = frame(&ctx, egui::vec2(800.0, 200.0), None, |ui| {
                reasoning_block(ui, "thinking about it", 7, &mut expanded, palette);
            });
            let label = texts
                .iter()
                .find(|rect| rect.width() > 20.0)
                .copied()
                .expect("the row's label");
            let band = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, REASONING_ROW));
            let offset = label.center().y - band.center().y;
            assert!(
                offset.abs() < 1.0,
                "label sits {offset} off the row's middle: {label:?}"
            );
        }
    }

    #[test]
    fn a_clickable_tool_row_shows_the_pointing_hand() {
        let ctx = chat_context();
        let openable = tool_message(
            ToolCall {
                id: "c1".into(),
                name: "get_pod_logs".into(),
                arguments: serde_json::json!({}),
            },
            false,
        );
        let mut with_body = openable.clone();
        with_body.text = "line one".into();
        assert_eq!(
            tool_row_cursor(&ctx, &with_body),
            egui::CursorIcon::PointingHand,
            "a row with a result card is a link"
        );
        // A call with no body opens nothing, so its row is not a link: the pointer stays whatever
        // the label under it asks for, never the hand.
        assert_ne!(tool_row_cursor(&ctx, &openable), egui::CursorIcon::PointingHand);
    }

    /// The pointer the frame asks for while hovering one tool row.
    fn tool_row_cursor(ctx: &egui::Context, message: &ChatMessage) -> egui::CursorIcon {
        let palette = chat_palette();
        let mut expanded = HashMap::new();
        let mut caches = HashMap::new();
        let mut cache_order = VecDeque::new();
        let mut textures = HashMap::new();
        let mut order = VecDeque::new();
        let mut clicked = Vec::new();
        let mut asked = Vec::new();
        let mut icon = egui::CursorIcon::Default;
        // Two frames: the first lays the row out, the second one hovers it.
        for _ in 0..2 {
            let render = |ui: &mut egui::Ui| {
                let mut render = Render {
                    card_width: 800.0,
                    table_bounds: ui.available_rect_before_wrap().x_range(),
                    caches: &mut caches,
                    cache_order: &mut cache_order,
                    textures: Textures {
                        map: &mut textures,
                        order: &mut order,
                    },
                    checking: &[],
                    expanded: &mut expanded,
                    todos: &[],
                    exploring: &[],
                    last_assistant: None,
                    last_user: None,
                    idle: true,
                    p: palette,
                    clicked: &mut clicked,
                    asked: &mut asked,
                };
                render_message(ui, 0, message, &mut render);
            };
            let (output, _) = frame(ctx, egui::vec2(800.0, 200.0), Some(egui::pos2(60.0, 10.0)), render);
            icon = output.platform_output.cursor_icon;
        }
        icon
    }

    #[test]
    fn chat_table_columns_scroll_only_below_their_minimum_widths() {
        let preferred = [240.0, 60.0, 280.0];
        let fitted = fit_table_columns(&preferred, 380.0);
        assert!((fitted.iter().sum::<f32>() - 380.0).abs() < 0.01);
        assert_eq!(fitted[1], 60.0);
        assert_eq!(
            fit_table_columns(&preferred, 200.0),
            [TABLE_COLUMN_MIN, 60.0, TABLE_COLUMN_MIN]
        );
    }

    /// A pipe table inside a fence is code, not a table: it must reach the code card whole.
    #[test]
    fn a_table_inside_a_fence_stays_code() {
        let text = "```\n| A | B |\n| --- | --- |\n```\nafter";
        let blocks = split_blocks(text);
        let code = blocks
            .iter()
            .find_map(|block| match block {
                Block::Code(code) => Some(code),
                _ => None,
            })
            .expect("the fence is a code block");
        assert!(code.code.contains("| --- |"), "{}", code.code);
        assert!(
            !blocks.iter().any(|block| matches!(block, Block::Table(_))),
            "the fence's table stayed inside the code"
        );
        // The prose after the fence is still its own block.
        assert!(
            blocks
                .iter()
                .any(|block| matches!(block, Block::Text(text) if text.trim() == "after"))
        );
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
            reasoning: None,
            usage: None,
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
                    reasoning: None,
                    usage: None,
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
                reasoning: None,
                usage: None,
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

    // --- Streaming, permission modes, plans and compaction ---

    fn inputs(streaming: bool) -> Inputs {
        Inputs {
            connections: Vec::new(),
            reveal_secrets: false,
            clusters: vec!["prod".into()],
            streaming,
            mode: ChatMode::Build,
        }
    }

    fn scene() -> Scene {
        Scene {
            conn: None,
            page: "AI assistant chat".into(),
            selection: None,
            namespaces: Vec::new(),
            cluster: "prod".into(),
        }
    }

    #[test]
    fn a_finished_streamed_turn_commits_its_text_reasoning_and_usage() {
        let mut chat = ChatState::default();
        commit_streamed(
            &mut chat,
            &egui::Context::default(),
            &scene(),
            &inputs(false),
            &Settings::default(),
            StreamedTurn {
                text: "Here is the answer.".into(),
                reasoning: "checked the pods".into(),
                calls: Vec::new(),
                usage: Some(crate::ai::stream::Usage {
                    input_tokens: 1_500,
                    output_tokens: 320,
                    ..Default::default()
                }),
                stop_reason: None,
                cancelled: false,
            },
        );
        assert_eq!(chat.messages.len(), 1);
        assert_eq!(
            chat.messages[0].usage,
            Some(TurnUsage {
                input_tokens: 1_500,
                output_tokens: 320,
                cache_read_tokens: 0
            })
        );
        assert_eq!(chat.messages[0].reasoning.as_deref(), Some("checked the pods"));
        assert_eq!(chat.last_context_tokens, 1_500);
        assert_eq!(chat.turn_usage, chat.messages[0].usage);
        assert!(!chat.awaiting);
        assert_eq!(chat.iterations, 0);
    }

    #[test]
    fn a_cancelled_streamed_turn_keeps_its_partial_text_and_stops_its_calls() {
        let mut chat = ChatState::default();
        chat.messages.push(user_message("go", Vec::new()));
        // The Stop button ran first: its note is the transcript's last line.
        chat.messages.push(assistant_message("Stopped.".into(), None, None));
        commit_streamed(
            &mut chat,
            &egui::Context::default(),
            &scene(),
            &inputs(false),
            &Settings::default(),
            StreamedTurn {
                text: "partial ans".into(),
                reasoning: String::new(),
                calls: vec![ToolCall {
                    id: "c".into(),
                    name: "scale".into(),
                    arguments: serde_json::json!({}),
                }],
                usage: None,
                stop_reason: None,
                cancelled: true,
            },
        );
        // The partial answer and the never-started call land before the note, which stays last.
        let texts: Vec<&str> = chat.messages.iter().map(|message| message.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "go",
                "partial ans",
                "The user stopped before this action ran.",
                "Stopped."
            ]
        );
        assert!(!chat.messages[2].pending);
        assert_eq!(chat.messages[2].ok, Some(false));
        assert!(chat.running.is_empty());
        assert!(chat.prechecks.is_empty());
        assert!(!chat.awaiting);
        assert_eq!(chat.iterations, 0);
    }

    #[test]
    fn plan_mode_refuses_a_write_tool_before_anything_runs() {
        let mut chat = ChatState::default();
        let mut inputs = inputs(false);
        inputs.mode = ChatMode::Plan;
        let waited = dispatch_call(
            &mut chat,
            &egui::Context::default(),
            &scene(),
            &inputs,
            &Settings::default(),
            ToolCall {
                id: "w".into(),
                name: "scale".into(),
                arguments: serde_json::json!({"replicas": 2}),
            },
        );
        assert!(!waited);
        assert!(chat.prechecks.is_empty());
        assert!(chat.running.is_empty());
        assert_eq!(chat.messages.len(), 1);
        assert_eq!(chat.messages[0].ok, Some(false));
        assert!(
            chat.messages[0].text.contains("Plan mode is read-only"),
            "{}",
            chat.messages[0].text
        );
    }

    #[test]
    fn todo_write_applies_the_plan_and_reports_it_to_the_model() {
        let mut chat = ChatState::default();
        let waited = dispatch_call(
            &mut chat,
            &egui::Context::default(),
            &scene(),
            &inputs(false),
            &Settings::default(),
            ToolCall {
                id: "t".into(),
                name: "todo_write".into(),
                arguments: serde_json::json!({"todos": [
                    {"content": "List pods", "status": "completed", "priority": "medium"},
                    {"content": "Patch checkout", "status": "in_progress", "priority": "high"},
                ]}),
            },
        );
        assert!(!waited);
        assert_eq!(chat.todos.len(), 2);
        assert_eq!(chat.todos[1].status, crate::ai::agent::TodoStatus::InProgress);
        assert_eq!(chat.messages.len(), 1);
        assert_eq!(chat.messages[0].ok, Some(true));
        assert!(chat.messages[0].summary.contains("Plan updated"));
        let body: serde_json::Value = serde_json::from_str(&chat.messages[0].text).unwrap();
        assert_eq!(body["summary"], "Plan updated: 0 pending, 1 in progress, 1 completed");
        assert_eq!(body["todos"].as_array().unwrap().len(), 2);
        assert!(body["oldTodos"].as_array().unwrap().is_empty());
    }

    #[test]
    fn compaction_replaces_the_transcript_with_the_summary_and_the_last_groups() {
        let mut chat = ChatState::default();
        for index in 0..6 {
            chat.messages
                .push(user_message(&format!("question {index}"), Vec::new()));
            chat.messages
                .push(assistant_message(format!("answer {index}"), None, None));
        }
        apply_compaction(
            &mut chat,
            "junk\n<analysis>what happened</analysis>\n<summary>\nThe user asked six things.\n</summary>",
        );
        assert_eq!(chat.messages[0].role, Role::User);
        assert!(chat.messages[0].text.starts_with("## Conversation summary"));
        assert!(chat.messages[0].text.contains("The user asked six things."));
        assert!(!chat.messages[0].text.contains("<analysis>"));
        // The last COMPACT_KEEP_GROUPS exchanges survive whole, each starting at its question.
        let questions: Vec<&str> = chat
            .messages
            .iter()
            .filter(|message| message.role == Role::User && !message.text.starts_with("## Conversation summary"))
            .map(|message| message.text.as_str())
            .collect();
        assert_eq!(questions, vec!["question 2", "question 3", "question 4", "question 5"]);
        assert_eq!(chat.messages.last().unwrap().text, "Context compacted.");
        assert_eq!(chat.last_context_tokens, 0);
        assert!(chat.dirty);
    }

    #[test]
    fn the_summarizers_summary_tag_is_extracted_and_missing_tags_fall_back() {
        let raw = "<analysis>\nwhat happened\n</analysis>\n<summary>\nthe point\n</summary>";
        assert_eq!(extract_tag(raw, "summary"), Some("the point"));
        assert_eq!(extract_tag(raw, "analysis"), Some("what happened"));
        assert_eq!(extract_tag("no tags at all", "summary"), None);
    }

    #[test]
    fn token_counts_format_with_k_units() {
        assert_eq!(k_tokens(320), "320");
        assert_eq!(k_tokens(1_250), "1.2k");
        assert_eq!(k_tokens(15_000), "15k");
    }

    #[test]
    fn a_session_file_without_the_todos_field_still_loads() {
        let base = tempfile::tempdir().unwrap();
        let cluster = "no-todos-cluster";
        let mut chat = ChatState {
            messages: vec![user_message("before plans existed", Vec::new())],
            ..Default::default()
        };
        assert!(save_session(base.path(), cluster, &mut chat));
        // Strip the field from the file, like an older app version would have written it.
        let path = session_path(base.path(), cluster, &chat.session);
        let mut value: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("todos");
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        let loaded = ChatState::load_from(base.path(), cluster);
        assert_eq!(loaded.messages.len(), 1);
        assert!(loaded.todos.is_empty());

        // A saved plan comes back with its session.
        let mut chat = ChatState {
            messages: vec![user_message("with a plan", Vec::new())],
            todos: vec![Todo {
                content: "Patch checkout".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(save_session(base.path(), cluster, &mut chat));
        assert_eq!(ChatState::load_from(base.path(), cluster).todos, chat.todos);
    }
}
