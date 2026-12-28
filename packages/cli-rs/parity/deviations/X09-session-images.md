# X09: Session image previews, bands and save

TypeScript: the fork adds a whole image pipeline (`util/session-image-*.ts`,
`component/session-image-bands.tsx`, `dialog-image-preview.tsx`): markdown
image references are lexed and resolved (data URLs, public HTTPS with SSRF
guards, local files, stored `media:` refs), probed against a 4 Mi px budget,
and drawn as full-width bands that stay visible while a turn streams; the
preview dialog saves through a directory prompt (default `~/Downloads`,
unique `wx` publish).

Rust: inline attachment images and tool-result images render in the
transcript (`routes/session/messages/images.rs`: `data:` bytes decode
locally, `media:` refs fetch by hash, `image_preview` config gates them),
the media gallery viewer exists (`crate::media`), previews are drawn as
cropped bands under the paint cap (probe, preview height and slices ported),
and markdown-body image references from completed assistant text are
extracted behind `completed + image_preview`: the native parser now reports
each prose/table cell's link spans with its inline source, a link counts as
an image only when its source holds `![alt](href)`, sources are validated
(`validSessionImageUri` including the public-IP guards, `localImagePath`,
directory resolution), deduplicated and bounded at 24. Media tiles
(`SessionMedia`) and markdown bands (`TextImages`) render as siblings, as in
TS, never as substitutes.

The loading itself is ported: local files are bounded at 16 MiB and sniffed,
stored `media:` refs read through the client and must sniff as images, HTTPS
fetches pin DNS to public addresses only (every resolved address must be
public, proxies disabled so the pin cannot be bypassed) and re-validate,
re-resolve and re-pin every redirect hop (at most 3, HTTPS only, via
`image_redirect` + `fetch_once` — never the transport's 126-hop follower),
cap the body at 16 MiB while streaming, allowlist the content type with
identity encoding, and sniff the body. The fetcher also re-validates its
initial URL itself. Bytes land in the row's preview cache, released when the
row clears.

The save flow is ported: the preview dialog's `s` command (modal priority 1,
so it beats a global `s`) opens a busy directory prompt defaulting to
`~/Downloads`; `~` and relative paths resolve against home/cwd (an emptied
field is an error, never the process cwd); the filename is generated from the
sniffed bytes (declared MIME first, subtype hint, then sniff) with the label
scrubbed of separators/controls/bidi, capped at 60, Windows device names
prefixed; the directory is created 0o700 and published uniquely with
`wx`/0o600 (`-2`, `-3`, … on collision). The completion is bound to the
prompt slot and the Tui (not the destroyed Viewer), so success clears the
dialog with a toast and failure clears the busy state with an error toast,
as in TS.

What still differs:

- Visibility residency: TS drops a preview's bytes and aborts its request
  when its last consumer scrolls away (`acquireImagePreview` refcounting).
  The Rust row holds bytes until the row itself is cleared; a tall transcript
  therefore retains more than TS does, but never loads more than it shows.
  The remote timeout is per-hop (15 s each, fresh client per hop) rather
  than one total budget, and there is no 16 KiB response-header cap.
- The image heuristic is a source containment check (`![alt](href)` literal
  in the block source), not TS's lexer: formatted alt text, title attributes,
  reference-style and angle-bracket hrefs are missed, and a code span holding
  the literal in the same block can promote a plain link (all validation and
  budgets still apply, and the URI is already in the message text).
- `data:` sources the probe cannot measure (unknown container) still show
  `No preview` rather than handing bytes to the decoder, as before.
- Local file reads happen synchronously on the row's paint path (bounded at
  16 MiB) where TS awaits `fs/promises`; a slow disk can jank that row.

Reason: residency needs scroll-driven acquire/release wiring in the
transcript rows; the heuristic gap is the native parser's span model (link
spans carry URLs but no image flag). Both are documented here so a future
port does not silently reintroduce unbounded decodes or drop the SSRF guards.
