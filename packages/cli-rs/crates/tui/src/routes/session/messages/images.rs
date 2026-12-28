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
    /// The media tiles shown under the `rich_media` flag (`SessionMedia`), above the band row.
    strip: Box<crate::media::tile::Strip>,
    padding_left: u16,
    app: App,
    data: Data,
    tui: std::rc::Weak<crate::app::Tui>,
    /// Column holding the tile strip and, below it, the markdown/attachment band row.
    /// The two are siblings, as in TS (`TextPart` renders `SessionMedia` and `TextImages`
    /// side by side), never substitutes for each other.
    root: View,
    band_root: View,
    /// The band images shown, and the terminal size they were laid out at.
    rendered: RefCell<Option<(Gallery, (u16, u16))>>,
    /// Bytes read for `media:` refs, by URI, shared by the row's images.
    media: Rc<RefCell<HashMap<String, Vec<u8>>>>,
    texts: Rc<RefCell<Vec<Text>>>,
    /// Whether the tile strip currently shows items (its visibility is not readable back).
    strip_shown: Cell<bool>,
}

impl Images {
    pub fn new(cx: &Context<'_>, padding_left: u16) -> Self {
        let band_root = View::new(cx.app)
            .row()
            .shrink(0.0)
            .gap(1)
            .padding_edge(Edge::Top, 1)
            .padding_edge(Edge::Left, padding_left)
            .padding_edge(Edge::Right, 2)
            .padding_edge(Edge::Bottom, 1)
            .visible(false);
        let strip = Box::new(crate::media::tile::Strip::new(cx.tui));
        let root = View::new(cx.app)
            .column()
            .shrink(0.0)
            .padding_edge(Edge::Left, padding_left)
            .padding_edge(Edge::Right, 2)
            .child(strip.root())
            .child(&band_root)
            .visible(false);
        Self {
            strip,
            padding_left,
            app: cx.app.clone(),
            data: cx.tui.data.clone(),
            tui: cx.tui.weak(),
            root,
            band_root,
            rendered: RefCell::default(),
            media: Rc::default(),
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
        self.band_root.clear();
        self.texts.borrow_mut().clear();
        self.band_root.visible(!uris.is_empty());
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
            self.band_root.add(&cell);
        }
        if images.len() > VISIBLE {
            let more = Text::new(&self.app, format!("+{} more", images.len() - VISIBLE)).wrap(WrapMode::None);
            self.band_root.add(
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
        self.sync_root();
    }

    /// The column is visible exactly when one of its two rows is.
    fn sync_root(&self) {
        let band_shown = self.rendered.borrow().as_ref().is_some_and(|(images, _)| !images.is_empty());
        self.root.visible(self.strip_shown.get() || band_shown);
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
}
