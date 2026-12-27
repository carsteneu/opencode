//! Home/End move the composer buffer while the composer is focused and non-empty.
//!
//! Port of the TS fork's `feature-plugins/prompt/home-end.tsx`: v2 binds bare
//! Home/End to transcript navigation (`session.first`/`session.last`) even
//! while the composer is focused, and `input.buffer.home`/`input.buffer.end`
//! default to `none`. This layer (priority 10 over the host's own) restores
//! the v1 binding: with a focused, non-empty composer the keys move the
//! buffer cursor; with no editor focused, or an empty composer, the handler
//! passes, so the transcript jump still fires. The ABI exposes the composer
//! text and focus through [`abi::Read::composer`]; there is no goto-buffer
//! edit, so the cursor move goes through [`abi::Host::dispatch`] of the host's
//! own `input.buffer.home`/`input.buffer.end` commands — but only when the
//! composer can act, so the key is never reported handled while the command
//! is unreachable (the TS plugin's core point).

use opencode_plugin::abi::interact::{Bind, Event, Handled, Layer, LayerScope};
use opencode_plugin::abi::{self, Host};

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.prompt.home-end", setup }
}

const HOME: &str = "prompt.buffer.home";
const END: &str = "prompt.buffer.end";

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let layer = Layer::default().scope(LayerScope::Composer).priority(10).keys([
        Bind::command(HOME, "input.buffer.home").key("home").title("Buffer start"),
        Bind::command(END, "input.buffer.end").key("end").title("Buffer end"),
    ]);
    setup.layer(layer, |host, event| match event {
        Event::Key(key) if key.bind.as_deref() == Some(HOME) => move_buffer(host, "input.buffer.home"),
        Event::Key(key) if key.bind.as_deref() == Some(END) => move_buffer(host, "input.buffer.end"),
        _ => Handled::Pass,
    });
    Ok(())
}

/// Moves the focused buffer when it has text to move in; passes otherwise.
fn move_buffer(host: &dyn Host, command: &str) -> Handled {
    let Some(composer) = host.composer() else { return Handled::Pass };
    if !composer.focused {
        return Handled::Pass;
    }
    // An empty composer has no cursor to move, so the key belongs to
    // transcript navigation. With text in it the key always stays in the
    // input, even when the cursor already sits at the edge.
    if composer.text.is_empty() {
        return Handled::Pass;
    }
    host.dispatch(command, None);
    Handled::Consume
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencode_plugin::abi::{Composer, Read, ThemeMode};

    struct Fake {
        composer: Option<Composer>,
        dispatched: std::cell::RefCell<Vec<String>>,
    }

    impl Fake {
        fn new(text: &str, focused: bool) -> Self {
            Self {
                composer: Some(Composer { text: text.to_owned(), cursor: 0, focused }),
                dispatched: Default::default(),
            }
        }
    }

    impl Read for Fake {
        fn theme_mode(&self) -> ThemeMode {
            ThemeMode::Dark
        }
        fn color(&self, _token: &str) -> Option<abi::Rgba> {
            None
        }
        fn composer(&self) -> Option<Composer> {
            self.composer.clone()
        }
    }

    impl Host for Fake {
        fn storage_set(&self, _key: &str, _value: serde_json::Value) {}
        fn dispatch(&self, name: &str, _input: Option<&str>) {
            self.dispatched.borrow_mut().push(name.to_owned());
        }
        fn toast(&self, _toast: abi::Toast) {}
        fn attention(&self, _attention: abi::Attention) {}
        fn open_route(&self, _name: &str) {}
        fn navigate(&self, _route: abi::Route) {}
        fn try_fetch(&self, _fetch: abi::Fetch) -> Result<abi::RequestId, String> {
            Err("none".into())
        }
        fn dialog(&self, _dialog: abi::Dialog) {}
        fn copy(&self, _text: &str, _then: Option<abi::Action>) {}
    }

    #[test]
    fn only_a_focused_non_empty_composer_takes_home_and_end() {
        let fake = Fake::new("draft", true);
        assert_eq!(move_buffer(&fake, "input.buffer.home"), Handled::Consume);
        assert_eq!(fake.dispatched.borrow().as_slice(), ["input.buffer.home"]);

        let empty = Fake::new("", true);
        assert_eq!(move_buffer(&empty, "input.buffer.home"), Handled::Pass);
        assert!(empty.dispatched.borrow().is_empty());

        let blurred = Fake::new("draft", false);
        assert_eq!(move_buffer(&blurred, "input.buffer.end"), Handled::Pass);
        assert!(blurred.dispatched.borrow().is_empty());

        let none = Fake { composer: None, dispatched: Default::default() };
        assert_eq!(move_buffer(&none, "input.buffer.home"), Handled::Pass);
    }
}
