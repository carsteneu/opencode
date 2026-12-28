//! Assistant text and streaming Markdown.

use opencode_api::generated::{AbsolutePath, LocationRef, SessionMessageAssistant, SessionMessageAssistantText};
use opentui::widget::Markdown;

use super::super::find::FindPartId;
use super::super::find_view::FindMarkdown;
use super::images::Images;
use super::list::{Context, RowEvent};
use crate::features::session_links::{self, Links};
use crate::prelude::*;

/// One memoised markdown-image extraction (`textPartImageSources`' cache entry).
struct MarkdownCache {
    text: String,
    directory: Option<String>,
    sources: Vec<super::images::MarkdownImageSource>,
}

/// Assistant text: Markdown in a box padded 3 from the left, streaming until the message
/// completes.
pub struct TextPart {
    root: View,
    markdown: Markdown,
    _links: Rc<Links>,
    /// Hook-free until the text first may hold inline math or a session ID.
    find: FindMarkdown,
    streaming: Cell<bool>,
    /// The last markdown image extraction, keyed by (text, directory) like the TS memo.
    markdown_cache: RefCell<Option<MarkdownCache>>,
    /// The widget-free parser for markdown image extraction, independent of Find.
    markdown_parser: RefCell<Option<opencode_tui_ui::markdown::MarkdownParser>>,
    /// The videos the text names, under it, while the transcript shows media.
    images: Images,
    /// The files whose existence this part asked about.
    asked: RefCell<std::collections::HashSet<String>>,
    /// Renders the part's row again once a check finds a file it names.
    found: Rc<dyn Fn(&Tui)>,
    key: Rc<Cell<Option<opencode_store::MessageKey>>>,
}

impl TextPart {
    pub fn new(cx: &Context<'_>) -> Self {
        let markdown =
            opencode_tui_ui::markdown::view_without_hook(cx.app, cx.theme, cx.syntax, cx.renderers, cx.conceal, true);
        let links = session_links::clicks(cx.tui, &markdown);
        let body = View::new(cx.app).padding_edge(Edge::Left, 3).shrink(0.0).child(&markdown);
        let images = Images::new(cx, 3);
        let root = View::new(cx.app).column().shrink(0.0).child(&body).child(images.root());
        let (key, events) = (Rc::new(Cell::new(None)), cx.events.clone());
        let row = key.clone();
        let found: Rc<dyn Fn(&Tui)> = Rc::new(move |_: &Tui| {
            if let Some(key) = row.get() {
                events.send(RowEvent::Switched(key));
            }
        });
        Self {
            root,
            markdown,
            _links: links,
            find: FindMarkdown::hook_free(),
            streaming: Cell::new(true),
            markdown_cache: RefCell::default(),
            markdown_parser: RefCell::default(),
            images,
            asked: RefCell::default(),
            found,
            key,
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, cx: &Context<'_>) {
        let colors = opencode_tui_ui::markdown::view_colors(cx.theme, cx.syntax);
        let width = self.markdown.rect().width as u16;
        opencode_plugin::claim::with_fence_width(width, || {
            opencode_tui_ui::markdown::restyle(&self.markdown, cx.theme, colors, cx.syntax);
        });
    }

    pub fn update(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        // A fence a plugin claims gets the Markdown's width before the Markdown is laid out.
        let laid = self.markdown.rect().width as u16;
        let width = if laid > 0 { laid } else { cx.content.saturating_sub(3) };
        opencode_plugin::claim::with_fence_width(width, || self.show(cx, message, ordinal, part));
    }

    pub fn update_find(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        let text = part.text.trim();
        if text.is_empty() {
            return;
        }
        self.find.sync(cx, &self.markdown, &self._links, &message.id.0, FindPartId::Text(ordinal), text);
    }

    fn show(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        let text = part.text.trim();
        self.root.visible(!text.is_empty());
        if self.find.is_hook_free()
            && (opencode_tui_ui::markdown::may_hold_math(text, cx.renderers) || text.contains("ses_"))
        {
            self._links.hook(cx.tui, cx.renderers);
            self.find.hooked();
        }
        self.markdown.conceal(cx.conceal);
        let streaming = message.time.completed.is_none();
        if cx.find.is_some() && !text.is_empty() && self.markdown.with_markdown(str::is_empty) {
            if self.streaming.replace(streaming) != streaming {
                self.markdown.streaming(streaming);
            }
            self.find.sync(cx, &self.markdown, &self._links, &message.id.0, FindPartId::Text(ordinal), text);
            return;
        }
        // Content goes in before streaming ends, so completion keeps the final tokens.
        self.find.feed(&self.markdown, text, cx.find.is_some());
        if self.streaming.replace(streaming) != streaming {
            self.markdown.streaming(streaming);
        }
        if !text.is_empty() {
            self.find.sync(cx, &self.markdown, &self._links, &message.id.0, FindPartId::Text(ordinal), text);
        }
        self.show_media(cx, message, ordinal, part);
    }

    /// The existing videos this text names, once the reply has finished (`SessionMedia` under `TextPart`),
    /// and — without rich media — the images its markdown declares (`TextImages`).
    fn show_media(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        ordinal: usize,
        part: &SessionMessageAssistantText,
    ) {
        self.key.set(cx.lookup.key(&message.id.0));
        let items = match cx.directory.filter(|_| cx.rich_media && message.time.completed.is_some()) {
            Some(directory) => {
                let location = LocationRef { directory: AbsolutePath(directory.to_owned()), workspace_id: None };
                let exists = |file: &str, location: &LocationRef| {
                    crate::media::checks::exists(cx.tui, file, location, &self.asked, &self.found)
                };
                let prefix = format!("{}:text:{ordinal}:", message.id.0);
                crate::media::model::reply_media(message, &location, &crate::media::mentioned(cx.tui, &exists))
                    .into_iter()
                    .filter(|item| item.id.starts_with(&prefix))
                    .collect()
            }
            None => Vec::new(),
        };
        if cx.rich_media {
            self.images.update_media(cx, items);
            return;
        }
        let sources = self.markdown_sources(cx, message, part);
        let uris: Vec<String> = sources.into_iter().map(|image| image.source).collect();
        self.images.update(cx, uris);
    }

    /// The images `part` declares, parsed once per (text, directory) like the TS memo:
    /// only a completed message with previews enabled is ever read (`textPartImageSources`).
    fn markdown_sources(
        &self,
        cx: &Context<'_>,
        message: &SessionMessageAssistant,
        part: &SessionMessageAssistantText,
    ) -> Vec<super::images::MarkdownImageSource> {
        if message.time.completed.is_none() || !cx.image_preview {
            return Vec::new();
        }
        let text = part.text.as_str();
        if !text.contains("![") {
            return Vec::new();
        }
        let directory = cx.directory;
        if let Some(cache) = self.markdown_cache.borrow().as_ref()
            && cache.text == text
            && cache.directory.as_deref() == directory
        {
            return cache.sources.clone();
        }
        let parsed = {
            let mut slot = self.markdown_parser.borrow_mut();
            if slot.is_none() {
                *slot = opencode_tui_ui::markdown::MarkdownParser::new(cx.app).ok();
            }
            match slot.as_mut() {
                Some(parser) => parser.parse(cx.app, text, cx.renderers, cx.conceal, cx.syntax, |spans, icx| {
                    session_links::transform_readonly(cx.tui, spans, icx)
                }),
                None => return Vec::new(),
            }
        };
        let mut candidates: Vec<(String, String)> = Vec::new();
        for block in &parsed.blocks {
            if let opencode_tui_ui::markdown::ShownBlock::Prose { links, source, .. }
            | opencode_tui_ui::markdown::ShownBlock::TableCell { links, source, .. } = block
            {
                for (label, href) in links {
                    if source.contains(&format!("![{label}]({href})")) {
                        candidates.push((href.clone(), label.clone()));
                    }
                }
            }
        }
        let sources = super::images::markdown_image_sources(candidates, directory);
        *self.markdown_cache.borrow_mut() = Some(MarkdownCache {
            text: text.to_owned(),
            directory: directory.map(str::to_owned),
            sources: sources.clone(),
        });
        sources
    }
}
