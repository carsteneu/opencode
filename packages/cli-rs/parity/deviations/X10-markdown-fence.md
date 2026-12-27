# X10: Default fence language

TypeScript: `withDefaultFenceLanguage` (`util/markdown-fence.ts`) rewrites a
top-level untagged backtick fence's opening line to name `bash`, so the pinned
renderer highlights the block instead of one flat colour. It lexes with
`marked` so a fence a list or blockquote could claim keeps its line; indented
code and tilde fences never match; input over 64 KiB is left alone.

Rust: `tag_untagged_code_blocks` in `crates/ui/src/markdown.rs` already
rewrites untagged fenced *and* indented blocks to carry a tag, driven by the
parsed blocks (`ShownBlock::Code` with `has_info: false`) rather than a
re-lex — the container question is answered by the parser. Two differences
follow:

- The tag is a synthetic language (`PLAIN_FENCE_LANG`, for Find counting),
  not `bash`: an untagged block renders in the plain code view, not
  highlighted as bash. Highlighting untagged fences as bash would change
  what the user sees for every untagged block in every message.
- Indented code blocks are also fenced and tagged, where TS leaves them
  alone.

Reason: the Rust markdown pipeline needs the tag for its own Find/render
machinery; retagging untagged prose fences as `bash` is a rendering decision
for the maintainer. The lexed, container-aware rewrite TS does is subsumed
by the parsed-block rewrite here.
