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

/// Images by URI, for the viewer (which takes each with an optional caption).
type Gallery = Rc<[(String, Option<String>)]>;

/// The band images shown and the `(cols, rows, content)` key they were laid out at.
type LaidOut = (Gallery, (u16, u16, u16));

pub struct Images {
    /// The media tiles shown under the `rich_media` flag (`SessionMedia`), above the band row.
    strip: Box<crate::media::tile::Strip>,
    /// The strip's box: `SessionMedia`'s own padding, hidden while the strip has items to show.
    strip_box: View,
    padding_left: u16,
    app: App,
    data: Data,
    tui: std::rc::Weak<crate::app::Tui>,
    /// Column holding the tile strip and, below it, the markdown/attachment band row.
    /// The two are siblings, as in TS (`TextPart` renders `SessionMedia` and `TextImages`
    /// side by side), never substitutes for each other.
    root: View,
    band_root: View,
    /// The band images shown, and the terminal size and content width they were laid out at.
    rendered: RefCell<Option<LaidOut>>,
    /// Bytes the preview cache holds for this row's sources (`acquireImagePreview`),
    /// released wholesale when the row is cleared.
    previews: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    texts: Rc<RefCell<Vec<Text>>>,
    /// Whether the tile strip currently shows items (its visibility is not readable back).
    strip_shown: Cell<bool>,
}

/// The layout a preview row knows before any bytes arrive: the terminal rows, the transcript columns
/// a preview spans (`ctx.width - 5`), the cell aspect, and the band cap.
#[derive(Clone, Copy)]
struct Layout {
    rows: u16,
    columns: u16,
    aspect: f64,
    max_band: u16,
}

impl Images {
    pub fn new(cx: &Context<'_>, padding_left: u16) -> Self {
        // `SessionMedia` (the strip) and `TextImages` (the band row) are siblings in TS, each a box
        // with its own padding: top 1, the row's left padding, right 2, bottom 1. The band box is a
        // column of full-width previews.
        let band_root = View::new(cx.app)
            .column()
            .shrink(0.0)
            .gap(1)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Left, padding_left)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Bottom, 1)
            .visible(false);
        let strip = Box::new(crate::media::tile::Strip::new(cx.tui));
        let strip_box = View::new(cx.app)
            .column()
            .shrink(0.0)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Left, padding_left)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Bottom, 1)
            .child(strip.root())
            .visible(false);
        let root = View::new(cx.app).column().shrink(0.0).child(&strip_box).child(&band_root).visible(false);
        Self {
            strip,
            strip_box,
            padding_left,
            app: cx.app.clone(),
            data: cx.tui.data.clone(),
            tui: cx.tui.weak(),
            root,
            band_root,
            rendered: RefCell::default(),
            previews: Rc::default(),
            texts: Rc::default(),
            strip_shown: Cell::new(false),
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
    /// at that item, while the transcript shows media. The strip is the band row's sibling, not its
    /// replacement: markdown images still render below it when `rich_media` is on.
    pub fn update_media(&self, cx: &Context<'_>, items: Vec<crate::media::model::MediaItem>) {
        let items = if cx.image_preview { items } else { Vec::new() };
        self.strip_shown.set(!items.is_empty());
        self.sync_root();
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
        self.sync_root();
    }

    pub fn update(&self, cx: &Context<'_>, uris: Vec<String>) {
        let uris = if cx.image_preview { uris } else { Vec::new() };
        let (cols, rows) = cx.app.size();
        // Like TS `SessionImages`: every image is its own full-width box, one below the other, as
        // tall as the transcript width and the probed aspect ask (`sessionImagePreviewHeight`),
        // split into bands under the renderer's paint cap. The columns come off the transcript
        // width the row is laid out in (`ctx.width - 5`).
        let content = cx.content;
        let columns = content.saturating_sub(5).max(1);
        let aspect = crate::media::Media::cell_aspect(cx.tui);
        let max_band = (rows.max(1) / 2).max(4);
        let layout = Layout { rows, columns, aspect, max_band };
        let same = |(shown, at): &LaidOut| *at == (cols, rows, content) && shown.iter().map(|(uri, _)| uri).eq(&uris);
        if self.rendered.borrow().as_ref().is_some_and(same) {
            return;
        }
        self.band_root.clear();
        self.texts.borrow_mut().clear();
        self.previews.borrow_mut().clear();
        self.band_root.visible(!uris.is_empty());
        // The row's one copy of its images, which every cell's click shares; the viewer copies it when one opens it.
        let images: Gallery = uris.into_iter().map(|uri| (uri, None)).collect();
        for (index, (uri, _)) in images.iter().enumerate() {
            let probe = probe_data_image(uri);
            let size = match probe {
                Probe::Measured { width, height } => Some((width, height)),
                _ => None,
            };
            // An unmeasured source keeps the TS 16:9 default, so its row and its `No preview`
            // sit where the preview would; once its bytes arrive `place` re-measures and corrects
            // the height, as TS re-sizes when the preview resolves.
            let total = preview_height_aspect(rows, columns, size, aspect);
            let cell = View::new(&self.app)
                .column()
                .width(Length::Percent(100.0))
                .height(total)
                .shrink(0.0)
                .align_items(Align::Center)
                .justify(Justify::Center);
            self.show(&cell, uri, layout);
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
            self.band_root.add(&cell);
        }
        *self.rendered.borrow_mut() = Some((images, (cols, rows, content)));
        self.sync_root();
    }

    /// The column is visible exactly when one of its two rows is.
    fn sync_root(&self) {
        let band_shown = self.rendered.borrow().as_ref().is_some_and(|(images, _)| !images.is_empty());
        self.strip_box.visible(self.strip_shown.get());
        self.root.visible(self.strip_shown.get() || band_shown);
    }

    /// Puts the image, or `No preview` when it cannot load, into `cell`.
    /// Every source resolves through the one preview cache (`acquireImagePreview`):
    /// a source is loaded at most once while it stays in the row, and the bytes
    /// are released with the row when the row is cleared.
    fn show(&self, cell: &View, uri: &str, layout: Layout) {
        if is_session_data_image_uri(uri) {
            place(&self.app, cell, data_uri(uri).as_deref(), &self.texts, uri, layout);
            return;
        }
        if let Some(bytes) = self.previews.borrow().get(uri) {
            place(&self.app, cell, Some(bytes), &self.texts, uri, layout);
            return;
        }
        if let Some(hash) = media_hash(uri) {
            let client = self.data.client().clone();
            let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
            let (cell, previews, uri, app) = (cell.clone(), self.previews.clone(), uri.to_owned(), self.app.clone());
            let texts = self.texts.clone();
            self.app.spawn(async move { client.experimental_media_get(&input).await }, move |_, result| {
                let bytes = result.ok().map(|bytes| bytes.to_vec()).filter(|bytes| sniff_image_mime(bytes).is_some());
                place(&app, &cell, bytes.as_deref(), &texts, &uri, layout);
                if let Some(bytes) = bytes {
                    previews.borrow_mut().insert(uri, bytes);
                }
            });
            return;
        }
        if valid_session_image_uri(uri).is_some() {
            let url = opencode_api::js::parse_url(uri);
            let (cell, previews, uri, app) = (cell.clone(), self.previews.clone(), uri.to_owned(), self.app.clone());
            let texts = self.texts.clone();
            self.app.spawn(
                async move {
                    match url {
                        Ok(url) => load_remote_image(&url).await,
                        Err(_) => None,
                    }
                },
                move |_, loaded| {
                    let bytes = loaded.map(|image| image.bytes);
                    place(&app, &cell, bytes.as_deref(), &texts, &uri, layout);
                    if let Some(bytes) = bytes {
                        previews.borrow_mut().insert(uri, bytes);
                    }
                },
            );
            return;
        }
        // A local file: bounded and sniffed like the TS `localImageDataUri`.
        let bytes = local_image_data_uri(uri).and_then(|data| data_uri(&data));
        place(&self.app, cell, bytes.as_deref(), &self.texts, uri, layout);
    }
}

fn place(app: &App, cell: &View, bytes: Option<&[u8]>, texts: &RefCell<Vec<Text>>, uri: &str, layout: Layout) {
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
    let size = bytes.and_then(opencode_plugin::abi::image_size);
    let Some((width, pixel_height)) = size else {
        let text = Text::new(app, "No preview");
        cell.add(&text);
        texts.borrow_mut().push(text);
        return;
    };
    // The header gives the true aspect: the row is as tall as the full width asks. This also
    // corrects a source whose size was unknown when the row was laid out (a `media:` ref, a
    // local file or a remote image: the 16:9 placeholder height until its bytes arrived).
    let rows_total = preview_height_aspect(layout.rows, layout.columns, Some((width, pixel_height)), layout.aspect);
    cell.height(rows_total);
    let bands = slice_rows(rows_total, layout.max_band);
    let pixels = pixel_bands(pixel_height, &bands);
    for (index, band_rows) in bands.iter().enumerate() {
        let band = View::new(app).width(Length::Percent(100.0)).height(*band_rows).shrink(1.0);
        let image =
            ImageView::new(app).fit(ImageFit::Fill).width(Length::Percent(100.0)).height(Length::Percent(100.0));
        match bytes.map(|bytes| image.load(bytes)) {
            Some(Ok(image)) => {
                let (top, height) = pixels[index];
                image.crop(Some(opentui::native::Crop { left: 0, top, width, height }));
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
    // The TS defaults: an unmeasured source counts as 16:9 and a cell aspect of 2.
    let aspect = match size {
        Some((w, h)) if w > 0 && h > 0 && cell_aspect > 0.0 => f64::from(w) / f64::from(h) * cell_aspect,
        _ => (16.0 / 9.0) * if cell_aspect > 0.0 { cell_aspect } else { 2.0 },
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

/// One image a markdown body declares (`MarkdownImageSource`): the validated
/// source (remote/inline URI or absolute local path) and its label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkdownImageSource {
    pub source: String,
    pub label: String,
}

/// Markdown image references per text part are bounded here (`MARKDOWN_IMAGE_LIMIT`).
pub const MARKDOWN_IMAGE_LIMIT: usize = 24;

/// A source is validated exactly as the TS loader accepts it (`validSessionImageUri`):
/// trimmed, then either an allowlisted base64 data image (payload shape and length
/// checked, at most 8 Mi chars) or an `https:` URL without credentials (host IP literals
/// must be public). Anything else is not a URI source.
pub fn valid_session_image_uri(value: &str) -> Option<String> {
    if value.trim() != value {
        return None;
    }
    if is_session_data_image_uri(value) {
        if value.len() > 8 * 1024 * 1024 {
            return None;
        }
        let payload = value.split_once(',').map(|(_, tail)| tail).unwrap_or_default();
        let body = payload.trim_end_matches('=');
        if payload.len() % 4 == 1
            || payload.is_empty()
            || payload.len() - body.len() > 2
            || body.is_empty()
            || !body.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/')
        {
            return None;
        }
        return Some(value.to_owned());
    }
    if value.len() > 8192 {
        return None;
    }
    let url = opencode_api::js::parse_url(value).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.trim_matches(|c| c == '[' || c == ']');
    if let Ok(address) = host.parse::<std::net::IpAddr>()
        && !is_public_image_address(address)
    {
        return None;
    }
    Some(value.to_owned())
}

/// Whether `value` is an allowlisted base64 data image (`isSessionDataImageUri`):
/// the type must be followed immediately by `;base64,`, as the reference regex requires.
pub fn is_session_data_image_uri(value: &str) -> bool {
    let Some((head, _)) = value.split_once(',') else { return false };
    let Some(kind) = head.strip_prefix("data:") else { return false };
    let Some((mime, params)) = kind.split_once(';') else { return false };
    params.eq_ignore_ascii_case("base64")
        && (mime.eq_ignore_ascii_case("image/png")
            || mime.eq_ignore_ascii_case("image/jpeg")
            || mime.eq_ignore_ascii_case("image/jpg")
            || mime.eq_ignore_ascii_case("image/webp")
            || mime.eq_ignore_ascii_case("image/gif"))
}

/// Whether an IP literal may be fetched (`isPublicImageAddress` / `isPublicIpv4` guards).
pub fn is_public_image_address(address: std::net::IpAddr) -> bool {
    match address {
        std::net::IpAddr::V4(ipv4) => is_public_ipv4(u32::from(ipv4)),
        std::net::IpAddr::V6(ipv6) => {
            let segments = ipv6.segments();
            let value = segments.iter().fold(0u128, |acc, seg| (acc << 16) | u128::from(*seg));
            if value >> 32 == 0xffff {
                return is_public_ipv4((value & 0xffff_ffff) as u32);
            }
            if value >> 32 == 0xffff_0000 {
                return false;
            }
            !BLOCKED_IPV6.iter().any(|(network, prefix)| {
                let shift = 128 - prefix;
                value >> shift == ipv6_value(network) >> shift
            })
        }
    }
}

const BLOCKED_IPV6: &[(&str, u32)] = &[
    ("::", 96),
    ("64:ff9b::", 96),
    ("64:ff9b:1::", 48),
    ("100::", 64),
    ("2001::", 23),
    ("2001:db8::", 32),
    ("2002::", 16),
    ("3fff::", 20),
    ("5f00::", 16),
    ("fc00::", 7),
    ("fec0::", 10),
    ("fe80::", 10),
    ("ff00::", 8),
];

fn ipv6_value(text: &str) -> u128 {
    text.parse::<std::net::Ipv6Addr>()
        .map(|address| address.segments().iter().fold(0u128, |acc, seg| (acc << 16) | u128::from(*seg)))
        .unwrap_or(0)
}

fn is_public_ipv4(value: u32) -> bool {
    let first = value >> 24;
    let second = (value >> 16) & 0xff;
    if first == 0 || first == 10 || first == 127 || first >= 224 {
        return false;
    }
    if first == 100 && (64..=127).contains(&second) {
        return false;
    }
    if first == 169 && second == 254 {
        return false;
    }
    if first == 172 && (16..=31).contains(&second) {
        return false;
    }
    if first == 192 && (second == 0 || second == 168) {
        return false;
    }
    if first == 192 && second == 88 && (value >> 8) & 0xff == 99 {
        return false;
    }
    if first == 198 && second == 51 && (value >> 8) & 0xff == 100 {
        return false;
    }
    if first == 198 && (second == 18 || second == 19) {
        return false;
    }
    if first == 203 && second == 0 && (value >> 8) & 0xff == 113 {
        return false;
    }
    true
}

/// Percent-decodes one path segment without failing the whole source on a bad escape.
fn decode_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The file a markdown image source names (`localImagePath`): backslashes and `%5C`
/// become `/`, control characters and protocol-relative sources are refused, `file:`
/// URLs must be local, and any other scheme (except a Windows drive) is not a file.
pub fn local_image_path(source: &str) -> Option<String> {
    let replaced: String = source.trim().chars().flat_map(|c| if c == '\\' { vec!['/'] } else { vec![c] }).collect();
    let value = replaced.replace("%5C", "/").replace("%5c", "/");
    if value.is_empty() || value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) || value.starts_with("//") {
        return None;
    }
    if value.get(..5).is_some_and(|head| head.eq_ignore_ascii_case("file:")) {
        let url = opencode_api::js::parse_url(&value).ok()?;
        if !matches!(url.host_str(), None | Some("" | "localhost")) {
            return None;
        }
        let mut pathname = url.path().to_owned();
        if pathname.len() >= 4
            && pathname.as_bytes()[0] == b'/'
            && pathname.as_bytes()[1].is_ascii_alphabetic()
            && pathname.as_bytes()[2] == b':'
            && pathname.as_bytes()[3] == b'/'
        {
            pathname.remove(0);
        }
        return decode_path(&pathname);
    }
    if let Some(scheme_end) = value.find(':') {
        let scheme = &value[..scheme_end];
        let has_scheme = !scheme.is_empty()
            && scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        let drive = scheme.len() == 1 && value[scheme_end + 1..].starts_with('/');
        if has_scheme && !drive {
            return None;
        }
    }
    decode_path(&value)
}

fn decode_path(value: &str) -> Option<String> {
    let decoded = decode_component(value)?;
    if decoded.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
        || decoded.starts_with("//")
        || decoded.starts_with("\\\\")
    {
        return None;
    }
    Some(decoded)
}

/// What one markdown image reference names (`imageSource`): a validated URI, else an
/// absolute local path, else the path resolved against the session directory.
pub fn image_source(href: &str, directory: Option<&str>) -> Option<String> {
    if let Some(uri) = valid_session_image_uri(href) {
        return Some(uri);
    }
    let value = local_image_path(href)?;
    if value.starts_with('/')
        || (value.len() >= 3
            && value.as_bytes()[0].is_ascii_alphabetic()
            && value.as_bytes()[1] == b':'
            && value.as_bytes()[2] == b'/')
    {
        return Some(value);
    }
    let directory = directory?;
    Some(opencode_util::path::Flavor::of(directory).resolve(&[directory, &value]))
}

/// The label a markdown image carries (`imageLabel`): controls become spaces, trimmed, capped.
pub fn image_label(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            let code = c as u32;
            if code <= 0x1f
                || (0x7f..=0x9f).contains(&code)
                || matches!(code, 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
            {
                ' '
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    let label: String = trimmed.chars().take(120).collect();
    if label.is_empty() { "Image".to_owned() } else { label }
}

/// The previews one text part declares, lexed so escaped/code/raw-HTML/plain-link
/// forms stay out (`markdownImageSources`). `candidates` are the lexer's image
/// tokens in document order as `(href, text)`; each is resolved, deduplicated on
/// the whole source, and bounded by [`MARKDOWN_IMAGE_LIMIT`].
pub fn markdown_image_sources<I>(candidates: I, directory: Option<&str>) -> Vec<MarkdownImageSource>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut seen: Vec<String> = Vec::new();
    let mut images = Vec::new();
    for (href, text) in candidates {
        if images.len() >= MARKDOWN_IMAGE_LIMIT {
            break;
        }
        let Some(source) = image_source(&href, directory) else { continue };
        if seen.contains(&source) {
            continue;
        }
        seen.push(source.clone());
        images.push(MarkdownImageSource { source, label: image_label(&text) });
    }
    images
}

/// A preview is refused above this size instead of being read into memory (`MAX_LOCAL_IMAGE_BYTES`).
pub const MAX_LOCAL_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Remote bodies are refused above this many bytes (`maxRemoteImageBytes`).
pub const MAX_REMOTE_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Redirect hops an image fetch follows (`maxRedirects` in the TS loader).
pub const MAX_IMAGE_REDIRECTS: usize = 3;
/// The whole remote fetch budget (`requestTimeout` in the TS loader).
pub const IMAGE_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// The container the bytes actually are (`sniffImageMime`): only formats the
/// preview can decode are reported, so a text file named `.png` is refused.
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= PNG_MAGIC.len() && bytes[..PNG_MAGIC.len()] == PNG_MAGIC {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        return Some("image/jpeg");
    }
    if bytes.len() >= 4 && bytes[..4] == *b"GIF8" {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

/// A local file as a `data:` URL (`localImageDataUri`): bounded, sniffed, and
/// re-checked on the bytes actually read.
pub fn local_image_data_uri(path: &str) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_LOCAL_IMAGE_BYTES as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > MAX_LOCAL_IMAGE_BYTES {
        return None;
    }
    let mime = sniff_image_mime(&bytes)?;
    Some(format!("data:{mime};base64,{}", encode_bytes(&bytes)))
}

fn encode_bytes(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The address to connect to, or nothing when any resolved address is not
/// public (`publicImageAddress`): a host answering with both a public and a
/// private address must not be reachable through the private one.
pub fn public_image_address(addresses: &[std::net::SocketAddr]) -> Option<std::net::SocketAddr> {
    if addresses.is_empty() || addresses.iter().any(|addr| !is_public_image_address(addr.ip())) {
        return None;
    }
    addresses.first().copied()
}

/// The next hop of an image redirect (`imageRedirect`), or nothing when it
/// must not be followed: budget spent, location unreadable, or the hop fails
/// exactly the validation the first URL passed.
pub fn image_redirect(location: Option<&str>, base: &url::Url, redirects: usize) -> Option<url::Url> {
    if redirects >= MAX_IMAGE_REDIRECTS {
        return None;
    }
    let value = location?;
    if value.is_empty() {
        return None;
    }
    let next = opencode_api::js::join_url(base, value).ok()?;
    let uri = valid_session_image_uri(next.as_str())?;
    if is_session_data_image_uri(&uri) {
        return None;
    }
    Some(next)
}

/// One loaded preview: decoded bytes plus the sniffed MIME the bytes actually are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedImage {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
}

/// A validated remote image body (`loadRemoteImage`): every hop is validated,
/// resolved and pinned anew (at most [`MAX_IMAGE_REDIRECTS`] hops), so a
/// redirect cannot downgrade the scheme or reach a private address the first
/// URL could not. Only 2xx, only an allowlisted type, only identity encoding,
/// and the byte cap holds while streaming; the body is sniffed again.
pub async fn load_remote_image(url: &url::Url) -> Option<LoadedImage> {
    // Re-validate the initial URL exactly as TS does (`loadRemoteImage`
    // re-checks `validSessionImageUri`), so a future unvetted caller cannot
    // sneak an http or credentialed URL past the call-site gates.
    if valid_session_image_uri(url.as_str()).is_none() || is_session_data_image_uri(url.as_str()) {
        return None;
    }
    let mut current = url.clone();
    for redirects in 0..=MAX_IMAGE_REDIRECTS {
        let host = current.host_str()?.trim_matches(|c| c == '[' || c == ']');
        let port = current.port_or_known_default().unwrap_or(443);
        let candidates = if let Ok(address) = host.parse::<std::net::IpAddr>() {
            vec![std::net::SocketAddr::new(address, port)]
        } else {
            tokio::net::lookup_host((host, port)).await.ok()?.collect::<Vec<_>>()
        };
        let chosen = public_image_address(&candidates)?;
        let pinned = os_socketaddr(chosen);
        let client = opencode_api::transport::client_builder()
            .no_proxy()
            .resolve_to_addrs(host, &[pinned])
            .timeout(IMAGE_REQUEST_TIMEOUT)
            .connect_timeout(IMAGE_REQUEST_TIMEOUT)
            .build()
            .ok()?;
        // `fetch_once` sends exactly one hop; the caller re-validates,
        // re-resolves and re-pins every redirect itself.
        let mut response = opencode_api::transport::fetch_once(
            client
                .get(current.as_str())
                .header("accept", "image/png,image/jpeg,image/webp,image/gif")
                .header("accept-encoding", "identity")
                .header("user-agent", "opencode-image-preview"),
        )
        .await
        .ok()?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            if redirects >= MAX_IMAGE_REDIRECTS {
                return None;
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            current = image_redirect(location.as_deref(), &current, redirects)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return None;
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !matches!(content_type.as_str(), "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif") {
            return None;
        }
        let encoding = response
            .headers()
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !encoding.is_empty() && encoding != "identity" {
            return None;
        }
        if let Some(length) = response.content_length()
            && length > MAX_REMOTE_IMAGE_BYTES as u64
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > MAX_REMOTE_IMAGE_BYTES {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let mime = sniff_image_mime(&bytes)?;
        return Some(LoadedImage { bytes, mime });
    }
    None
}

fn os_socketaddr(address: std::net::SocketAddr) -> std::net::SocketAddr {
    address
}

/// The preview for one source as a `data:` URL, without holding it
/// (`resolveImageToDataUri`): inline stays, stored media and local files are
/// sniffed, HTTPS goes through the guarded fetch. `None` means no preview.
pub async fn resolve_image_to_data_uri(source: &str, client: &opencode_api::client::Client) -> Option<String> {
    if is_session_data_image_uri(source) {
        return Some(source.to_owned());
    }
    if let Some(hash) = media_hash(source) {
        let input = ExperimentalMediaGetInput { hash: MediaHash(hash.to_owned()) };
        let bytes = client.experimental_media_get(&input).await.ok()?.to_vec();
        let mime = sniff_image_mime(&bytes)?;
        return Some(format!("data:{mime};base64,{}", encode_bytes(&bytes)));
    }
    if valid_session_image_uri(source).is_some() {
        let url = opencode_api::js::parse_url(source).ok()?;
        let loaded = load_remote_image(&url).await?;
        return Some(format!("data:{};base64,{}", loaded.mime, encode_bytes(&loaded.bytes)));
    }
    local_image_data_uri(source)
}

/// Decoding a preview `data:` URL (`decodeSessionImage`): base64 payload only,
/// whitespace stripped, empty payloads refused. Any non-`image/*` MIME still
/// decodes — the filename sniffs the bytes for the diff viewer's
/// `application/octet-stream` URLs.
pub fn decode_session_image(uri: &str) -> Option<Vec<u8>> {
    let (head, payload) = uri.split_once(',')?;
    let mime = head.strip_prefix("data:")?;
    let (mime, params) = mime.split_once(';')?;
    if !params.eq_ignore_ascii_case("base64") || mime.is_empty() || mime.contains([';', ',']) {
        return None;
    }
    let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return None;
    }
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(cleaned).ok().filter(|bytes| !bytes.is_empty())
}

/// The data URL's declared MIME extension (`MIME_EXTENSION` + subtype hint),
/// falling back to the sniffed bytes, then `png` (`sessionImageFilename`).
fn session_image_extension(mime: &str, data: &[u8]) -> String {
    let known = match mime {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        "image/ico" | "image/x-icon" | "image/vnd.microsoft.icon" => Some("ico"),
        "image/svg+xml" => Some("svg"),
        "image/avif" => Some("avif"),
        "image/bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        _ => None,
    };
    if let Some(ext) = known {
        return ext.to_owned();
    }
    if let Some(rest) = mime.strip_prefix("image/")
        && (1 <= rest.chars().count() && rest.chars().count() <= 30)
        && rest.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && rest.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'))
    {
        let candidate = rest.split('+').next().unwrap_or_default();
        let candidate = candidate.rsplit(['.', '-']).next().unwrap_or_default();
        if (1..=5).contains(&candidate.len()) && candidate.chars().all(|c| c.is_ascii_alphanumeric()) {
            return candidate.to_ascii_lowercase();
        }
    }
    sniff_image_extension(data).unwrap_or("png").to_owned()
}

fn sniff_image_extension(data: &[u8]) -> Option<&'static str> {
    if data.len() >= PNG_MAGIC.len() && data[..PNG_MAGIC.len()] == PNG_MAGIC {
        return Some("png");
    }
    if data.len() >= 3 && data[0] == 0xff && data[1] == 0xd8 && data[2] == 0xff {
        return Some("jpg");
    }
    if data.len() >= 4 && data[..4] == *b"GIF8" {
        return Some("gif");
    }
    if data.len() >= 4 && data[..4] == [0x00, 0x00, 0x01, 0x00] {
        return Some("ico");
    }
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// Whether `filename` is a Windows reserved device name (`WINDOWS_RESERVED`).
fn windows_reserved(filename: &str) -> bool {
    let stem = filename.split('.').next().unwrap_or(filename);
    let stem = stem.to_ascii_lowercase();
    matches!(stem.as_str(), "aux" | "con" | "nul" | "prn")
        || (stem.len() == 4
            && ((stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.as_bytes()[3].is_ascii_digit()
                && stem.as_bytes()[3] != b'0'))
}

/// Filename with the extension the bytes actually are (`sessionImageFilename`):
/// declared MIME first, then the sniffed bytes; the stem is scrubbed of
/// separators/controls/bidi, capped at 60, and reserved device names prefixed.
pub fn session_image_filename(uri: &str, label: Option<&str>, data: &[u8]) -> Option<String> {
    let (head, _) = uri.split_once(',')?;
    let mime = head.strip_prefix("data:")?.split(';').next()?.trim().to_ascii_lowercase();
    if mime.is_empty() {
        return None;
    }
    let extension = session_image_extension(&mime, data);
    let mut stem: String = label
        .unwrap_or_default()
        .chars()
        .map(|c| {
            let code = c as u32;
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || code <= 0x1f
                || (0x7f..=0x9f).contains(&code)
                || matches!(code, 0x200e | 0x200f | 0x202a..=0x202e | 0x2066..=0x2069)
            {
                '-'
            } else {
                c
            }
        })
        .collect();
    stem = stem.split_whitespace().collect::<Vec<_>>().join(" ");
    stem = stem.chars().take(60).collect();
    stem = stem.trim_matches(|c: char| matches!(c, '.' | ' ' | '-')).to_owned();
    if stem.is_empty() {
        stem = "opencode-image".to_owned();
    }
    // Strip a trailing image extension the label itself carried (the TS regex
    // removes `\.(png|jpe?g|webp|gif|ico|avif|bmp|tiff)$` before scrubbing; the
    // scrub above already removed separators, so check the cleaned stem).
    for ext in ["png", "jpg", "jpeg", "webp", "gif", "ico", "avif", "bmp", "tiff"] {
        let suffix = format!(".{ext}");
        if stem.len() > suffix.len() && stem.to_ascii_lowercase().ends_with(&suffix) {
            stem.truncate(stem.len() - suffix.len());
            stem = stem.trim_matches(|c: char| matches!(c, '.' | ' ' | '-')).to_owned();
            break;
        }
    }
    if stem.is_empty() {
        stem = "opencode-image".to_owned();
    }
    if windows_reserved(&stem) {
        stem = format!("_{stem}");
    }
    Some(format!("{stem}.{extension}"))
}

/// What the user typed in the save prompt (`resolveSessionImageDirectory`):
/// `~` and `~/…` against home, absolute as-is, relative against cwd; an
/// emptied field is `None`, never "save into the process cwd".
pub fn resolve_session_image_directory(input: &str, home: &str, cwd: &str) -> Option<String> {
    let value = input.trim();
    if value.is_empty() {
        return None;
    }
    if value == "~" {
        return Some(home.to_owned());
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return Some(opencode_util::path::Flavor::of(home).resolve(&[home, rest]));
    }
    let flavor = opencode_util::path::Flavor::of(cwd);
    if flavor.is_absolute(value) { Some(value.to_owned()) } else { Some(flavor.resolve(&[cwd, value])) }
}

/// Publishing attempts before a save gives up with too many copies.
pub const MAX_PUBLISH_ATTEMPTS: usize = 100;

/// The directory a save prompt defaults to: `~/Downloads`, never the working tree.
pub fn default_save_directory(home: &str) -> String {
    if home.is_empty() {
        return "Downloads".to_owned();
    }
    opencode_util::path::Flavor::of(home).join(&[home, "Downloads"])
}

/// Writes `bytes` into `directory` (created 0o700), never overwriting (`wx`,
/// 0o600), with `-2`, `-3`, … suffixes on collision (`publishUnique`).
/// Returns the path actually used.
pub fn save_session_image_bytes(directory: &str, filename: &str, bytes: &[u8]) -> std::io::Result<String> {
    if directory.trim().is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Image save directory is required"));
    }
    if directory.contains('\0') {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Image save directory is invalid"));
    }
    let dir = std::path::Path::new(directory);
    let existed = dir.exists();
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    if !existed {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    let (stem, extension) = match filename.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem.to_owned(), format!(".{ext}")),
        _ => (filename.to_owned(), String::new()),
    };
    for attempt in 1..=MAX_PUBLISH_ATTEMPTS {
        let name = if attempt == 1 { filename.to_owned() } else { format!("{stem}-{attempt}{extension}") };
        let target = dir.join(&name);
        match write_exclusive(&target, bytes) {
            Ok(()) => return Ok(target.to_string_lossy().into_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::other(format!("Image save directory {directory} holds too many copies")))
}

#[cfg(unix)]
fn write_exclusive(target: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(target)?.write_all(bytes)
}

#[cfg(not(unix))]
fn write_exclusive(target: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new().write(true).create_new(true).open(target)?.write_all(bytes)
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
        // Unmeasured counts as 16:9 (the TS defaults), so it sizes like Some((16, 9)).
        assert_eq!(preview_height(24, 32, None), 9);
        // Minimum is min(6, terminal height); the wanted height (9) wins over it.
        assert_eq!(preview_height(3, 32, None), 9);
        // Absurd aspect is bounded by columns*6.
        assert_eq!(preview_height(24, 10, Some((1, 100))), 60);
    }

    #[test]
    fn valid_uris_accept_only_public_https_and_clean_data() {
        let one = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8DwHwAFBQIAX8jx0gAAAABJRU5ErkJggg==";
        let data = format!("data:image/png;base64,{one}");
        assert_eq!(valid_session_image_uri(&data).as_deref(), Some(data.as_str()));
        assert!(is_session_data_image_uri(&data));
        assert_eq!(valid_session_image_uri(" data:image/png;base64,AAAA"), None);
        assert_eq!(valid_session_image_uri("data:image/png,AAAA"), None);
        assert_eq!(valid_session_image_uri("data:image/png;base64,A"), None);
        assert_eq!(valid_session_image_uri("http://example.com/a.png"), None);
        assert_eq!(valid_session_image_uri("https://user@example.com/a.png"), None);
        assert_eq!(valid_session_image_uri("https://127.0.0.1/a.png"), None);
        assert_eq!(valid_session_image_uri("https://[::1]/a.png"), None);
        assert_eq!(
            valid_session_image_uri("https://[2606:4700:4700::1111]/a.png").as_deref(),
            Some("https://[2606:4700:4700::1111]/a.png")
        );
        assert_eq!(valid_session_image_uri("https://example.com/a.png").as_deref(), Some("https://example.com/a.png"));
    }

    #[test]
    fn local_paths_decode_and_resolve_against_the_directory() {
        assert_eq!(local_image_path("chart%20one.png").as_deref(), Some("chart one.png"));
        assert_eq!(local_image_path("C:%5Ctmp%5Cchart.png").as_deref(), Some("C:/tmp/chart.png"));
        assert_eq!(local_image_path("file:///tmp/chart.png").as_deref(), Some("/tmp/chart.png"));
        assert_eq!(local_image_path("file://example.com/tmp/chart.png"), None);
        assert_eq!(local_image_path("//server/share/chart.png"), None);
        assert_eq!(local_image_path("https://example.com/chart.png"), None);
        assert_eq!(image_source("rel/chart.png", Some("/work")).as_deref(), Some("/work/rel/chart.png"));
        assert_eq!(image_source("rel/chart.png", None), None);
        assert_eq!(image_source("/abs/chart.png", None).as_deref(), Some("/abs/chart.png"));
    }

    #[test]
    fn markdown_sources_dedupe_bound_and_label() {
        let candidates = vec![
            ("a.png".to_owned(), "  first\u{200e} chart  ".to_owned()),
            ("a.png".to_owned(), "dup".to_owned()),
            ("https://127.0.0.1/x.png".to_owned(), "private".to_owned()),
            ("/abs/b.png".to_owned(), String::new()),
        ];
        let sources = markdown_image_sources(candidates, Some("/work"));
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].source, "/work/a.png");
        assert_eq!(sources[0].label, "first  chart");
        assert_eq!(sources[1].source, "/abs/b.png");
        assert_eq!(sources[1].label, "Image");
        assert_eq!(image_label("x".repeat(200).as_str()).chars().count(), 120);
    }

    #[test]
    fn sniff_names_only_decodable_containers() {
        assert_eq!(sniff_image_mime(b"\x89PNG\r\n\x1a\nxxxx"), Some("image/png"));
        assert_eq!(sniff_image_mime(b"\xff\xd8\xff\xe0xxxx"), Some("image/jpeg"));
        assert_eq!(sniff_image_mime(b"GIF89axxxx"), Some("image/gif"));
        assert_eq!(sniff_image_mime(b"RIFF....WEBPxxxx"), Some("image/webp"));
        assert_eq!(sniff_image_mime(b"not an image"), None);
        assert_eq!(sniff_image_mime(b""), None);
    }

    #[test]
    fn local_files_are_capped_and_must_sniff_as_images() {
        let dir = std::env::temp_dir().join("opencode-image-loader-test");
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("one.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\npayload").unwrap();
        let uri = local_image_data_uri(png.to_str().unwrap()).unwrap();
        assert!(uri.starts_with("data:image/png;base64,"), "{uri}");
        let text = dir.join("note.png");
        std::fs::write(&text, b"hello text").unwrap();
        assert_eq!(local_image_data_uri(text.to_str().unwrap()), None);
        assert_eq!(local_image_data_uri("/nonexistent/image.png"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redirect_and_public_address_guards_match_the_reference() {
        let base = opencode_api::js::parse_url("https://example.com/a.png").unwrap();
        assert!(image_redirect(Some("https://cdn.example.com/b.png"), &base, 0).is_some());
        assert_eq!(image_redirect(Some("http://cdn.example.com/b.png"), &base, 0), None);
        assert_eq!(image_redirect(Some("https://cdn.example.com/b.png"), &base, 3), None);
        assert_eq!(image_redirect(None, &base, 0), None);
        let mixed = [std::net::SocketAddr::from(([1, 1, 1, 1], 443)), std::net::SocketAddr::from(([10, 0, 0, 1], 443))];
        assert_eq!(public_image_address(&mixed), None);
        let publics = [std::net::SocketAddr::from(([1, 1, 1, 1], 443))];
        assert_eq!(public_image_address(&publics).map(|addr| addr.ip()), Some(std::net::IpAddr::from([1, 1, 1, 1])));
    }

    #[test]
    fn save_filenames_sanitize_and_sniff_the_extension() {
        let png = b"\x89PNG\r\n\x1a\nrest";
        let uri = "data:application/octet-stream;base64,iVBORw0KGgo=";
        assert_eq!(decode_session_image(uri).unwrap().len(), 8);
        assert_eq!(decode_session_image("data:image/png;base64,"), None);
        assert_eq!(decode_session_image("https://example.com/a.png"), None);
        assert_eq!(session_image_filename(uri, Some("my chart.png"), png).as_deref(), Some("my chart.png"));
        assert_eq!(
            session_image_filename("data:image/jpeg;base64,/9j/", None, png).as_deref(),
            Some("opencode-image.jpg")
        );
        assert_eq!(
            session_image_filename("data:image/png;base64,AAAA", Some("../evil/con"), png).as_deref(),
            Some("evil-con.png")
        );
        assert_eq!(session_image_filename("data:image/png;base64,AAAA", Some("con"), png).as_deref(), Some("_con.png"));
        assert_eq!(
            session_image_filename("data:application/octet-stream;base64,iVBORw0KGgo=", None, png).as_deref(),
            Some("opencode-image.png")
        );
    }

    #[test]
    fn save_directories_resolve_like_the_reference() {
        assert_eq!(resolve_session_image_directory("", "/home/u", "/work"), None);
        assert_eq!(resolve_session_image_directory("  ", "/home/u", "/work"), None);
        assert_eq!(resolve_session_image_directory("~", "/home/u", "/work").as_deref(), Some("/home/u"));
        assert_eq!(resolve_session_image_directory("~/pics", "/home/u", "/work").as_deref(), Some("/home/u/pics"));
        assert_eq!(resolve_session_image_directory("/abs/dir", "/home/u", "/work").as_deref(), Some("/abs/dir"));
        assert_eq!(resolve_session_image_directory("rel/dir", "/home/u", "/work").as_deref(), Some("/work/rel/dir"));
        assert_eq!(default_save_directory("/home/u"), "/home/u/Downloads");
    }

    #[test]
    fn save_publishes_uniquely_without_overwriting() {
        let dir = std::env::temp_dir().join("opencode-image-save-test");
        let _ = std::fs::remove_dir_all(&dir);
        let target = dir.join("sub");
        let first = save_session_image_bytes(target.to_str().unwrap(), "a.png", b"one").unwrap();
        let second = save_session_image_bytes(target.to_str().unwrap(), "a.png", b"two").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        assert!(save_session_image_bytes("", "a.png", b"x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
