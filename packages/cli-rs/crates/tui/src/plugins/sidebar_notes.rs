//! Session prompt notes: a sidebar block per session plus add/edit/send/history dialogs.
//!
//! Port of the TS fork's `util/notes.ts`, `component/sidebar-notes.tsx`, `note-row.tsx`,
//! `dialog-note.tsx`, `dialog-notes-history.tsx`, `prompt-notes-save.tsx` and
//! `feature-plugins/sidebar/notes.tsx`. Storage is a durable plugin store keyed by session,
//! under `notes` ({ notes: { <sessionID>: [Note, ...] } }) and `view` ({ open: bool }), the
//! same shape the TS client writes, so notes written by either client read back in the other.

use opencode_api::client::Client;
use opencode_api::generated::{
    SessionMessageAssistantContentItem, SessionMessageInfo, SessionPromptInput, SessionPromptOutput,
};
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{
    self, Action, Alert, Click, Command, ComposerEdit, Confirm, Dialog, Host, Layout, Panel, PanelSize, Placement,
    Prompt, RequestId, Select, SelectOption, Span, Toast, Variant, Wrap,
};
use opencode_plugin::slot;
use serde::{Deserialize, Serialize};

use super::fetch::{data, fetch_of};
use super::{hidden, kept};

use crate::prelude::*;

/// Rows the block renders before it hands the rest to the history dialog.
const VISIBLE_LIMIT: usize = 8;
/// Answers are stored in the same file as the notes, so they get a ceiling.
const ANSWER_LIMIT: usize = 4000;
/// Characters a note row shows. The note keeps its full text: it is sent as a prompt.
const ROW_CHARS: usize = 44;

/// The `notes` storage key: `{ notes: { <sessionID>: [Note, ...] } }`.
const NOTES: &str = "notes";
/// The `view` storage key: `{ open: bool }`, whether the sidebar block is unfolded.
const VIEW: &str = "view";
/// The sidebar surface's root id.
const ROOT: &str = "notes";

const ADD: &str = "notes.add";
const SAVE_FOR_LATER: &str = "notes.save_for_later";
const HISTORY: &str = "notes.history";
const TOGGLE: &str = "notes.toggle";
const CLEAR_DONE: &str = "notes.clear_done";

const FOLD: &str = "notes.fold";
const ROW_TOGGLE: &str = "notes.row.toggle";
const ROW_EDIT: &str = "notes.row.edit";
const ROW_SEND: &str = "notes.row.send";
const ROW_VIEW: &str = "notes.row.view";
const ROW_DELETE: &str = "notes.row.delete";
const ASK_ADD: &str = "notes.ask.add";
const ASK_EDIT: &str = "notes.ask.edit";
const ASK_DELETE: &str = "notes.ask.delete";
const ASK_PICK: &str = "notes.ask.pick";

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.sidebar.notes", setup }
}

#[derive(Default)]
struct State {
    /// The session and note an open add/edit prompt belongs to, captured as it opened:
    /// `(session, note id)` with `None` for an add.
    prompted: RefCell<Option<(String, Option<String>)>>,
    /// The note a delete confirmation waits on: `(session, note id, note text)`.
    deleting: RefCell<Option<(String, String, String)>>,
    /// The notes currently being sent: a second send of the same note while the first is in
    /// flight would post the prompt twice.
    sending: RefCell<Vec<String>>,
    /// Sends in flight by request id: `(session, note id)`.
    pending: RefCell<HashMap<RequestId, (String, String)>>,
    /// The last completed-assistant signature the answer capture ran for, per session.
    captured_at: RefCell<HashMap<String, String>>,
    /// Whether the save-for-later cell was last drawn visible, with the palette
    /// it drew in; an unchanged cell keeps its tree instead of repainting it on
    /// every sync (which would steal the frame a Quiet toggle's line pin
    /// settles in). A palette change always redraws: a kept tree stays painted
    /// in the theme it was built in.
    save_shown: RefCell<Option<(bool, opencode_plugin::abi::v2::Palette)>>,
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    setup.storage_key(NOTES);
    setup.storage_key(VIEW);
    let state = Rc::new(State::default());

    let fold = state.clone();
    setup.command(Command::new(FOLD), move |host, _| fold.fold(host));
    setup.command(Command::new(ROW_TOGGLE), move |host, input| {
        if let Some((session, id)) = target(input) {
            mutate(host, &session, |existing| {
                if let Some(note) = existing.iter_mut().find(|note| note.id == id) {
                    note.done = !note.done;
                    note.updated = now_ms();
                }
            });
        }
    });
    let s = state.clone();
    setup.command(Command::new(ROW_EDIT), move |host, input| {
        let Some((session, id)) = target(input) else { return };
        let Some(note) = note(host, &session, &id) else { return };
        *s.prompted.borrow_mut() = Some((session, Some(id)));
        host.dialog(Dialog::Prompt(Prompt::new("Edit note", Action::command(ASK_EDIT)).value(note.text)));
    });
    let s = state.clone();
    setup.command(Command::new(ROW_SEND), move |host, input| {
        if let Some((session, id)) = target(input) {
            s.send(host, &session, &id);
        }
    });
    setup.command(Command::new(ROW_VIEW), move |host, input| {
        if let Some((session, id)) = target(input)
            && let Some(note) = note(host, &session, &id)
        {
            host.dialog(Dialog::Panel(detail(&note)));
        }
    });
    let s = state.clone();
    setup.command(Command::new(ROW_DELETE), move |host, input| {
        let Some((session, id)) = target(input) else { return };
        let Some(note) = note(host, &session, &id) else { return };
        *s.deleting.borrow_mut() = Some((session, id, note.text.clone()));
        host.dialog(Dialog::Confirm(
            Confirm::new("Delete note", format!("Delete \"{}\"?", excerpt(&note.text)), Action::command(ASK_DELETE))
                .labels("delete", "cancel"),
        ));
    });
    let s = state.clone();
    setup.command(Command::new(ASK_ADD), move |host, input| {
        let Some((session, _)) = s.prompted.borrow_mut().take() else { return };
        if let Some(text) = input.filter(|text| !text.trim().is_empty()) {
            let (project_id, location) = attribution(host, &session);
            let note = Note::new(text.to_owned(), now_ms(), new_id(), project_id, location);
            mutate(host, &session, |existing| existing.push(note));
        }
    });
    let s = state.clone();
    setup.command(Command::new(ASK_EDIT), move |host, input| {
        let Some((session, Some(id))) = s.prompted.borrow_mut().take() else { return };
        if let Some(text) = input.filter(|text| !text.trim().is_empty()) {
            let text = text.trim().to_owned();
            let at = now_ms();
            mutate(host, &session, |existing| {
                if let Some(note) = existing.iter_mut().find(|note| note.id == id) {
                    note.text = text.clone();
                    note.updated = at;
                }
            });
        }
    });
    let s = state.clone();
    setup.command(Command::new(ASK_DELETE), move |host, input| {
        let Some((session, id, _)) = s.deleting.borrow_mut().take() else { return };
        if input == Some("true") {
            mutate(host, &session, |existing| existing.retain(|note| note.id != id));
        }
    });
    let s = state.clone();
    setup.command(Command::new(ASK_PICK), move |host, input| {
        let Some(id) = input else { return };
        let Some(session) = s.routed(host) else { return };
        if let Some(note) = note(host, &session, id) {
            host.dialog(Dialog::Panel(detail(&note)));
        }
    });

    let s = state.clone();
    setup.command(
        Command::new(ADD)
            .title("Add a prompt note")
            .description("Note a question or point for the current session instead of the transcript".to_owned())
            .group("Notes")
            .palette(),
        move |host, _| s.add(host, None),
    );
    let s = state.clone();
    setup.command(
        Command::new(SAVE_FOR_LATER)
            .title("Save prompt for later")
            .description("Park whatever is typed in the prompt as a note instead of sending it".to_owned())
            .group("Notes")
            .palette(),
        move |host, _| s.park(host),
    );
    let s = state.clone();
    setup.command(
        Command::new(HISTORY)
            .title("Prompt note history")
            .description("Browse this session's notes and the answers they captured".to_owned())
            .group("Notes")
            .palette(),
        move |host, _| s.history(host, None),
    );
    let s = state.clone();
    setup.command(
        Command::new(TOGGLE)
            .title("Toggle prompt notes")
            .description("Show or hide the prompt notes block in the session sidebar".to_owned())
            .group("Notes")
            .palette(),
        move |host, _| s.fold(host),
    );
    setup.command(
        Command::new(CLEAR_DONE)
            .title("Clear checked notes")
            .description("Remove checked-off notes that never captured an answer".to_owned())
            .group("Notes")
            .palette(),
        |host, _| {
            let Some(session) = routed(host) else { return };
            mutate(host, &session, |existing| {
                existing.retain(|note| !note.done || note.answer.is_some() || note.state != NoteState::Open)
            });
        },
    );

    // The sidebar block. It renders only for a session and only while the sidebar shows.
    let surface = Surface::new("notes", Place::Slot(Placement::append(slot::SIDEBAR_CONTENT)), move |cx| {
        let Some(session) = cx.input.slot.as_ref().and_then(|slot| slot.session_id.as_deref()) else {
            return hidden(ROOT);
        };
        let changed = &cx.input.changed;
        if !(changed.all || changed.local) {
            return kept(ROOT);
        }
        view(cx.read, session).with_id(ROOT)
    });
    setup.surface(surface);

    // The composer's other exit: park the typed prompt as a note instead of sending it. The
    // button stays visible whether or not the field has text, until the terminal is too
    // narrow for the footer hints (44 columns, as in TS `promptFooterLayout`).
    let save_state = state.clone();
    setup.surface(
        Surface::new("notes-save", Place::Slot(Placement::append(slot::PROMPT_FOOTER)), move |cx| {
            let changed = &cx.input.changed;
            if !(changed.all || changed.local) {
                return kept("notes-save");
            }
            let shown = (cx.read.info().size.0 >= 44, cx.input.palette.clone());
            if !cx.input.full && !changed.all && save_state.save_shown.borrow().as_ref() == Some(&shown) {
                return kept("notes-save");
            }
            *save_state.save_shown.borrow_mut() = Some(shown.clone());
            if !shown.0 {
                return hidden("notes-save");
            }
            let button = Node::text([Span::new("⤓ save for later").fg("text.base").bold()])
                .wrap(Wrap::None)
                .layout(Layout::default().shrink(false))
                .padding(1, 0)
                .on_click(Click::command(SAVE_FOR_LATER));
            Node::row(vec![button]).with_id("notes-save")
        })
        .palette(),
    );

    // Answers are captured whether or not the block is on screen: a completed turn may answer a
    // sent note while the sidebar is closed.
    let s = state.clone();
    setup.on_event(&["session.step.ended"], move |host, event| {
        let Some(session) = s.routed(host) else { return };
        let _ = event;
        s.capture(host, &session);
    });
    let s = state.clone();
    setup.on_reply(move |host, id, reply| s.reply(host, id, reply));
    Ok(())
}

impl State {
    fn routed(&self, host: &dyn Host) -> Option<String> {
        match host.route() {
            abi::Route::Session { id } => Some(id),
            _ => None,
        }
    }

    fn fold(&self, host: &dyn Host) {
        host.storage_merge(VIEW, serde_json::Map::from_iter([("open".to_owned(), json!(!unfolded(host)))]));
    }

    fn add(&self, host: &dyn Host, target: Option<String>) {
        let Some(session) = target.or_else(|| self.routed(host)) else {
            host.toast(Toast::new(Variant::Warning, "Open a session first"));
            return;
        };
        *self.prompted.borrow_mut() = Some((session, None));
        host.dialog(Dialog::Prompt(
            Prompt::new("Add a note", Action::command(ASK_ADD)).placeholder("A question or point to come back to"),
        ));
    }

    /// Takes the composer's text as a note and empties the field. `false` when there was
    /// nothing to take, so the caller can say so instead of leaving the click without an answer.
    fn save_for_later(&self, host: &dyn Host, target: Option<String>) -> bool {
        let text = host.composer().map_or_else(String::new, |composer| composer.text.trim().to_owned());
        if text.is_empty() {
            return false;
        }
        let Some(session) = target.or_else(|| self.routed(host)) else {
            host.toast(Toast::new(Variant::Warning, "Open a session first"));
            return true;
        };
        let (project_id, location) = attribution(host, &session);
        let note = Note::new(text, now_ms(), new_id(), project_id, location);
        mutate(host, &session, |existing| existing.push(note));
        host.edit_composer(ComposerEdit::Set { text: String::new() });
        true
    }

    fn park(&self, host: &dyn Host) {
        if self.save_for_later(host, None) {
            return;
        }
        host.toast(Toast::new(Variant::Warning, "Nothing to save for later"));
    }

    fn history(&self, host: &dyn Host, target: Option<String>) {
        let Some(session) = target.or_else(|| self.routed(host)) else {
            host.toast(Toast::new(Variant::Warning, "Open a session first"));
            return;
        };
        let notes = history_order(&notes_of(host, &session));
        if notes.is_empty() {
            host.dialog(Dialog::Alert(Alert::new("Prompt notes", "No notes in this session yet")));
            return;
        }
        let mut select =
            Select::new("Prompt notes", notes.iter().map(history_option).collect(), Action::command(ASK_PICK));
        select.placeholder = Some("Search notes".to_owned());
        // The host's filter matches the option's title, description and search text. The TS
        // dialog searched the question and the captured answer; here the search text carries
        // both, so the match reads the same.
        host.dialog(Dialog::Select(select));
    }

    fn send(&self, host: &dyn Host, session: &str, id: &str) {
        let key = format!("{session}:{id}");
        if self.sending.borrow().contains(&key) {
            return;
        }
        let Some(text) = note(host, session, id).map(|note| note.text) else { return };
        self.sending.borrow_mut().push(key);
        let input =
            SessionPromptInput { session_id: SessionID(session.to_owned()), text, ..SessionPromptInput::default() };
        let call = Client::session_prompt_call(&input).expect("the note prompt encodes");
        match host.try_fetch(fetch_of(call)) {
            Ok(request) => drop(self.pending.borrow_mut().insert(request, (session.to_owned(), id.to_owned()))),
            Err(error) => {
                self.sending.borrow_mut().retain(|key| key != &format!("{session}:{id}"));
                host.toast(Toast::new(Variant::Error, format!("Failed to send the note: {error}")));
            }
        }
    }

    fn reply(&self, host: &dyn Host, id: RequestId, reply: Result<serde_json::Value, String>) {
        let Some((session, note_id)) = self.pending.borrow_mut().remove(&id) else { return };
        self.sending.borrow_mut().retain(|key| key != &format!("{session}:{note_id}"));
        let sent_id = match data::<SessionPromptOutput>(reply) {
            Ok(output) => output.id.0,
            Err(error) => {
                host.toast(Toast::new(Variant::Error, format!("Failed to send the note: {error}")));
                return;
            }
        };
        let at = now_ms();
        mutate(host, &session, |existing| {
            if let Some(note) = existing.iter_mut().find(|note| note.id == note_id) {
                note.state = NoteState::Sent;
                note.sent_id = Some(sent_id.clone());
                note.sent_at = Some(at);
                note.done = true;
                note.updated = at;
                note.answer = None;
            }
        });
        // The answer may already be in the transcript — a fast turn, or a steer into a running
        // one — and marking the note sent changes no message, so nothing else would trigger
        // the capture.
        self.capture(host, &session);
    }

    /// Attaches the answer each sent note caused. Probing first keeps a streaming turn from
    /// writing the state file on every token: an answer that cannot be matched yet never
    /// reaches a write. The probe keys on the newest completed assistant message, so a turn
    /// that streams many parts re-reads the transcript only when a reply completes.
    fn capture(&self, host: &dyn Host, session: &str) {
        let signature = completion_signature(host, session);
        if signature.is_empty() || self.captured_at.borrow().get(session).is_some_and(|seen| seen == &signature) {
            return;
        }
        let mut matched: Vec<(String, NoteAnswer)> = Vec::new();
        host.messages(session, &mut |messages| {
            let notes = notes_of(host, session);
            matched = pending_answers(&notes, messages);
        });
        self.captured_at.borrow_mut().insert(session.to_owned(), signature);
        if matched.is_empty() {
            return;
        }
        mutate(host, session, |existing| {
            for note in existing.iter_mut() {
                if let Some((_, answer)) = matched.iter().find(|(id, _)| *id == note.id) {
                    note.answer = Some(answer.clone());
                    note.state = NoteState::Answered;
                }
            }
        });
    }
}

/// The stored value of the `notes` key: `{ notes: { <sessionID>: [Note, ...] } }`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct NotesState {
    #[serde(default)]
    notes: std::collections::BTreeMap<String, Vec<Note>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    id: String,
    text: String,
    #[serde(default)]
    done: bool,
    created: i64,
    updated: i64,
    state: NoteState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_at: Option<i64>,
    /// The user message this note's last send produced; the answer is looked up from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_id: Option<String>,
    /// Project attribution captured at creation; nothing groups by it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location: Option<NoteLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<NoteAnswer>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum NoteState {
    #[default]
    Open,
    Sent,
    Answered,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct NoteLocation {
    directory: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NoteAnswer {
    text: String,
    message_id: String,
    time: i64,
    /// True when the stored text is the capped prefix of a longer answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
}

impl Note {
    fn new(text: String, at: i64, id: String, project_id: Option<String>, location: Option<NoteLocation>) -> Self {
        Self {
            id,
            text,
            done: false,
            created: at,
            updated: at,
            state: NoteState::Open,
            sent_at: None,
            sent_id: None,
            project_id,
            location,
            answer: None,
        }
    }
}

/// The session id guard: the note map is keyed by session id, so a `__proto__`-like key must
/// never shadow the record's own prototype. Session ids are server-made, but the guard is what
/// keeps a malformed one from silently replacing the map's prototype (TS `ownKey`).
fn own_key(session: &str) -> Option<&str> {
    match session {
        "__proto__" | "constructor" | "prototype" => None,
        _ => Some(session),
    }
}

/// The notes of `session` as stored, unchecked first by creation, checked-off ones last
/// (`notesOf`).
fn notes_of(read: &dyn abi::Read, session: &str) -> Vec<Note> {
    let mut notes = stored_notes(read, session);
    notes.sort_by(|a, b| a.done.cmp(&b.done).then_with(|| b.created.cmp(&a.created)));
    notes
}

/// The same notes ordered for the history dialog (`historyNotes`): answered first, then sent,
/// then open, a note checked off by hand last, newest activity first within each state.
fn history_order(notes: &[Note]) -> Vec<Note> {
    let mut notes = notes.to_vec();
    notes.sort_by(|a, b| {
        rank(a).cmp(&rank(b)).then_with(|| (b.sent_at.unwrap_or(b.created)).cmp(&(a.sent_at.unwrap_or(a.created))))
    });
    notes
}

fn stored_notes(read: &dyn abi::Read, session: &str) -> Vec<Note> {
    let Some(key) = own_key(session) else { return Vec::new() };
    let Some(state) = read.storage_get(NOTES) else { return Vec::new() };
    let parsed: NotesState = match serde_json::from_value(state) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    parsed.notes.get(key).cloned().unwrap_or_default()
}

fn note(read: &dyn abi::Read, session: &str, id: &str) -> Option<Note> {
    stored_notes(read, session).into_iter().find(|note| note.id == id)
}

/// Applies `mutate` to the stored list of `session` and writes the whole `notes` value back
/// (TS `update((draft) => …)` over the notes store).
fn mutate(host: &dyn Host, session: &str, mutate: impl FnOnce(&mut Vec<Note>)) {
    let Some(key) = own_key(session).map(str::to_owned) else { return };
    let mut state: NotesState =
        host.storage_get(NOTES).and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default();
    let list = state.notes.entry(key).or_default();
    mutate(list);
    host.storage_set(NOTES, serde_json::to_value(state).expect("the notes state encodes"));
}

fn attribution(host: &dyn Host, session: &str) -> (Option<String>, Option<NoteLocation>) {
    let info = host.session(session).map(|session| session.info);
    let project_id = info.as_ref().map(|info| info.project_id.0.clone());
    let location = info.map(|info| NoteLocation { directory: info.location.directory.0 });
    (project_id, location)
}

/// Whether the prompt-notes block is open: its `view` storage's `open`, open by default.
fn unfolded(read: &dyn abi::Read) -> bool {
    read.storage_get(VIEW).and_then(|value| value.get("open")?.as_bool()).unwrap_or(true)
}

/// The routed session of `host`, if one shows.
fn routed(host: &dyn Host) -> Option<String> {
    match host.route() {
        abi::Route::Session { id } => Some(id),
        _ => None,
    }
}

/// The capture signature: the newest completed assistant message of `session`, so a capture
/// probe runs when a reply completes and not on every streaming token.
fn completion_signature(host: &dyn Host, session: &str) -> String {
    let mut signature = String::new();
    host.messages(session, &mut |messages| {
        for message in messages.iter().rev() {
            if let SessionMessageInfo::Assistant(assistant) = message
                && assistant.time.completed.is_some()
            {
                signature = format!("{}:{}", messages.len(), assistant.id.0);
                break;
            }
        }
    });
    signature
}

fn now_ms() -> i64 {
    opencode_util::time::now_ms()
}

/// A note id: `id` + timestamp + a counter, good enough to be unique per note in one client
/// (TS uses a UUID; no uuid dependency is added).
fn new_id() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    format!("note-{}-{n}", now_ms())
}

/// One flattened line for a row: a long or multi-line note must not grow the sidebar.
fn note_preview(text: &str) -> String {
    let flat = flatten(text);
    if flat.chars().count() > ROW_CHARS {
        format!("{}…", flat.chars().take(ROW_CHARS - 1).collect::<String>())
    } else {
        flat
    }
}

fn flatten(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn first_line(text: &str) -> &str {
    text.lines().find(|line| !line.trim().is_empty()).unwrap_or(text)
}

fn excerpt(text: &str) -> String {
    let line = first_line(text);
    if line.chars().count() > 40 {
        format!("{}…", line.chars().take(39).collect::<String>())
    } else {
        line.to_owned()
    }
}

fn rank(note: &Note) -> u8 {
    match note.state {
        NoteState::Answered => 0,
        NoteState::Sent => 1,
        NoteState::Open => {
            if note.done {
                3
            } else {
                2
            }
        }
    }
}

fn marker(note: &Note) -> &'static str {
    match note.state {
        NoteState::Answered => "✓",
        NoteState::Sent => "⋯",
        NoteState::Open => {
            if note.done {
                "☑"
            } else {
                "○"
            }
        }
    }
}

fn history_option(note: &Note) -> SelectOption {
    let description = if note.state == NoteState::Answered {
        note.answer.as_ref().map(|answer| first_line(&answer.text).to_owned())
    } else if note.state == NoteState::Sent {
        Some("waiting for an answer".to_owned())
    } else {
        None
    };
    let search_text = format!("{}\n{}", note.text, note.answer.as_ref().map_or("", |answer| answer.text.as_str()));
    SelectOption::new(format!("{} {}", marker(note), first_line(&note.text)), note.id.clone())
        .maybe(description, SelectOption::description)
        .search_text(search_text)
}

/// The click input a row action carries: `<session>\n<note id>`.
fn target(input: Option<&str>) -> Option<(String, String)> {
    let (session, id) = input?.split_once('\n')?;
    Some((session.to_owned(), id.to_owned()))
}

fn input_of(session: &str, id: &str) -> String {
    format!("{session}\n{id}")
}

/// The prompt-notes sidebar block: header behind a fold arrow, then its rows (newest first,
/// at most [`VISIBLE_LIMIT`]), and the overflow handing the rest to the history dialog.
fn view(read: &dyn abi::Read, session: &str) -> Node {
    let list = notes_of(read, session);
    let open_count = list.iter().filter(|note| !note.done).count();
    let open = unfolded(read);
    let mut header_title = vec![Span::new("Prompt Notes").fg("text.base").bold()];
    header_title.push(Span::new(format!(" ({open_count})")).fg("text.muted"));
    let fixed = Layout::default().shrink(false);
    let header = Node::row(vec![
        Node::text([Span::new(if open { "▼" } else { "▶" }).fg("text.base")])
            .layout(fixed)
            .on_click(Click::command(FOLD).on_down()),
        Node::text(header_title).layout(Layout::default().grow().shrink(true).min_width(0)),
        Node::text([Span::new("◷").fg("text.base").bold()])
            .layout(fixed)
            .on_click(Click::command(HISTORY).input(session)),
        Node::text([Span::new("+").fg("text.base").bold()]).layout(fixed).on_click(Click::command(ADD).input(session)),
    ])
    .gap(1)
    .layout(Layout::default().min_width(0));
    let mut children = vec![header];
    if open {
        if list.is_empty() {
            children.push(Node::text([Span::new("No notes yet").fg("text.faint")]));
        } else {
            let (visible, rest) = list.split_at(VISIBLE_LIMIT.min(list.len()));
            let mut rows: Vec<Node> = visible.iter().map(|note| row(session, note)).collect();
            if !rest.is_empty() {
                rows.push(
                    Node::text([Span::new(format!("⋮ {} more → history", rest.len())).fg("text.muted")])
                        .on_click(Click::command(HISTORY).input(session)),
                );
            }
            children.push(Node::column(rows).gap(1));
        }
    }
    Node::column(children).gap(1)
}

/// One note row: check, two reserved lines of text, and its actions (view, edit, send, delete).
fn row(session: &str, note: &Note) -> Node {
    let input = input_of(session, &note.id);
    let check = Node::text([Span::new(if note.done { "✔" } else { "○" }).bold().fg(if note.done {
        "text.feedback.success.base"
    } else {
        "text.muted"
    })])
    .layout(Layout::default().shrink(false))
    .on_click(Click::command(ROW_TOGGLE).input(input.clone()));
    let preview = note_preview(&note.text);
    let body = Node::text([Span {
        dim: note.done,
        ..Span::new(preview.clone()).fg(if note.done { "text.muted" } else { "text.base" })
    }])
    .layout(Layout::default().grow().shrink(true).min_width(0).height(2));
    let icon = |glyph: &str, command: &str| {
        Node::text([Span::new(glyph).fg("text.base").bold()])
            .layout(Layout::default().width(2).shrink(false))
            .on_click(Click::command(command).input(input.clone()))
    };
    let mut actions = Vec::new();
    if note.answer.is_some() || preview.chars().count() >= ROW_CHARS {
        actions.push(icon("▤", ROW_VIEW));
    }
    actions.push(icon("✎", ROW_EDIT));
    actions.push(icon("▶", ROW_SEND));
    actions.push(icon("✖", ROW_DELETE));
    Node::row(vec![check, body, Node::row(actions).gap(1).layout(Layout::default().shrink(false))])
        .gap(2)
        .layout(Layout::default().min_width(0))
}

/// `DialogNoteDetail`: the full question and captured answer as plain text, scrollable.
fn detail(note: &Note) -> Panel {
    let answer = note.answer.as_ref();
    let mut lines = vec![abi::Node::text(vec![
        Span::new(answer.map_or("no answer yet", |answer| answer.text.as_str())).fg("text.base"),
    ])];
    let mut meta = format!("added {}", datetime(note.created));
    if let Some(answer) = answer {
        meta.push_str(&format!(" · answered {}", datetime(answer.time)));
        if answer.truncated == Some(true) {
            meta.push_str(&format!(" · capped at {ANSWER_LIMIT} characters"));
        }
    }
    lines.push(abi::Node::text(vec![Span::new(meta).fg("text.faint")]));
    let body = abi::Node::column(lines).gap(1).padding(1, 1);
    Panel::new("note-detail", vec![Span::new("Prompt note")], body)
        .size(PanelSize::Large)
        .subtitle(note.text.clone())
        .centered()
}

/// `Locale.datetime`: the local date and short time of `ms`, as the TS history dialog shows.
fn datetime(ms: i64) -> String {
    opencode_util::time::Zone::Local.at(ms).map_or_else(String::new, |time| {
        format!("{:02}:{:02} · {}.{}.{}", time.hour, time.minute, time.date.day, time.date.month, time.date.year)
    })
}

fn capped(text: &str, message_id: &str, time: i64) -> NoteAnswer {
    if text.chars().count() <= ANSWER_LIMIT {
        return NoteAnswer { text: text.to_owned(), message_id: message_id.to_owned(), time, truncated: None };
    }
    // A cap on characters, never inside a grapheme the host would render as a replacement char.
    let cut: String = text.chars().take(ANSWER_LIMIT).collect();
    NoteAnswer { text: cut, message_id: message_id.to_owned(), time, truncated: Some(true) }
}

/// The answer is the first completed assistant message after the note's own user message that
/// carries text and no tool call: an intermediate step is not the answer, and a turn that
/// errored produced none. Another user message ends the search.
fn answer_after(
    messages: &[SessionMessageInfo],
    start: usize,
) -> Option<&opencode_api::generated::SessionMessageAssistant> {
    for message in &messages[start.min(messages.len())..] {
        match message {
            SessionMessageInfo::User(_) => return None,
            SessionMessageInfo::Assistant(assistant) => {
                if assistant.time.completed.is_none() {
                    continue;
                }
                if assistant.error.is_some() {
                    continue;
                }
                if assistant.finish.as_ref().is_some_and(|finish| {
                    matches!(finish, opencode_api::generated::SessionMessageAssistantFinish::Error)
                }) {
                    continue;
                }
                let has_tool =
                    assistant.content.iter().any(|part| matches!(part, SessionMessageAssistantContentItem::Tool(_)));
                if has_tool {
                    continue;
                }
                let has_text =
                    assistant.content.iter().any(|part| matches!(part, SessionMessageAssistantContentItem::Text(_)));
                if !has_text {
                    continue;
                }
                return Some(assistant);
            }
            _ => {}
        }
    }
    None
}

/// Matches sent notes to the answers they caused (`pendingAnswers`): each note is anchored on
/// the user message its send produced, and an answer already claimed by another note is not
/// taken twice.
fn pending_answers(notes: &[Note], messages: &[SessionMessageInfo]) -> Vec<(String, NoteAnswer)> {
    let mut waiting: Vec<&Note> = notes
        .iter()
        .filter(|note| note.state == NoteState::Sent && note.answer.is_none() && note.sent_id.is_some())
        .collect();
    waiting.sort_by_key(|note| note.sent_at.unwrap_or(note.updated));
    if waiting.is_empty() {
        return Vec::new();
    }
    let mut claimed: Vec<String> =
        notes.iter().filter_map(|note| note.answer.as_ref().map(|answer| answer.message_id.clone())).collect();
    let mut result = Vec::new();
    for note in waiting {
        let Some(sent_id) = note.sent_id.as_deref() else { continue };
        let Some(start) = messages
            .iter()
            .position(|message| matches!(message, SessionMessageInfo::User(user) if user.id.0 == sent_id))
        else {
            // The echo of the note's own message has not arrived yet; the next completed
            // message retries.
            continue;
        };
        let Some(assistant) = answer_after(messages, start + 1) else { continue };
        if claimed.iter().any(|id| id == &assistant.id.0) {
            continue;
        }
        // Reasoning and tool output stay out of the note: the note mirrors what was asked and
        // shown, not the machinery that produced it.
        let text = assistant
            .content
            .iter()
            .filter_map(|part| match part {
                SessionMessageAssistantContentItem::Text(text) if !text.text.is_empty() => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        if text.is_empty() {
            continue;
        }
        let time = assistant.time.completed.unwrap_or(0.0) as i64;
        claimed.push(assistant.id.0.clone());
        result.push((note.id.clone(), capped(&text, &assistant.id.0, time)));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(id: &str, text: &str, done: bool, created: i64, state: NoteState) -> Note {
        Note {
            id: id.to_owned(),
            text: text.to_owned(),
            done,
            created,
            updated: created,
            state,
            sent_at: None,
            sent_id: None,
            project_id: None,
            location: None,
            answer: None,
        }
    }

    #[test]
    fn ordering_matches_the_ts_notes() {
        let old = note("a", "old", false, 1, NoteState::Open);
        let new = note("b", "new", false, 3, NoteState::Open);
        let done = note("c", "done", true, 9, NoteState::Open);
        let mut list = [old.clone(), new.clone(), done.clone()];
        list.sort_by(|a, b| a.done.cmp(&b.done).then_with(|| b.created.cmp(&a.created)));
        assert_eq!(list.iter().map(|note| note.id.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);

        let answered = Note {
            state: NoteState::Answered,
            sent_at: Some(2),
            answer: Some(NoteAnswer { text: "ans".into(), message_id: "m1".into(), time: 3, truncated: None }),
            ..old.clone()
        };
        let sent = Note { id: "b".into(), state: NoteState::Sent, sent_at: Some(9), ..new.clone() };
        let hand_done = note("d", "hand", true, 8, NoteState::Open);
        let history = history_order(&[hand_done, sent, answered, old]);
        assert_eq!(history[0].state, NoteState::Answered);
        assert_eq!(history[1].state, NoteState::Sent);
        assert_eq!(history[2].id, "a");
        assert!(!history[2].done);
        assert_eq!(history[3].id, "d");
        assert!(history[3].done);
    }

    #[test]
    fn preview_flattens_and_caps() {
        assert_eq!(note_preview("  hello\n  world "), "hello world");
        let long = "x".repeat(ROW_CHARS + 10);
        let preview = note_preview(&long);
        assert_eq!(preview.chars().count(), ROW_CHARS);
        assert!(preview.ends_with('…'));
    }

    fn user(id: &str) -> SessionMessageInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "type": "user", "text": "q", "time": { "created": 1 }
        }))
        .unwrap()
    }

    fn assistant(id: &str, completed: bool, text: &str, tool: bool) -> SessionMessageInfo {
        let mut content = vec![serde_json::json!({ "type": "text", "text": text })];
        if tool {
            content.push(serde_json::json!({
                "type": "tool", "id": format!("{id}-tool"), "name": "read",
                "state": { "status": "completed", "input": {}, "content": [] },
                "time": { "created": 1, "completed": 2 }
            }));
        }
        let mut time = serde_json::json!({ "created": 2 });
        if completed {
            time["completed"] = serde_json::json!(5);
        }
        serde_json::from_value::<Vec<SessionMessageInfo>>(serde_json::json!([{
            "id": id, "type": "assistant", "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "time": time, "content": content
        }]))
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    #[test]
    fn answers_anchor_on_the_sent_user_message() {
        let mut sent = note("n1", "question", true, 1, NoteState::Sent);
        sent.sent_id = Some("u1".to_owned());
        sent.sent_at = Some(2);
        let messages = vec![
            user("u1"),
            assistant("a-intermediate", true, "let me look", true),
            assistant("a-stream", false, "partial", false),
            assistant("a-answer", true, "the answer", false),
            user("u2"),
            assistant("a-other", true, "not mine", false),
        ];
        let matched = pending_answers(&[sent.clone()], &messages);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].1.text, "the answer");
        assert_eq!(matched[0].1.message_id, "a-answer");

        // Another user message ends the search: a note whose own turn failed must not claim it.
        let mut failed = note("n2", "question", true, 1, NoteState::Sent);
        failed.sent_id = Some("u-other".to_owned());
        let messages = vec![user("u-other"), user("u2"), assistant("a-other", true, "x", false)];
        assert!(pending_answers(&[failed], &messages).is_empty());

        // An answer already claimed by another note is not taken twice.
        let mut claimed = note("n3", "q", true, 1, NoteState::Answered);
        claimed.answer =
            Some(NoteAnswer { text: "old".into(), message_id: "a-answer".into(), time: 5, truncated: None });
        let mut second = note("n4", "q2", true, 2, NoteState::Sent);
        second.sent_id = Some("u1".to_owned());
        second.sent_at = Some(3);
        let messages = vec![user("u1"), assistant("a-answer", true, "the answer", false)];
        assert!(pending_answers(&[claimed, second], &messages).is_empty());
    }

    #[test]
    fn a_long_answer_is_capped_and_marked() {
        let long = "x".repeat(ANSWER_LIMIT + 100);
        let answer = capped(&long, "m1", 5);
        assert_eq!(answer.text.chars().count(), ANSWER_LIMIT);
        assert_eq!(answer.truncated, Some(true));
        let short = capped("short", "m1", 5);
        assert_eq!(short.truncated, None);
    }

    #[test]
    fn a_prototype_like_session_id_reads_no_notes() {
        assert_eq!(own_key("__proto__"), None);
        assert_eq!(own_key("constructor"), None);
        assert_eq!(own_key("ses_1"), Some("ses_1"));
    }
}
