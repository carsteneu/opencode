//! Full-size image preview with navigation between attachments.

use opencode_tui_ui::dialog::{DialogCx, DialogOptions, DialogSize, FooterAction, FooterProps, layout};
use opencode_tui_ui::prompt::{Prompt, PromptProps, prompt};
use opencode_tui_ui::prompt_input::attach::data_uri;
use opentui::native::ImageFit;
use opentui::widget::ImageView;

use crate::prelude::*;
use crate::routes::session::messages::images::{
    decode_session_image, default_save_directory, resolve_image_to_data_uri, resolve_session_image_directory,
    save_session_image_bytes, session_image_filename,
};

pub fn show(tui: &Tui, images: Vec<(String, Option<String>)>, initial: usize) {
    show_closing(tui, images, initial, None, None);
}

pub fn show_closing(
    tui: &Tui,
    images: Vec<(String, Option<String>)>,
    initial: usize,
    on_close: Option<Box<dyn FnOnce()>>,
    key: Option<String>,
) {
    if images.is_empty() {
        return;
    }
    let viewer = Rc::new(Viewer {
        tui: tui.weak(),
        index: Cell::new(initial.min(images.len() - 1)),
        images,
        root: View::new(&tui.app),
        cx: RefCell::new(Weak::new()),
        media: RefCell::default(),
    });
    let built = viewer.clone();
    tui.dialogs.replace(
        move |cx| {
            let viewer = built.clone();

            cx.dialogs.set_centered(true);
            *viewer.cx.borrow_mut() = Rc::downgrade(cx);
            let step = |direction: isize| {
                bind!(viewer, |viewer, _: Option<&str>, _: Option<&KeyEvent>| viewer.step(direction))
            };
            cx.layer(
                KeymapLayer::new(vec![
                    TuiCommand::inline("left", step(-1)).title("Previous image").group("Dialog"),
                    TuiCommand::inline("right", step(1)).title("Next image").group("Dialog"),
                    TuiCommand::new(
                        "dialog.image.save",
                        bind!(viewer, |viewer, _: Option<&str>, _: Option<&KeyEvent>| viewer.save()),
                    )
                    .bind(opencode_tui_ui::keymap::Bind::Key("s".into()))
                    .title("Save image")
                    .group("Dialog"),
                ])
                .priority(1)
                .bindings(["dialog.image.save"]),
            );
            viewer.draw();
            let root = viewer.root.clone();
            // The dialog owns the viewer; its handlers hold weak references.
            cx.on_close(opentui::keymap::Disposer::new(move || drop(viewer)));
            root
        },
        on_close,
        DialogOptions::new(DialogSize::XLarge).key(key.unwrap_or_else(|| "prompt-image-viewer".to_owned())),
    );
}

struct Viewer {
    tui: Weak<Tui>,
    images: Vec<(String, Option<String>)>,
    index: Cell<usize>,
    root: View,
    cx: RefCell<Weak<DialogCx>>,
    /// Bytes of `media:` refs by URI; `None` for a read that failed.
    media: RefCell<HashMap<String, Option<Vec<u8>>>>,
}

impl Viewer {
    fn step(self: &Rc<Self>, direction: isize) {
        let count = self.images.len();
        if count < 2 {
            return;
        }
        let next = (self.index.get() as isize + direction).rem_euclid(count as isize);
        self.index.set(next as usize);
        // A footer action runs inside the footer this replaces, so the redraw waits.
        if let Some(tui) = self.tui.upgrade() {
            tui.app.defer(bind!(self, |viewer, _| viewer.draw()));
        }
    }

    fn draw(self: &Rc<Self>) {
        let (Some(tui), Some(cx)) = (self.tui.upgrade(), self.cx.borrow().upgrade()) else { return };
        let app = &cx.app;
        let theme = &cx.theme;
        let index = self.index.get();
        let (uri, label) = &self.images[index];
        let height = app.size().1.saturating_sub(8).max(3);
        let (image, failed) = match self.bytes(&tui, uri) {
            Load::Pending => (None, false),
            Load::Failed => (None, true),
            Load::Ready(bytes) => {
                let view = ImageView::new(app).fit(ImageFit::Contain).width(Length::Percent(100.0)).height(height);
                match view.load(&bytes) {
                    Ok(view) => (Some(view), false),
                    Err(_) => (None, true),
                }
            }
        };
        let body = View::new(app).height(height);
        if let Some(image) = &image {
            body.add(image);
        }
        let name = if failed {
            "No preview".to_owned()
        } else {
            label.clone().unwrap_or_else(|| format!("Image {}", index + 1))
        };
        let footer_text = Text::new(app, name)
            .fg(if failed { theme.text.feedback.error.base } else { theme.text.muted })
            .wrap(WrapMode::None)
            .truncate(true);
        let mut primary = vec![FooterAction::new("save").key("s").on_trigger(bind!(self, |viewer| viewer.save()))];
        if self.images.len() > 1 {
            let action = |title: &str, key: &str, direction: isize| {
                FooterAction::new(title).key(key).on_trigger(bind!(self, |viewer| viewer.step(direction)))
            };
            primary.push(action("previous", "←", -1));
            primary.push(action("next", "→", 1));
        }
        let head = header(
            &cx,
            HeaderProps { title: format!("Image {} of {}", index + 1, self.images.len()), ..HeaderProps::default() },
        );
        self.root.clear();
        self.root.add(&layout(
            &cx,
            &head,
            &body,
            Some(FooterProps { primary, children: vec![footer_text.as_any()], ..FooterProps::default() }),
        ));
        app.request_redraw();
    }

    /// The image's bytes: a `data:` URI decodes in place; a `media:` ref, a remote image and a
    /// local file resolve the way the transcript's preview does (`resolve_image_to_data_uri`).
    fn bytes(self: &Rc<Self>, tui: &Tui, uri: &str) -> Load {
        if let Some(bytes) = data_uri(uri) {
            return Load::Ready(bytes);
        }
        if let Some(cached) = self.media.borrow().get(uri) {
            return cached.clone().map_or(Load::Failed, Load::Ready);
        }
        let client = tui.data.client().clone();
        let (weak, key) = (Rc::downgrade(self), uri.to_owned());
        let source = uri.to_owned();
        tui.app.spawn(
            async move { resolve_image_to_data_uri(&source, &client).await },
            bind!(weak, |viewer, _, result| {
                let bytes = result.and_then(|data| decode_session_image(&data));
                viewer.media.borrow_mut().insert(key, bytes);
                viewer.draw();
            }),
        );
        Load::Pending
    }

    /// Opens the directory prompt for the current image (`DialogImageSave`).
    fn save(self: &Rc<Self>) {
        let Some(tui) = self.tui.upgrade() else { return };
        let (uri, label) = self.images[self.index.get()].clone();
        let home = opencode_local::paths::home();
        let cwd = opencode_local::paths::current_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| opencode_local::paths::home());
        let default_dir = default_save_directory(&home);
        let weak = Rc::downgrade(self);
        let closed = Rc::new(Cell::new(false));
        let prompt_slot: Rc<RefCell<Option<Prompt>>> = Rc::default();
        let slot = prompt_slot.clone();
        let tui2 = tui.clone();
        tui.dialogs.replace(
            move |cx| {
                let (weak2, uri2, label2, home2, cwd2, default2) =
                    (weak.clone(), uri.clone(), label.clone(), home.clone(), cwd.clone(), default_dir.clone());
                let slot2 = slot.clone();
                let closed2 = closed.clone();
                let tui3_weak = Rc::downgrade(&tui2);
                let (view, handle) = prompt(
                    cx,
                    PromptProps {
                        title: "Save image".into(),
                        size: DialogSize::Large,
                        value: Some(default2.clone()),
                        busy_text: Some("Saving image...".into()),
                        description: Some({
                            let (home2, cwd2, default2) = (home2.clone(), cwd2.clone(), default2.clone());
                            Rc::new(move |cx| {
                                let default_shown = opencode_tui_ui::path::abbreviate_home(&default2, &home2);
                                let cwd_shown = opencode_tui_ui::path::abbreviate_home(&cwd2, &home2);
                                Text::new(
                                    &cx.app,
                                    format!(
                                        "Directory. {default_shown} by default; relative paths resolve against {cwd_shown}. The filename is generated automatically."
                                    ),
                                )
                                .fg(cx.theme.text.muted)
                                .as_any()
                            })
                        }),
                        on_confirm: Some({
                            let (slot2, home2, cwd2, uri2, label2, _weak2, tui3_weak, closed2) =
                                (slot2.clone(), home2.clone(), cwd2.clone(), uri2.clone(), label2.clone(), weak2.clone(), tui3_weak.clone(), closed2.clone());
                            Rc::new(move |value: &str| {
                            let Some(directory) = resolve_session_image_directory(value, &home2, &cwd2) else {
                                if let Some(tui) = tui3_weak.upgrade() {
                                    tui.toasts.error("Image save directory is required");
                                }
                                return;
                            };
                            let Some(prompt) = slot2.borrow().clone() else { return };
                            prompt.set_busy(true);
                            let Some(tui) = tui3_weak.upgrade() else { return };
                            let client = tui.data.client().clone();
                            let uri3 = uri2.clone();
                            let label3 = label2.clone();
                            // The completion binds the prompt slot and the Tui — not the
                            // Viewer, which `replace` has already destroyed (`bind!` is
                            // weak-only, so a Viewer-bound callback would never fire:
                            // no toast, no dismiss, no busy-clear). A `closed` guard
                            // (the TS `closed` flag) drops a completion whose prompt
                            // was dismissed mid-save, so it cannot close an unrelated
                            // dialog opened afterwards.
                            let slot_completion = slot2.clone();
                            let dialog_completion = tui.dialogs.clone();
                            let toasts_completion = tui.toasts.clone();
                            let tui_weak_completion = Rc::downgrade(&tui);
                            let closed_completion = closed2.clone();
                            tui.app.spawn(
                                async move {
                                    let resolved = resolve_image_to_data_uri(&uri3, &client).await;
                                    let source = resolved.as_deref().unwrap_or(&uri3);
                                    let data = decode_session_image(source);
                                    let filename = data
                                        .as_deref()
                                        .and_then(|bytes| session_image_filename(source, label3.as_deref(), bytes));
                                    match (data, filename) {
                                        (Some(bytes), Some(filename)) => {
                                            save_session_image_bytes(&directory, &filename, &bytes)
                                                .map_err(|error| error.to_string())
                                        }
                                        _ => Err("Image preview is not a base64 data URL".to_owned()),
                                    }
                                },
                                move |_, result| {
                                    if closed_completion.get() {
                                        return;
                                    }
                                    let Some(_tui) = tui_weak_completion.upgrade() else { return };
                                    match result {
                                        Ok(target) => {
                                            let home = opencode_local::paths::home();
                                            let shown =
                                                opencode_tui_ui::path::abbreviate_home(&target, &home);
                                            let base = std::path::Path::new(&target)
                                                .file_name()
                                                .map(|name| name.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| target.clone());
                                            toasts_completion.show(
                                                ToastOptions::new(Variant::Success, format!("Saved {base} to {shown}")),
                                            );
                                            dialog_completion.clear();
                                        }
                                        Err(error) => {
                                            if let Some(prompt) = slot_completion.borrow().clone() {
                                                prompt.set_busy(false);
                                            }
                                            toasts_completion.error(error);
                                        }
                                    }
                                },
                            );
                            })
                        }),
                        ..PromptProps::default()
                    },
                );
                *slot2.borrow_mut() = Some(handle);
                view
            },
            None,
            DialogOptions::new(DialogSize::Large).key("prompt-image-save".to_owned()),
        );
        let _ = prompt_slot;
    }
}

enum Load {
    Pending,
    Ready(Vec<u8>),
    Failed,
}
