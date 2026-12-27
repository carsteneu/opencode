# X09: Session image previews, bands and save

TypeScript: the fork adds a whole image pipeline (`util/session-image-*.ts`,
`component/session-image-bands.tsx`, `dialog-image-preview.tsx`): markdown
image references are lexed and resolved (data URLs, public HTTPS with SSRF
guards, local files, stored `media:` refs), probed against a 4 Mi px budget,
and drawn as full-width bands that stay visible while a turn streams; the
preview dialog saves through a directory prompt (default `~/Downloads`,
unique `wx` publish).

Rust: inline attachment images and tool-result images already render in the
transcript (`routes/session/messages/images.rs`: `data:` bytes decode
locally, `media:` refs fetch by hash, `image_preview` config gates them),
and the media gallery viewer exists (`crate::media`). What is not ported:

- Markdown-body image extraction from assistant text (references in prose
  become previews), including the remote-load SSRF guards of
  `session-image-load.ts`.
- Full-width image bands in the transcript (the Rust client shows bounded
  tiles instead of banded full-width previews).
- The save-image flow from the preview dialog (directory prompt + unique
  publish); the fork's filename sanitization and extension sniffing are not
  in the Rust client.

Reason: these need transcript-row and media-viewer wiring beyond the plugin
ABI (markdown source extraction is a host concern in the Rust client, and the
viewer is native code, not a plugin surface). Porting them belongs with the
media workstream, not the fork-feature plugin port. The guardrails that do
exist in TS (pixel budget, byte caps) are noted here so a future port does
not reintroduce unbounded decodes.
