//! Image previews for user messages and tool results. Inline data decodes locally; media references fetch by hash.

use opencode_api::generated::{
    ExperimentalMediaGetInput, MediaHash, PromptFileAttachment, PromptFileSource, SessionMessageAssistantTool,
    SessionMessageAssistantToolState, ToolContent,
};
use opencode_store::Data;
use opencode_tui_ui::prompt_input::attach::data_uri;
use opentui::native::ImageFit;
use opentui::widget::ImageView;

use super::list::Context;

use crate::prelude::*;

const VISIBLE: usize = 3;

/// Images by URI, for the viewer (which takes each with an optional caption).
type Gallery = Rc<[(String, Option<String>)]>;

pub struct Images {
    /// The media tiles that replace the images under the `rich_media` flag (`SessionMedia`).
    strip: Box<crate::media::tile::Strip>,
    /// Whether the root holds the strip rather than images.
    tiles: Cell<bool>,
    padding_left: u16,
    app: App,
    data: Data,
    tui: std::rc::Weak<crate::app::Tui>,
    root: View,
    /// The images shown, and the terminal size they were laid out at.
    rendered: RefCell<Option<(Gallery, (u16, u16))>>,
    /// Bytes read for `media:` refs, by URI, shared by the row's images.
    media: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    texts: Rc<RefCell<Vec<Text>>>,
}

impl Images {
    pub fn new(cx: &Context<'_>, padding_left: u16) -> Self {
        let root = View::new(cx.app)
            .row()
            .shrink(0.0)
            .gap(1)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Left, padding_left)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Bottom, 1)
            .visible(false);
        Self {
            strip: Box::new(crate::media::tile::Strip::new(cx.tui)),
            tiles: Cell::new(false),
            padding_left,
            app: cx.app.clone(),
            data: cx.tui.data.clone(),
            tui: cx.tui.weak(),
            root,
            rendered: RefCell::default(),
            media: Rc::default(),
            texts: Rc::default(),
        }
    }

    pub fn root(&self) -> &View {
        &self.root
    }

    pub fn restyle(&self, theme: &Theme) {
        self.strip.restyle(theme);
        for text in self.texts.borrow().iter() {
            text.fg(theme.text.base);
        }
    }

    /// `SessionMedia`: the session's media `items` in tiles. A tile opens the viewer over the whole session's gallery
    /// at that item, while the transcript shows media.
    pub fn update_media(&self, cx: &Context<'_>, items: Vec<crate::media::model::MediaItem>) {
        if !self.tiles.replace(true) {
            self.root.clear();
            self.texts.borrow_mut().clear();
            self.rendered.take();
            self.root.add(self.strip.root());
        }
        let items = if cx.image_preview { items } else { Vec::new() };
        self.root.visible(!items.is_empty());
        let (_, rows) = cx.app.size();
        let height = (rows / 4).clamp(4, 8);
        // The left border of a user message takes one more cell.
        let width = cx.content.saturating_sub(self.padding_left + 3);
        let (session, shown) = (cx.session.clone(), items.clone());
        self.strip.update(
            &items,
            width,
            height,
            Rc::new(move |tui, index| crate::media::open_gallery(tui, &session, shown.get(index))),
        );
    }

    pub fn update(&self, cx: &Context<'_>, uris: Vec<String>) {
        if self.tiles.replace(false) {
            self.root.clear();
        }
        let uris = if cx.image_preview { uris } else { Vec::new() };
        let (cols, rows) = cx.app.size();
        // Three cells side by side (the row this code always had); each cell's
        // height follows the probed aspect at the cell width, split into bands
        // under the renderer's paint cap so tall images stay visible.
        let columns = cols.saturating_sub(5).max(1);
        let aspect = crate::media::Media::cell_aspect(cx.tui);
        let max_band = (rows.max(1) / 2).max(4);
        let height = (rows / 4).clamp(4, 8);
        let same =
            |(shown, at): &(Gallery, (u16, u16))| *at == (cols, rows) && shown.iter().map(|(uri, _)| uri).eq(&uris);
        if self.rendered.borrow().as_ref().is_some_and(same) {
            return;
        }
        self.root.clear();
        self.texts.borrow_mut().clear();
        self.root.visible(!uris.is_empty());
        // The row's one copy of its images, which every cell's click shares; the viewer copies it when one opens it.
        let images: Gallery = uris.into_iter().map(|uri| (uri, None)).collect();
        for (index, (uri, _)) in images.iter().take(VISIBLE).enumerate() {
            let probe = probe_data_image(uri);
            let size = match probe {
                Probe::Measured { width, height } => Some((width, height)),
                _ => None,
            };
            let total = match size {
                // A measured image keeps its aspect height; an unmeasured or
                // undecodable one keeps the row's plain cell height, so its
                // `No preview` sits where the `+N more` cell's text sits.
                Some(_) => preview_height_aspect(rows, columns, size, aspect).clamp(4, height * 2),
                None => height,
            };
            let cell = View::new(&self.app)
                .column()
                .width(height * 2)
                .height(total)
                .basis(Length::Cells(f32::from(height * 2)))
                .shrink(1.0)
                .align_items(Align::Center)
                .justify(Justify::Center);
            self.show(&cell, uri, total, max_band);
            let (tui, images) = (self.tui.clone(), images.clone());
            cell.mouse_pointer(MousePointer::POINTER).on_mouse(move |cx, event| {
                if event.kind != MouseEventKind::Up(MouseButton::Left) {
                    return;
                }
                cx.stop_propagation();
                if let Some(tui) = tui.upgrade() {
                    crate::dialogs::image_preview::show(&tui, images.to_vec(), index);
                }
            });
            self.root.add(&cell);
        }
        if images.len() > VISIBLE {
            let more = Text::new(&self.app, format!("+{} more", images.len() - VISIBLE)).wrap(WrapMode::None);
            self.root.add(
                &View::new(&self.app)
                    .width(8)
                    .height(height)
                    .shrink(1.0)
                    .align_items(Align::Center)
                    .justify(Justify::Center)
                    .child(&more),
            );
            self.texts.borrow_mut().push(more);
        }
        *self.rendered.borrow_mut() = Some((images, (cols, rows)));
    }

    /// Puts the image, or `No preview` when it cannot load, into `cell`.
    fn show(&self, cell: &View, uri: &str, rows_total: u16, max_band: u16) {
        if let Some(hash) = media_hash(uri) {
            if let Some(bytes) = self.media.borrow().get(uri) {
                place(&self.app, cell, Some(bytes), &self.texts, uri, rows_total, max_band);
                return;
            }
            let client = self.data.client().clone();
            let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
            let (cell, media, uri, app) = (cell.clone(), self.media.clone(), uri.to_owned(), self.app.clone());
            let texts = self.texts.clone();
            self.app.spawn(async move { client.experimental_media_get(&input).await }, move |_, result| {
                let bytes = result.ok().map(|bytes| bytes.to_vec());
                place(&app, &cell, bytes.as_deref(), &texts, &uri, rows_total, max_band);
                if let Some(bytes) = bytes {
                    media.borrow_mut().insert(uri, bytes);
                }
            });
            return;
        }
        place(&self.app, cell, data_uri(uri).as_deref(), &self.texts, uri, rows_total, max_band);
    }
}

fn place(
    app: &App,
    cell: &View,
    bytes: Option<&[u8]>,
    texts: &RefCell<Vec<Text>>,
    uri: &str,
    rows_total: u16,
    max_band: u16,
) {
    cell.clear();
    // Over the inline pixel budget the payload is refused before decoding,
    // as in the TS fork (`probeSessionImage` / `inlineImageBudgetExceeded`).
    if inline_budget_exceeded(uri) {
        let text = Text::new(app, "No preview");
        cell.add(&text);
        texts.borrow_mut().push(text);
        return;
    }
    // One image per band, cropped to its pixel share (the TS `SessionImageBands`
    // extract): every renderable stays under the paint cap while the stack
    // reproduces the whole image at full width. Bytes no header names are no
    // preview (the decoder would only paint an empty view).
    let bands = slice_rows(rows_total, max_band);
    let pixel_height = bytes.and_then(opencode_plugin::abi::image_size).map(|(_, height)| height).unwrap_or(0);
    if pixel_height == 0 {
        let text = Text::new(app, "No preview");
        cell.add(&text);
        texts.borrow_mut().push(text);
        return;
    }
    let pixels = pixel_bands(pixel_height, &bands);
    for (index, band_rows) in bands.iter().enumerate() {
        let band = View::new(app).width(Length::Percent(100.0)).height(*band_rows).shrink(1.0);
        let image =
            ImageView::new(app).fit(ImageFit::Fill).width(Length::Percent(100.0)).height(Length::Percent(100.0));
        match bytes.map(|bytes| image.load(bytes)) {
            Some(Ok(image)) => {
                if pixel_height > 0 {
                    let (top, height) = pixels[index];
                    let width = opencode_plugin::abi::image_size(bytes.unwrap()).map(|(w, _)| w).unwrap_or(0);
                    image.crop(Some(opentui::native::Crop { left: 0, top, width, height }));
                }
                band.add(&image);
                cell.add(&band);
            }
            _ => {
                let text = Text::new(app, "No preview");
                band.add(&text);
                cell.add(&band);
                texts.borrow_mut().push(text);
                return;
            }
        };
    }
}

/// The images of a user message's attachments, each once (`deduplicateVisibleImages`).
pub fn user_images(files: &[PromptFileAttachment]) -> Vec<String> {
    let mut seen = Vec::new();
    files
        .iter()
        .filter(|file| file.mime.starts_with("image/"))
        .filter(|file| {
            let mention = file.mention.as_ref().map(|mention| mention.text.as_str());
            let inline = matches!(file.source, PromptFileSource::Inline(_));
            let Some(mention) = mention.filter(|_| inline) else { return true };
            let key = (
                file.mime.clone(),
                file.name.clone(),
                file.description.clone(),
                mention.to_owned(),
                file.data.0.clone(),
            );
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .map(attachment_uri)
        .collect()
}

/// Where an attachment's bytes are: its `media:` ref, as a read with refs leaves a stored file, else its inline bytes
/// as a `data:` URI.
pub(crate) fn attachment_uri(file: &PromptFileAttachment) -> String {
    match media_hash(&file.data.0) {
        Some(_) => file.data.0.clone(),
        None => format!("data:{};base64,{}", file.mime, file.data.0),
    }
}

pub fn tool_images(tool: &SessionMessageAssistantTool) -> Vec<String> {
    let content = match &tool.state {
        SessionMessageAssistantToolState::Completed(done) => done.content.as_slice(),
        SessionMessageAssistantToolState::Error(failed) => failed.content.as_deref().unwrap_or_default(),
        _ => &[],
    };
    content
        .iter()
        .filter_map(|item| match item {
            ToolContent::File(file)
                if file.mime.starts_with("image/")
                    // An empty data URI marks a payload discarded while previews are off.
                    && ((file.uri.starts_with("data:image/") && !file.uri.ends_with(','))
                        || media_hash(&file.uri).is_some()) =>
            {
                Some(file.uri.clone())
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn media_hash(uri: &str) -> Option<&str> {
    let hash = uri.strip_prefix("media:")?;
    (hash.len() == 64 && hash.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))).then_some(hash)
}

/// Inline previews above this many pixels are refused (the TS fork's
/// `MAX_INLINE_SESSION_IMAGE_PIXELS`); the row then shows `No preview`.
pub const MAX_INLINE_PIXELS: u64 = 4 * 1024 * 1024;

/// What one header parse answers for a transcript preview: its aspect and
/// whether it fits the inline budget. `Unmeasured` leaves the verdict to the
/// decoder; `Oversized` refuses without decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Measured { width: u32, height: u32 },
    Unmeasured,
    Oversized,
}

/// Probes a base64 `data:` image's header (the whole payload must decode:
/// bounding by a prefix would silently disable the budget for the largest
/// images). Non-base64 data images are refused; other sources are unmeasured.
pub fn probe_data_image(source: &str) -> Probe {
    let lower = source.get(..5).is_some_and(|head| head.eq_ignore_ascii_case("data:"));
    if !lower {
        return Probe::Unmeasured;
    }
    let Some(comma) = source.find(',') else { return Probe::Unmeasured };
    let head = &source[..comma];
    let mut parts = head.split(';');
    let mime = parts.next().unwrap_or_default();
    let kind = mime.strip_prefix("data:").unwrap_or(mime);
    if !kind.eq_ignore_ascii_case("image/png")
        && !kind.eq_ignore_ascii_case("image/jpeg")
        && !kind.eq_ignore_ascii_case("image/jpg")
        && !kind.eq_ignore_ascii_case("image/webp")
        && !kind.eq_ignore_ascii_case("image/gif")
    {
        return if kind.to_ascii_lowercase().starts_with("image/") { Probe::Oversized } else { Probe::Unmeasured };
    }
    if !parts.any(|part| part.eq_ignore_ascii_case("base64")) {
        return Probe::Oversized;
    }
    let payload = &source[comma + 1..];
    // A within-budget image cannot encode to more than ~28 MiB of base64; a
    // longer payload is refused without decoding.
    if payload.len() > 32 * 1024 * 1024 {
        return Probe::Oversized;
    }
    let Some(bytes) = opencode_tui_ui::prompt_input::attach::data_uri(source) else {
        return Probe::Unmeasured;
    };
    match opencode_plugin::abi::image_size(&bytes) {
        Some((width, height)) if width > 0 && height > 0 => {
            if u64::from(width) > MAX_INLINE_PIXELS / u64::from(height) {
                Probe::Oversized
            } else {
                Probe::Measured { width, height }
            }
        }
        _ => Probe::Unmeasured,
    }
}

/// Whether an inline image exceeds the pixel budget, probed from its header.
pub fn inline_budget_exceeded(source: &str) -> bool {
    probe_data_image(source) == Probe::Oversized
}

/// The preview row height for `available` transcript columns: the width is
/// the authority, bounded so an absurd aspect cannot claim the transcript
/// (the TS `sessionImagePreviewHeight`, cell aspect defaulting to 2).
pub fn preview_height(terminal_height: u16, available_columns: u16, size: Option<(u32, u32)>) -> u16 {
    preview_height_aspect(terminal_height, available_columns, size, 2.0)
}

pub fn preview_height_aspect(
    terminal_height: u16,
    available_columns: u16,
    size: Option<(u32, u32)>,
    cell_aspect: f64,
) -> u16 {
    let minimum = 1u16.max(terminal_height).min(6);
    let aspect = match size {
        Some((w, h)) if w > 0 && h > 0 && cell_aspect > 0.0 => f64::from(w) / f64::from(h) * cell_aspect,
        _ => 1.0,
    };
    let bound = (available_columns as u32 * 6).max(u32::from(minimum));
    let wanted = (f64::from(available_columns.max(1)) / aspect).round() as u32;
    minimum.max((bound.min(wanted.max(1))) as u16)
}

/// Row counts for the band stack, none above `max_rows`; the remainder is
/// spread evenly so no band is a one-row sliver (the TS `sliceRows`).
pub fn slice_rows(total_rows: u16, max_rows: u16) -> Vec<u16> {
    if total_rows == 0 {
        return Vec::new();
    }
    let cap = max_rows.max(1) as u32;
    let total = u32::from(total_rows);
    let count = total.div_ceil(cap);
    let base = total / count;
    let remainder = total - base * count;
    (0..count).map(|index| (base + u32::from(index < remainder)) as u16).collect()
}

/// Pixel band per slice, proportional to its row share (`pixelBands`).
pub fn pixel_bands(pixel_height: u32, rows: &[u16]) -> Vec<(u32, u32)> {
    let total: u32 = rows.iter().map(|&row| u32::from(row)).sum();
    let mut consumed = 0u32;
    let mut top = 0u32;
    rows.iter()
        .map(|&row| {
            consumed += u32::from(row);
            let bottom = if total == 0 {
                top
            } else {
                ((u64::from(consumed) * u64::from(pixel_height) + u64::from(total) / 2) / u64::from(total)) as u32
            };
            let band = (top, (bottom - top).max(1));
            top = bottom;
            band
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_uris_name_their_hash() {
        let hash = "a".repeat(64);
        assert_eq!(media_hash(&format!("media:{hash}")), Some(hash.as_str()));
        assert_eq!(media_hash("media:abc"), None);
    }

    #[test]
    fn probe_measures_small_and_refuses_non_base64() {
        // 1x1 PNG from the messages tests.
        let one = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
        let uri = format!("data:image/png;base64,{one}");
        assert_eq!(probe_data_image(&uri), Probe::Measured { width: 1, height: 1 });
        assert!(!inline_budget_exceeded(&uri));
        assert_eq!(probe_data_image("data:image/png,abc"), Probe::Oversized);
        assert_eq!(probe_data_image("media:abc"), Probe::Unmeasured);
        assert_eq!(probe_data_image("https://example.com/a.png"), Probe::Unmeasured);
    }

    #[test]
    fn slice_rows_spreads_the_remainder() {
        assert_eq!(slice_rows(0, 10), Vec::<u16>::new());
        assert_eq!(slice_rows(9, 10), vec![9]);
        assert_eq!(slice_rows(23, 10), vec![8, 8, 7]);
        assert_eq!(slice_rows(20, 10), vec![10, 10]);
    }

    #[test]
    fn pixel_bands_cover_the_height() {
        assert_eq!(pixel_bands(100, &[1, 1]), vec![(0, 50), (50, 50)]);
        assert_eq!(pixel_bands(10, &[1, 1, 1]), vec![(0, 3), (3, 4), (7, 3)]);
        assert_eq!(pixel_bands(5, &[]), Vec::<(u32, u32)>::new());
    }

    #[test]
    fn preview_height_follows_the_width() {
        // 16:9 at 32 columns, cell aspect 2: round(32 / (16/9*2)) = 9, bound 192.
        assert_eq!(preview_height(24, 32, Some((16, 9))), 9);
        // Unmeasured falls back to aspect 1: round(32/1) = 32, bound 192.
        assert_eq!(preview_height(24, 32, None), 32);
        // Minimum is min(6, terminal height); the wanted height (32) wins over it.
        assert_eq!(preview_height(3, 32, None), 32);
        // Absurd aspect is bounded by columns*6.
        assert_eq!(preview_height(24, 10, Some((1, 100))), 60);
    }
}
