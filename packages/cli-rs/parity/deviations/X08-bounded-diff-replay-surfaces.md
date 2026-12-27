# X08: Bounded diff and replay surfaces

TypeScript: `BoundedDiff` (`component/bounded-diff.tsx`) wraps every patch the
fork renders: over the `diff-preview` budgets (100 KiB or 500 changed lines)
it shows a head/tail preview with a `Preview limited (…)` notice and a
click-to-expand affordance, never a partial patch. `SessionReplay` is a
resizable column beside the sidebar (`session.replay.toggle`, width persisted
in the layout store), cards following the newest edit.

Rust: the measurement and preview (`plugins/bounded_diff.rs`: `measure_diff`,
`create_diff_preview`, `summarize_diff_set`, the same budgets) are ported, and
the replay ledger (sanitize/bound/clamp/compact, `plugins/session_replay.rs`)
renders through the `Node::Diff` view. Two surface differences remain:

- The diff viewer (`plugins/diffs/`) keeps its own loading bounds; it does not
  yet consult the bounded-diff preview for its cards, so an oversized patch
  there is fetched and windowed by the viewer's own rules rather than
  summarized by the fork's notice. Wiring the preview into the viewer is a
  viewer change, not a port gap in the measurement itself.
- The replay pane has no native column in the Rust frame (no
  `SESSION_REPLAY_WIDTH` layout slot), so `session.replay.toggle` opens the
  ledger as a session panel surface. The toggle refuses under 120 columns,
  as TS does; the persisted open set uses the same `replay` store shape.

Reason: both are frame/surface wiring decisions for the maintainer. The
behaviour that can be measured without them (limits, preview text, ledger
derivation) is ported and tested.
