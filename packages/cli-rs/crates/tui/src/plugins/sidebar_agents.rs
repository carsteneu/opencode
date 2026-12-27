//! The sidebar's agent status block: one row per subagent child of the viewed session.
//!
//! Port of the TS fork's `routes/session/agents-status.ts` and
//! `agents-status-block.tsx`. Rows derive from the parent's `subagent` tool
//! parts, each child's status and transcript (retry state, running tool),
//! with finished rows expiring after ten parent user turns and at most five
//! staying visible. Dismissals persist per parent in the `agents-dismissed`
//! store, as in TS. Clicking a row opens the child session.

use opencode_api::generated::{
    SessionInfo, SessionMessageAssistantContentItem, SessionMessageAssistantToolState, SessionMessageInfo,
};
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{self, Click, Command, Layout, Placement, Route, Span, Wrap};
use opencode_plugin::slot;

use super::{hidden, kept};

use crate::prelude::*;

/// Finished rows expire after this many parent user turns following completion.
const DONE_TURN_EXPIRY: usize = 10;
/// At most this many finished rows stay visible (oldest completion expires first).
const MAX_FINISHED_ROWS: usize = 5;
const ROOT: &str = "agents";
const DISMISSED: &str = "agents-dismissed";
const OPEN: &str = "agents.open";
const DISMISS: &str = "agents.dismiss";
const FOLD: &str = "agents.fold";

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.sidebar.agents", setup }
}

#[derive(Default)]
struct State {
    expanded: Cell<bool>,
    /// The viewed session rows are shown for, so per-session state resets on switch.
    session: RefCell<Option<String>>,
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    setup.storage_key(DISMISSED);
    let state = Rc::new(State::default());
    let open = state.clone();
    setup.command(Command::new(OPEN), move |host, input| {
        if let Some(id) = input.filter(|id| !id.is_empty()) {
            host.navigate(Route::Session { id: id.to_owned() });
        }
        let _ = &open;
    });
    let s = state.clone();
    setup.command(Command::new(DISMISS), move |host, input| {
        let Some(session) = s.current(host) else { return };
        let Some(id) = input.filter(|id| !id.is_empty()) else { return };
        let mut store = dismissed_store(host);
        let list = store.entry(session).or_default();
        if !list.iter().any(|known| known == id) {
            list.push(id.to_owned());
        }
        host.storage_set(DISMISSED, serde_json::to_value(store).expect("the dismissed store encodes"));
    });
    let s = state.clone();
    setup.command(Command::new(FOLD), move |host, _input| {
        let _ = host;
        expanded(&s);
    });

    let s = state.clone();
    setup.surface(Surface::new("agents", Place::Slot(Placement::append(slot::SIDEBAR_CONTENT)), move |cx| {
        let Some(session) = cx.input.slot.as_ref().and_then(|slot| slot.session_id.as_deref()) else {
            return hidden(ROOT);
        };
        let changed = &cx.input.changed;
        if !(changed.all || changed.local || changed.session(session) || changed.list(session)) {
            return kept(ROOT);
        }
        if s.session.borrow().as_deref() != Some(session) {
            *s.session.borrow_mut() = Some(session.to_owned());
            s.expanded.set(true);
        }
        let rows = derive_rows(cx.read, session);
        if rows.is_empty() {
            return hidden(ROOT);
        }
        view(cx.read, &rows, expanded(&s)).with_id(ROOT)
    }));
    Ok(())
}

impl State {
    fn current(&self, host: &dyn abi::Host) -> Option<String> {
        match host.route() {
            abi::Route::Session { id } => Some(id),
            _ => self.session.borrow().clone(),
        }
    }
}

/// Whether the block is expanded; expanded by default, reset per session.
fn expanded(state: &Rc<State>) -> bool {
    state.expanded.get()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentState {
    Running,
    Waiting,
    Done,
    Failed,
}

#[derive(Clone, Debug)]
struct AgentRow {
    id: String,
    title: String,
    agent: String,
    state: AgentState,
    reason: Option<String>,
    detail: Option<String>,
    detail_since: Option<f64>,
    started_at: f64,
}

#[derive(Clone, Debug)]
struct DerivedRow {
    row: AgentRow,
    finished_at: Option<f64>,
}

#[derive(Clone, Debug, Default)]
struct TaskInfo {
    status: TaskStatus,
    error: Option<String>,
    background: bool,
    finished_at: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TaskStatus {
    #[default]
    Streaming,
    Running,
    Completed,
    Error,
}

fn text_of(value: Option<&serde_json::Value>) -> Option<&str> {
    value.and_then(|value| value.as_str())
}

fn last_task_for_child(parent_messages: &[SessionMessageInfo], child_id: &str) -> Option<TaskInfo> {
    let mut found = None;
    for message in parent_messages {
        let SessionMessageInfo::Assistant(assistant) = message else { continue };
        for part in &assistant.content {
            let SessionMessageAssistantContentItem::Tool(tool) = part else { continue };
            if tool.name != "subagent" {
                continue;
            }
            // The child session id only exists once the call carries metadata.
            if matches!(tool.state, SessionMessageAssistantToolState::Streaming(_)) {
                continue;
            }
            let metadata = opencode_tui_ui::tool_info::tool_metadata(&tool.state);
            let child = text_of(metadata.get("sessionID")).or_else(|| text_of(metadata.get("sessionId")));
            if child != Some(child_id) {
                continue;
            }
            let mut info = TaskInfo::default();
            info.status = match &tool.state {
                SessionMessageAssistantToolState::Running(_) => TaskStatus::Running,
                SessionMessageAssistantToolState::Completed(_) => TaskStatus::Completed,
                SessionMessageAssistantToolState::Error(state) => {
                    info.error = Some(state.error.message.clone());
                    TaskStatus::Error
                }
                _ => TaskStatus::Streaming,
            };
            // Background and timeout-promoted subagents complete the part while the child
            // keeps running, so a completed part alone must not read as done.
            info.background = matches!(tool.state, SessionMessageAssistantToolState::Completed(_))
                && text_of(metadata.get("status")) == Some("running");
            info.finished_at = tool.time.completed;
            found = Some(info);
        }
    }
    found
}

fn retry_of(child_messages: Option<&[SessionMessageInfo]>) -> Option<String> {
    let active = child_messages?.iter().rev().find(
        |message| matches!(message, SessionMessageInfo::Assistant(assistant) if assistant.time.completed.is_none()),
    );
    let SessionMessageInfo::Assistant(assistant) = active? else { return None };
    assistant.retry.as_ref().map(|retry| retry.error.message.clone())
}

fn current_tool_detail(child_messages: Option<&[SessionMessageInfo]>) -> Option<(String, f64)> {
    let messages = child_messages?;
    for message in messages.iter().rev() {
        let SessionMessageInfo::Assistant(assistant) = message else { continue };
        for part in assistant.content.iter().rev() {
            let SessionMessageAssistantContentItem::Tool(tool) = part else { continue };
            if !matches!(tool.state, SessionMessageAssistantToolState::Running(_)) {
                continue;
            }
            let metadata = opencode_tui_ui::tool_info::tool_metadata(&tool.state);
            let detail = text_of(metadata.get("title")).unwrap_or(&tool.name).to_owned();
            return Some((detail, tool.time.ran.unwrap_or(tool.time.created)));
        }
        // The newest assistant message decided the detail; older messages are done.
        return None;
    }
    None
}

/// `withTimestampedFallback`: the session's title, or a generated `New session - <time>`.
fn display_title(info: &SessionInfo) -> String {
    if let Some(title) = &info.title {
        if !title.is_empty() {
            return title.clone();
        }
    }
    let kind = if info.parent_id.is_some() { "Child" } else { "New" };
    format!("{kind} session - {}", opencode_util::time::iso(info.time.created as i64).unwrap_or_default())
}

fn parse_title(raw: &str) -> (String, Option<String>) {
    // `(@<agent> subagent)` suffix.
    let Some(start) = raw.rfind(" (@") else { return (raw.to_owned(), None) };
    let rest = &raw[start + 3..];
    let Some(end) = rest.find(" subagent)") else { return (raw.to_owned(), None) };
    let agent = &rest[..end];
    if agent.is_empty() || !agent.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return (raw.to_owned(), None);
    }
    (raw[..start].to_owned(), Some(agent.to_owned()))
}

fn count_turns_after(times: &[f64], threshold: f64) -> usize {
    times.iter().filter(|time| **time > threshold).count()
}

/// The rows of `parent`, as `deriveAgentRows` in TS.
fn derive_rows(read: &dyn abi::Read, parent: &str) -> Vec<AgentRow> {
    let child_ids: Vec<String> = read
        .sessions()
        .into_iter()
        .filter(|session| session.info.parent_id.as_ref().is_some_and(|parent_id| parent_id.0 == parent))
        .map(|session| session.info)
        .collect::<Vec<_>>()
        .iter()
        .map(|info| info.id.0.clone())
        .collect();
    if child_ids.is_empty() {
        return Vec::new();
    }
    let dismissed = dismissed_for(read, parent);
    let mut children: Vec<SessionInfo> = read
        .sessions()
        .into_iter()
        .map(|session| session.info)
        .filter(|info| info.parent_id.as_ref().is_some_and(|parent_id| parent_id.0 == parent))
        .collect();
    children.sort_by(|a, b| a.time.created.partial_cmp(&b.time.created).unwrap_or(std::cmp::Ordering::Equal));

    let mut parent_messages: Vec<SessionMessageInfo> = Vec::new();
    read.messages(parent, &mut |messages| parent_messages = messages.to_vec());
    let mut user_turns: Vec<f64> = parent_messages
        .iter()
        .filter_map(|message| match message {
            SessionMessageInfo::User(user) => Some(user.time.created),
            _ => None,
        })
        .collect();
    user_turns.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let mut rows: Vec<DerivedRow> = Vec::new();
    for child in &children {
        if dismissed.iter().any(|id| id == &child.id.0) {
            continue;
        }
        let (title, parsed_agent) = parse_title(&display_title(child));
        let task = last_task_for_child(&parent_messages, &child.id.0);
        let child_session = read.session(&child.id.0);
        let active = child_session.as_ref().is_some_and(|session| session.status == abi::SessionStatus::Running);
        let mut child_messages: Vec<SessionMessageInfo> = Vec::new();
        if active {
            read.messages(&child.id.0, &mut |messages| child_messages = messages.to_vec());
        }
        let retry = if active { retry_of(Some(&child_messages)) } else { None };
        let activity = if active { current_tool_detail(Some(&child_messages)) } else { None };

        let part_done =
            task.as_ref().is_some_and(|task| task.status == TaskStatus::Completed && !(task.background && active));
        let (state, reason) = if task.as_ref().is_some_and(|task| task.status == TaskStatus::Error) {
            (AgentState::Failed, task.as_ref().and_then(|task| task.error.clone()))
        } else if let Some(retry) = &retry {
            (AgentState::Waiting, Some(retry.clone()))
        } else if part_done {
            (AgentState::Done, None)
        } else if task.as_ref().is_some_and(|task| task.status == TaskStatus::Running) {
            (AgentState::Running, None)
        } else if active {
            (AgentState::Running, None)
        } else {
            (AgentState::Done, None)
        };
        let finished_at = if matches!(state, AgentState::Done | AgentState::Failed) {
            Some(task.as_ref().and_then(|task| task.finished_at).unwrap_or(child.time.updated))
        } else {
            None
        };
        let (detail, detail_since) = if state == AgentState::Running {
            match activity {
                Some((detail, since)) => (Some(detail), Some(since)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        rows.push(DerivedRow {
            row: AgentRow {
                id: child.id.0.clone(),
                title,
                agent: child
                    .agent
                    .as_ref()
                    .map(|agent| agent.0.clone())
                    .or(parsed_agent)
                    .unwrap_or_else(|| "subagent".to_owned()),
                state,
                reason,
                detail,
                detail_since,
                started_at: child.time.created,
            },
            finished_at,
        });
    }

    let mut expired: Vec<String> = Vec::new();
    for derived in &rows {
        if let Some(finished_at) = derived.finished_at
            && count_turns_after(&user_turns, finished_at) >= DONE_TURN_EXPIRY
        {
            expired.push(derived.row.id.clone());
        }
    }
    let mut finished: Vec<&DerivedRow> =
        rows.iter().filter(|derived| derived.finished_at.is_some() && !expired.contains(&derived.row.id)).collect();
    let over = finished.len().saturating_sub(MAX_FINISHED_ROWS);
    if over > 0 {
        finished.sort_by(|a, b| {
            a.finished_at
                .unwrap_or(f64::MAX)
                .partial_cmp(&b.finished_at.unwrap_or(f64::MAX))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for derived in finished.iter().take(over) {
            expired.push(derived.row.id.clone());
        }
    }
    rows.into_iter().filter(|derived| !expired.contains(&derived.row.id)).map(|derived| derived.row).collect()
}

fn dismissed_store(read: &dyn abi::Read) -> std::collections::BTreeMap<String, Vec<String>> {
    read.storage_get(DISMISSED).and_then(|value| serde_json::from_value(value).ok()).unwrap_or_default()
}

fn dismissed_for(read: &dyn abi::Read, parent: &str) -> Vec<String> {
    dismissed_store(read).get(parent).cloned().unwrap_or_default()
}

fn format_duration(ms: f64) -> String {
    let total = (ms.max(0.0) / 1000.0) as i64;
    if total < 60 {
        return format!("{total}s");
    }
    let seconds = total % 60;
    let minutes = (total / 60) % 60;
    let hours = total / 3600;
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        format!("{}…", text.chars().take(max.saturating_sub(1)).collect::<String>())
    }
}

fn titlecase(text: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for ch in text.chars() {
        if upper && ch.is_alphanumeric() {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
            upper = !ch.is_alphanumeric();
        }
    }
    out
}

fn view(_read: &dyn abi::Read, rows: &[AgentRow], open: bool) -> Node {
    let active = rows.iter().filter(|row| matches!(row.state, AgentState::Running | AgentState::Waiting)).count();
    let now = now_ms() as f64;
    let mut header_spans = vec![Span::new("Agents").fg("text.base").bold(), Span::new(" ")];
    header_spans.push(Span::new(format!("{active}/{} active", rows.len())).fg(if active > 0 {
        "text.action.primary.base"
    } else {
        "text.muted"
    }));
    header_spans.push(Span::new(format!(" {}", if open { "collapse" } else { "expand" })).fg("text.muted"));
    let header =
        Node::text(header_spans).layout(Layout::default().shrink(false)).on_click(Click::command(FOLD).on_down());
    let mut children = vec![header];
    if open {
        children.extend(rows.iter().map(|row| row_node(row, now)));
    }
    Node::column(children)
}

fn row_node(row: &AgentRow, now: f64) -> Node {
    let (color, label) = match row.state {
        AgentState::Running => ("text.action.primary.base", "running".to_owned()),
        AgentState::Waiting => {
            ("text.feedback.warning.base", format!("waiting: {}", row.reason.as_deref().unwrap_or("unknown")))
        }
        AgentState::Failed => {
            ("text.feedback.error.base", format!("failed: {}", row.reason.as_deref().unwrap_or("unknown")))
        }
        AgentState::Done => ("text.feedback.success.base", "done".to_owned()),
    };
    let marker = if row.state == AgentState::Done { "✓" } else { "◗" };
    let mut spans = vec![Span::new(truncate(&row.title, 32)).fg("text.base"), Span::new(" ")];
    if row.agent != "subagent" {
        spans.push(Span::new(format!("@{}", titlecase(&row.agent))).fg("text.muted"));
        spans.push(Span::new(" "));
    }
    spans.push(Span::new(format!("{marker} {label}")).fg(color));
    if row.state == AgentState::Running {
        let elapsed = format_duration(now - row.detail_since.unwrap_or(row.started_at));
        let detail = row.detail.as_ref().map_or_else(String::new, |detail| format!(" · {detail}"));
        spans.push(Span::new(format!("{detail} · {elapsed}")).fg("text.muted"));
    }
    if row.state == AgentState::Failed {
        spans.push(Span::new(format!(" {}", truncate(row.reason.as_deref().unwrap_or(""), 60))).fg("text.muted"));
    }
    let main = Node::text(spans)
        .wrap(Wrap::None)
        .layout(Layout::default().grow().shrink(true).min_width(0))
        .on_click(Click::command(OPEN).input(row.id.clone()));
    let dismiss = Node::text([Span::new("✕").fg("text.muted")])
        .layout(Layout::default().shrink(false))
        .on_click(Click::command(DISMISS).input(row.id.clone()));
    Node::row(vec![main, dismiss]).gap(1).layout(Layout::default().min_width(0))
}

fn now_ms() -> i64 {
    opencode_util::time::now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, parent: Option<&str>, created: f64, updated: f64) -> SessionInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "parentID": parent, "projectID": "p", "agent": null,
            "cost": 0, "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            "time": { "created": created, "updated": updated },
            "title": null, "location": { "directory": "/p" }
        }))
        .unwrap()
    }

    fn user(id: &str, created: f64) -> SessionMessageInfo {
        serde_json::from_value::<Vec<SessionMessageInfo>>(serde_json::json!([
            { "id": id, "type": "user", "text": "hi", "time": { "created": created } }
        ]))
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    fn subagent_call(
        id: &str,
        child: &str,
        status: &str,
        completed: Option<f64>,
        metadata_status: Option<&str>,
    ) -> SessionMessageInfo {
        let mut metadata = serde_json::json!({ "sessionID": child });
        if let Some(value) = metadata_status {
            metadata["status"] = serde_json::json!(value);
        }
        let mut time = serde_json::json!({ "created": 1 });
        if let Some(done) = completed {
            time["completed"] = serde_json::json!(done);
        }
        serde_json::from_value::<Vec<SessionMessageInfo>>(serde_json::json!([{
            "id": id, "type": "assistant", "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "time": { "created": 1 },
            "content": [{
                "type": "tool", "id": format!("{id}-tool"), "name": "subagent",
                "state": { "status": status, "input": {}, "content": [], "metadata": metadata },
                "time": time
            }]
        }]))
        .unwrap()
        .into_iter()
        .next()
        .unwrap()
    }

    struct Fake {
        sessions: Vec<(SessionInfo, abi::SessionStatus)>,
        messages: std::collections::HashMap<String, Vec<SessionMessageInfo>>,
        dismissed: Vec<String>,
    }

    impl abi::Read for Fake {
        fn theme_mode(&self) -> abi::ThemeMode {
            abi::ThemeMode::Dark
        }
        fn color(&self, _token: &str) -> Option<abi::Rgba> {
            None
        }
        fn session(&self, id: &str) -> Option<abi::Session> {
            self.sessions
                .iter()
                .find(|(info, _)| info.id.0 == id)
                .map(|(info, status)| abi::Session { info: info.clone(), status: *status })
        }
        fn sessions(&self) -> Vec<abi::Session> {
            self.sessions.iter().map(|(info, status)| abi::Session { info: info.clone(), status: *status }).collect()
        }
        fn messages(&self, id: &str, visit: &mut dyn FnMut(&[SessionMessageInfo])) {
            visit(self.messages.get(id).map(Vec::as_slice).unwrap_or(&[]));
        }
        fn storage_get(&self, key: &str) -> Option<serde_json::Value> {
            (key == DISMISSED).then(|| serde_json::json!({ "parent": self.dismissed }))
        }
    }

    #[test]
    fn duration_formats_like_ts() {
        assert_eq!(format_duration(0.0), "0s");
        assert_eq!(format_duration(59_000.0), "59s");
        assert_eq!(format_duration(61_000.0), "1:01");
        assert_eq!(format_duration(3_661_000.0), "1:01:01");
    }

    #[test]
    fn title_suffix_parses_the_agent() {
        assert_eq!(parse_title("Fix it (@explore subagent)"), ("Fix it".to_owned(), Some("explore".to_owned())));
        assert_eq!(parse_title("Plain title"), ("Plain title".to_owned(), None));
    }

    #[test]
    fn a_completed_background_part_is_not_done_while_the_child_runs() {
        let fake = Fake {
            sessions: vec![
                (session("parent", None, 1.0, 1.0), abi::SessionStatus::Idle),
                (session("child", Some("parent"), 2.0, 3.0), abi::SessionStatus::Running),
            ],
            messages: [(
                "parent".to_owned(),
                vec![subagent_call("m1", "child", "completed", Some(4.0), Some("running"))],
            )]
            .into(),
            dismissed: Vec::new(),
        };
        let rows = derive_rows(&fake, "parent");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, AgentState::Running);
    }

    #[test]
    fn finished_rows_expire_after_ten_parent_turns() {
        let mut messages = vec![subagent_call("m1", "child", "completed", Some(5.0), None)];
        for turn in 0..11 {
            messages.push(user(&format!("u{turn}"), 10.0 + turn as f64));
        }
        let fake = Fake {
            sessions: vec![
                (session("parent", None, 1.0, 1.0), abi::SessionStatus::Idle),
                (session("child", Some("parent"), 2.0, 3.0), abi::SessionStatus::Idle),
            ],
            messages: [("parent".to_owned(), messages)].into(),
            dismissed: Vec::new(),
        };
        assert!(derive_rows(&fake, "parent").is_empty());
    }

    #[test]
    fn dismissed_children_never_show() {
        let fake = Fake {
            sessions: vec![
                (session("parent", None, 1.0, 1.0), abi::SessionStatus::Idle),
                (session("child", Some("parent"), 2.0, 3.0), abi::SessionStatus::Idle),
            ],
            messages: std::collections::HashMap::new(),
            dismissed: vec!["child".to_owned()],
        };
        assert!(derive_rows(&fake, "parent").is_empty());
    }
}
