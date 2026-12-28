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
directory resolution), deduplicated and bounded at 24, and shown through the
plain band row — or as rich-media tiles when that flag is on. What is still
not ported:

- The remote fetch itself: validated HTTPS sources are extracted but not yet
  loaded over the network (the TS preview cache with refcounted acquire/
  release, redirect and SSRF-checked download does not exist here), so a
  remote markdown image currently has no bytes to draw.
- Local-file and stored-`media:` loading for markdown sources (only inline
  `data:` sources decode today), and the visibility residency that drops
  off-screen previews.
- The save-image flow from the preview dialog (directory prompt + unique
  publish); the fork's filename sanitization and extension sniffing are not
  in the Rust client.

Reason: these need transcript-row and media-viewer wiring beyond the plugin
ABI (markdown source extraction is a host concern in the Rust client, and the
viewer is native code, not a plugin surface). Porting them belongs with the
media workstream, not the fork-feature plugin port. The guardrails that do
exist in TS (pixel budget, byte caps) are noted here so a future port does
not reintroduce unbounded decodes.
