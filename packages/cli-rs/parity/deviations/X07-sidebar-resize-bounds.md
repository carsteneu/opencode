# X07: Sidebar resize bounds

TypeScript: `clampSessionSidebarWidth(width, total)` clamps a dragged sidebar between
`SESSION_SIDEBAR_MIN_WIDTH` (32) and `SESSION_SIDEBAR_MAX_WIDTH` (72), and never below
`total - SESSION_CONTENT_MIN_WIDTH` (44) of transcript. The width persists in the layout
store (`sidebarWidth`).

Rust: the drag, the persistence and the 72 ceiling are the same (`PaneResize` in
`crates/tui/src/frame/resize.rs`, `sidebar_rules` in `crates/tui/src/frame/mod.rs`), but the
floor is `SESSION_SIDEBAR_MIN_WIDTH = 36` and the room check uses the content's *preferred*
width (64) instead of its minimum (44): `clamp_sidebar_width` in
`crates/tui/src/frame/layout.rs` is `36.max(width.min(72).min(room - 64))`. A sidebar saved
at 33 columns by the TS client therefore shows at 36 in the Rust client, and a narrow
terminal keeps more transcript than the TS client would leave it.

Reason: the Rust sidebar sections (context, MCP, todo, notes) need the extra columns to
stay readable; the constants predate this port and changing them is a layout decision for
the maintainer, not part of the fork-feature port. The drag handle, collapse threshold
(half the minimum) and restart persistence already match.
