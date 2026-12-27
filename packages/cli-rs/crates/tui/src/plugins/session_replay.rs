//! The replay pane: one card per completed edit/write/patch call, with its diff.
//!
//! Port of the TS fork's `util/replay.ts` and `component/session-replay.tsx`.
//! The ledger (sanitized, byte-bounded patches) derives from the session's
//! messages; a pane toggle shows it beside the transcript. The pane has no
//! native column in the Rust frame yet (see the deviation), so the toggle
//! opens it as a session panel surface instead.

use opencode_api::generated::{
    SessionMessageAssistantContentItem, SessionMessageAssistantToolState, SessionMessageInfo,
};
use opencode_plugin::abi::v2::{Node, Place, Source, Surface};
use opencode_plugin::abi::{self, Command, Layout, Span, Wrap};
use opencode_plugin::slot;
use opencode_tui_ui::tool_info::{canonical_tool_name, tool_metadata};

use super::{hidden, kept};

use crate::prelude::*;

const PATCH_MAX_LINES: usize = 200;
const PATCH_MAX_LINE_WIDTH: usize = 400;
const PATCH_MAX_BYTES: usize = 200_000;
const MAX_STEPS: usize = 50;
const ROOT: &str = "replay";
const TOGGLE: &str = "session.replay.toggle";

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.session.replay", setup }
}

#[derive(Default)]
struct State {
    /// Steps per session as last derived, keyed by a signature of the transcript
    /// shape, so a streaming turn does not re-derive the ledger per token.
    ledger: RefCell<Vec<(String, String, Vec<ReplayStep>)>>,
    /// Sessions whose replay is open, persisted under `replay`.{open}` like TS.
    open: RefCell<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
struct ReplayStep {
    index: usize,
    tool: String,
    file_path: String,
    patch: Option<String>,
    time: Option<f64>,
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    setup.storage_key("replay");
    let state = Rc::new(State::default());
    let s = state.clone();
    setup.command(Command::new(TOGGLE).title("Toggle replay pane").group("Session").palette(), move |host, _| {
        let Some(session) = routed_session(host) else { return };
        let mut open = s.open.borrow_mut();
        match open.iter().position(|known| known == &session) {
            Some(at) => {
                open.remove(at);
                persist(host, &open);
                host.close_panel("replay");
            }
            None => {
                if host.info().size.0 < 120 {
                    host.toast(abi::Toast::new(abi::Variant::Warning, "Terminal too narrow for replay pane"));
                    return;
                }
                open.push(session.clone());
                persist(host, &open);
                host.open_panel(abi::interact::OpenPanel::new("replay").session(session));
            }
        }
    });
    // Seed the persisted open set once: the panel opens where TS would show it
    // (wide enough), never mind's the frame collision the deviation records.
    let s = state.clone();
    let panel = Surface::new("replay", Place::Panel("replay".to_owned()), move |cx| {
        let Some(session) = cx.input.slot.as_ref().and_then(|slot| slot.session_id.as_deref()) else {
            return hidden(ROOT);
        };
        let changed = &cx.input.changed;
        if !(changed.all || changed.local || changed.list(session)) {
            return kept(ROOT);
        }
        let mut messages: Vec<SessionMessageInfo> = Vec::new();
        cx.read.messages(session, &mut |loaded| messages = loaded.to_vec());
        let signature = sig(&messages);
        let mut ledger = s.ledger.borrow_mut();
        let steps = match ledger
            .iter()
            .position(|(known_session, known_sig, _)| known_session == session && known_sig == &signature)
        {
            Some(at) => {
                let entry = ledger.remove(at);
                let steps = entry.2.clone();
                ledger.insert(0, entry);
                steps
            }
            None => {
                let steps = replay_steps(&messages);
                ledger.insert(0, (session.to_owned(), signature, steps.clone()));
                ledger.truncate(4);
                steps
            }
        };
        view(&steps).with_id(ROOT)
    });
    setup.surface(panel);
    // The slot surface mirrors the panel for hosts that mount panels on slots later;
    // today it stays hidden so the pane never draws twice.
    let _ = slot::SESSION_PANEL;
    Ok(())
}

fn routed_session(host: &dyn abi::Host) -> Option<String> {
    match host.route() {
        abi::Route::Session { id } => Some(id),
        _ => None,
    }
}

fn persist(host: &dyn abi::Host, open: &[String]) {
    let map: std::collections::BTreeMap<String, bool> = open.iter().map(|session| (session.clone(), true)).collect();
    host.storage_set("replay", serde_json::json!({ "open": map }));
}

/// A signature of the transcript shape the ledger derives from: appended
/// messages, new tool parts and status changes move it, text deltas do not.
fn sig(messages: &[SessionMessageInfo]) -> String {
    let mut out = String::new();
    for message in messages {
        match message {
            SessionMessageInfo::Assistant(assistant) => {
                out.push_str(&assistant.id.0);
                out.push(':');
                for part in &assistant.content {
                    match part {
                        SessionMessageAssistantContentItem::Tool(tool) => {
                            out.push_str(&tool.id);
                            out.push_str(tool.state.status());
                        }
                        SessionMessageAssistantContentItem::Text(_) => out.push('t'),
                        SessionMessageAssistantContentItem::Reasoning(_) => out.push('r'),
                        SessionMessageAssistantContentItem::Unknown(_) => out.push('?'),
                    }
                }
                out.push('|');
            }
            other => {
                out.push_str(other.id());
                out.push('|');
            }
        }
    }
    out
}

trait Status {
    fn status(&self) -> &'static str;
}

impl Status for SessionMessageAssistantToolState {
    fn status(&self) -> &'static str {
        match self {
            SessionMessageAssistantToolState::Streaming(_) => "streaming",
            SessionMessageAssistantToolState::Running(_) => "running",
            SessionMessageAssistantToolState::Completed(_) => "completed",
            SessionMessageAssistantToolState::Error(_) => "error",
            SessionMessageAssistantToolState::Unknown(_) => "unknown",
        }
    }
}

/// Session content is untrusted: strip ANSI/OSC sequences, C0/C1 control
/// characters and bidi overrides so nothing renders beyond plain text.
fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => {
                // CSI: ESC [ params final; OSC: ESC ] ... (BEL | ESC \).
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        for next in chars.by_ref() {
                            if ('\u{40}'..='\u{7e}').contains(&next) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        for next in chars.by_ref() {
                            if next == '\u{7}' {
                                break;
                            }
                            if next == '\u{1b}' {
                                let _ = chars.next();
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            '\0'..='\u{8}'
            | '\u{b}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn bound_patch(patch: &str) -> String {
    if patch.len() <= PATCH_MAX_BYTES {
        return patch.to_owned();
    }
    // Bounded before any splitting: cut at the last newline within the budget.
    let mut cut = PATCH_MAX_BYTES;
    while cut > 0 && !patch.is_char_boundary(cut) {
        cut -= 1;
    }
    match patch[..cut].rfind('\n') {
        Some(at) if at > 0 => patch[..at].to_owned(),
        _ => patch[..cut].to_owned(),
    }
}

fn clamp_line_widths(patch: &str, max_width: usize) -> String {
    if max_width == 0 {
        return patch.to_owned();
    }
    patch
        .lines()
        .map(|line| {
            if line.chars().count() > max_width {
                format!("{}…", line.chars().take(max_width).collect::<String>())
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize)> {
    let rest = line.strip_prefix("@@")?;
    let (ranges, _) = rest.split_once("@@")?;
    let parts: Vec<&str> = ranges.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    let parse = |part: &str, sign: char| -> Option<(usize, usize)> {
        let part = part.strip_prefix(sign)?;
        match part.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((part.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = parse(parts[0], '-')?;
    let (new_start, new_count) = parse(parts[1], '+')?;
    Some((old_start, old_count, new_start, new_count))
}

const TRUNCATED: &str = "… (truncated)";

fn clamp_lines(patch: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = patch.lines().collect();
    if lines.len() <= max_lines {
        return patch.to_owned();
    }
    let mut hunk = None;
    for index in (0..max_lines.min(lines.len())).rev() {
        if parse_hunk_header(lines[index]).is_some() {
            hunk = Some(index);
            break;
        }
    }
    let kept: Vec<&str> = lines.iter().take(max_lines - 1).copied().collect();
    let Some(hunk) = hunk else {
        return format!("{}\n{TRUNCATED}", kept.join("\n"));
    };
    // The cut may land inside a hunk body: the diff parser validates hunk line
    // counts strictly, so rewrite them and keep the notice as a context line.
    let (old_start, old_declared, new_start, new_declared) = parse_hunk_header(lines[hunk]).unwrap();
    let body: Vec<&str> = lines[hunk + 1..max_lines - 1].to_vec();
    let old_kept = body.iter().filter(|line| line.starts_with(' ') || line.starts_with('-')).count();
    let new_kept = body.iter().filter(|line| line.starts_with(' ') || line.starts_with('+')).count();
    if old_kept == old_declared && new_kept == new_declared {
        return format!("{}\n{TRUNCATED}", kept.join("\n"));
    }
    let mut out: Vec<String> = lines[..hunk].iter().map(|line| (*line).to_owned()).collect();
    out.push(format!("@@ -{old_start},{} +{new_start},{} @@", old_kept + 1, new_kept + 1));
    out.extend(body.iter().map(|line| (*line).to_owned()));
    out.push(format!(" {TRUNCATED}"));
    out.join("\n")
}

/// `clampReplayPatch`: per-line width first, then the line count with hunk counts rewritten.
fn clamp_patch(patch: &str) -> String {
    clamp_lines(&clamp_line_widths(patch, PATCH_MAX_LINE_WIDTH), PATCH_MAX_LINES)
}

/// `compactReplayPatch`: unified-diff-aware context trimming (git -U2), headers recomputed.
fn compact_patch(patch: &str, context: i64) -> String {
    let lines: Vec<&str> = patch.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let Some(header) = parse_hunk_header(lines[index]) else {
            out.push(lines[index].to_owned());
            index += 1;
            continue;
        };
        let mut end = index + 1;
        while end < lines.len() && parse_hunk_header(lines[end]).is_none() {
            end += 1;
        }
        out.extend(compact_hunk(lines[index], header, &lines[index + 1..end], context));
        index = end;
    }
    out.join("\n")
}

fn compact_hunk(header_line: &str, header: (usize, usize, usize, usize), body: &[&str], context: i64) -> Vec<String> {
    let is_change = |line: &str| !line.is_empty() && !line.starts_with(' ') && !line.starts_with('\\');
    let changes: Vec<usize> =
        body.iter().enumerate().filter(|(_, line)| is_change(line)).map(|(index, _)| index).collect();
    let mut kept = vec![false; body.len()];
    for change in &changes {
        let lo = (*change as i64 - context).max(0) as usize;
        let hi = ((*change as i64 + context).min(body.len() as i64 - 1).max(0)) as usize;
        for spot in &mut kept[lo..=hi] {
            *spot = true;
        }
    }
    if context < 0 || changes.is_empty() || kept.iter().all(|kept| *kept) {
        let mut out = vec![header_line.to_owned()];
        out.extend(body.iter().map(|line| (*line).to_owned()));
        return out;
    }
    let (old_start, _, new_start, _) = header;
    let mut old_prefix = vec![0usize; body.len() + 1];
    let mut new_prefix = vec![0usize; body.len() + 1];
    for (index, line) in body.iter().enumerate() {
        old_prefix[index + 1] = old_prefix[index] + usize::from(line.starts_with(' ') || line.starts_with('-'));
        new_prefix[index + 1] = new_prefix[index] + usize::from(line.starts_with(' ') || line.starts_with('+'));
    }
    let mut result = Vec::new();
    let mut index = 0;
    while index < kept.len() {
        if !kept[index] {
            index += 1;
            continue;
        }
        let mut run_end = index;
        while run_end + 1 < kept.len() && kept[run_end + 1] {
            run_end += 1;
        }
        let run_old = old_start + old_prefix[index];
        let run_new = new_start + new_prefix[index];
        result.push(format!(
            "@@ -{run_old},{} +{run_new},{} @@",
            old_prefix[run_end + 1] - old_prefix[index],
            new_prefix[run_end + 1] - new_prefix[index]
        ));
        for line in &body[index..=run_end] {
            result.push((*line).to_owned());
        }
        index = run_end + 1;
    }
    result
}

fn record_string(map: &indexmap::IndexMap<String, serde_json::Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|value| value.as_str()).map(str::to_owned)
}

fn content_patch(input: &indexmap::IndexMap<String, serde_json::Value>) -> Option<String> {
    let content = record_string(input, "content")?;
    let lines: Vec<&str> = content.lines().collect();
    let mut out = format!("@@ -0,0 +1,{} @@\n", lines.len());
    for line in &lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    Some(out.trim_end_matches('\n').to_owned())
}

/// One tool part's changes: the patch tool reports every touched file under
/// `metadata.files`; legacy edit/write report one file.
fn changes(tool: &opencode_api::generated::SessionMessageAssistantTool) -> Vec<(String, Option<String>)> {
    let SessionMessageAssistantToolState::Completed(state) = &tool.state else { return Vec::new() };
    let metadata = tool_metadata(&tool.state);
    let input = &state.input;
    let input_path = record_string(input, "path")
        .or_else(|| record_string(input, "filePath"))
        .or_else(|| record_string(input, "file_path"))
        .unwrap_or_default();
    let files = metadata.get("files").and_then(|value| value.as_array());
    let Some(files) = files.filter(|files| !files.is_empty()) else {
        let patch = record_string(&metadata, "diff").or_else(|| content_patch(input));
        return vec![(input_path, patch)];
    };
    let shared_diff = (files.len() == 1).then(|| record_string(&metadata, "diff")).flatten();
    files
        .iter()
        .map(|entry| {
            let record = entry.as_object();
            let file = record
                .and_then(|record| record.get("file"))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| input_path.clone());
            let patch = record
                .and_then(|record| record.get("patch"))
                .and_then(|value| value.as_str())
                .map(str::to_owned)
                .or_else(|| shared_diff.clone())
                .or_else(|| (files.len() == 1).then(|| content_patch(input)).flatten());
            (file, patch)
        })
        .collect()
}

/// Completed edit/write/patch changes of a session, oldest first, one step per file.
fn replay_steps(messages: &[SessionMessageInfo]) -> Vec<ReplayStep> {
    let mut steps = Vec::new();
    for message in messages {
        let SessionMessageInfo::Assistant(assistant) = message else { continue };
        for part in &assistant.content {
            let SessionMessageAssistantContentItem::Tool(tool) = part else { continue };
            let name = canonical_tool_name(&tool.name);
            if !matches!(name, "edit" | "write" | "patch") {
                continue;
            }
            if !matches!(tool.state, SessionMessageAssistantToolState::Completed(_)) {
                continue;
            }
            let time = tool.time.completed.or(tool.time.ran).unwrap_or(assistant.time.created);
            for (file, patch) in changes(tool) {
                steps.push(ReplayStep {
                    index: steps.len() + 1,
                    tool: name.to_owned(),
                    file_path: sanitize(&file),
                    patch: patch.map(|patch| sanitize(&bound_patch(&patch))),
                    time: Some(time),
                });
            }
        }
    }
    steps
}

fn replay_file_name(file_path: &str) -> String {
    if file_path.is_empty() {
        return String::new();
    }
    // Session paths can come from another platform; split on both separators.
    let trimmed = file_path.trim_end_matches(['/', '\\']);
    trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed).to_owned()
}

fn time_label(time: Option<f64>) -> String {
    let Some(ms) = time else { return String::new() };
    opencode_util::time::Zone::Local
        .at(ms as i64)
        .map(|at| format!("{:02}:{:02}:{:02}", at.hour, at.minute, at.second))
        .unwrap_or_default()
}

fn view(steps: &[ReplayStep]) -> Node {
    let total = steps.len();
    let visible: &[ReplayStep] = if total > MAX_STEPS { &steps[total - MAX_STEPS..] } else { steps };
    let mut children = vec![Node::text(vec![
        Span::new("Replay").fg("text.base").bold(),
        Span::new(format!(" {} {}", total, if total == 1 { "step" } else { "steps" })).fg("text.muted"),
    ])];
    if visible.is_empty() {
        children.push(Node::text([Span::new("no edits in this session").fg("text.muted")]));
    }
    for step in visible {
        children.push(card(step, total));
    }
    Node::scroll(vec![Node::column(children).gap(1).padding(1, 1)])
}

fn card(step: &ReplayStep, total: usize) -> Node {
    let name = {
        let name = replay_file_name(&step.file_path);
        if name.is_empty() { "session".to_owned() } else { name }
    };
    let mut lines = vec![
        Node::text([Span::new(format!("{}/{} {}", step.index, total, step.tool)).fg("text.base")]).wrap(Wrap::None),
        Node::text([Span::new(name).fg("text.base")]).wrap(Wrap::None),
        Node::text([Span::new(time_label(step.time)).fg("text.muted")]).wrap(Wrap::None),
    ];
    match &step.patch {
        Some(patch) => {
            let compacted = compact_patch(&clamp_patch(patch), 2);
            lines.push(Node::diff(Source::Text(compacted)).wrap(abi::Wrap::Char));
        }
        None => lines.push(Node::text([Span::new("(no diff recorded)").fg("text.muted")])),
    }
    Node::column(lines).gap(0).padding(1, 0).layout(Layout::default().min_width(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(value: serde_json::Value) -> Vec<SessionMessageInfo> {
        serde_json::from_value(value).unwrap()
    }

    fn edit_tool(id: &str, name: &str, patch: &str) -> serde_json::Value {
        serde_json::json!([{
            "id": format!("m{id}"), "type": "assistant", "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "time": { "created": 1 },
            "content": [{
                "type": "tool", "id": format!("t{id}"), "name": name,
                "state": {
                    "status": "completed",
                    "input": { "path": "src/main.rs" },
                    "content": [],
                    "metadata": { "diff": patch }
                },
                "time": { "created": 1, "completed": 7 }
            }]
        }])
    }

    #[test]
    fn sanitize_strips_ansi_osc_and_controls() {
        assert_eq!(sanitize("a\u{1b}[31mred\u{1b}[0m b"), "ared b");
        assert_eq!(sanitize("x\u{1b}]8;;http://e\u{7}y"), "xy");
        assert_eq!(sanitize("a\u{202e}b\u{0}c"), "abc");
    }

    #[test]
    fn only_completed_edits_become_steps() {
        let steps = replay_steps(&messages(edit_tool("1", "edit", "@@ -1,1 +1,1 @@\n-a\n+b\n")));
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].tool, "edit");
        assert_eq!(steps[0].file_path, "src/main.rs");
        assert_eq!(steps[0].time, Some(7.0));
        // apply_patch canonicalizes to patch (v2 rename).
        let steps = replay_steps(&messages(edit_tool("2", "apply_patch", "@@ -0,0 +1,1 @@\n+x\n")));
        assert_eq!(steps[0].tool, "patch");
        let steps = replay_steps(&messages(edit_tool("3", "read", "")));
        assert!(steps.is_empty());
    }

    #[test]
    fn compaction_recomputes_hunk_headers() {
        let patch = "@@ -1,7 +1,7 @@\n a\n b\n c\n-old\n+new\n d\n e\n f\n";
        let compacted = compact_patch(patch, 2);
        // Context 2 keeps b..e around the change; the header counts are
        // recomputed from the kept body (old: b, c, -old, d, e = 5).
        assert_eq!(compacted, "@@ -2,5 +2,5 @@\n b\n c\n-old\n+new\n d\n e");
    }

    #[test]
    fn clamping_rewrites_a_cut_hunk_header() {
        let mut patch = String::from("@@ -1,3 +1,3 @@\n-old\n+new1\n+new2\n");
        for line in 0..300 {
            patch.push_str(&format!(" ctx{line}\n"));
        }
        let clamped = clamp_patch(&patch);
        let lines: Vec<&str> = clamped.lines().collect();
        assert_eq!(lines.len(), PATCH_MAX_LINES);
        // The notice rides inside the hunk as a context line, counts rewritten.
        assert_eq!(lines[lines.len() - 1], format!(" {TRUNCATED}"));
    }

    #[test]
    fn a_write_without_a_diff_synthesizes_a_full_add() {
        let value = serde_json::json!([{
            "id": "m1", "type": "assistant", "agent": "build",
            "model": { "providerID": "p", "id": "m" }, "time": { "created": 1 },
            "content": [{
                "type": "tool", "id": "t1", "name": "write",
                "state": {
                    "status": "completed",
                    "input": { "path": "a.txt", "content": "one\ntwo" },
                    "content": []
                },
                "time": { "created": 1, "completed": 2 }
            }]
        }]);
        let steps = replay_steps(&messages(value));
        assert_eq!(steps[0].patch.as_deref(), Some("@@ -0,0 +1,2 @@\n+one\n+two"));
    }
}
