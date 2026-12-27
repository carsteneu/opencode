//! The sidebar footer's identity lines: OpenCode version and the session id.
//!
//! Port of the TS fork's `feature-plugins/sidebar/footer-identity.tsx`.
//! Appending keeps the built-in footer (getting-started card, working
//! directory) intact.

use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{self, Layout, Placement, Span};
use opencode_plugin::slot;

use super::{hidden, kept};

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.sidebar.footer.identity", setup }
}

const ROOT: &str = "identity";

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    setup.surface(Surface::new("identity", Place::Slot(Placement::append(slot::SIDEBAR_FOOTER)), |cx| {
        let Some(session) = cx.input.slot.as_ref().and_then(|slot| slot.session_id.as_deref()) else {
            return hidden(ROOT);
        };
        let changed = &cx.input.changed;
        if !(changed.all || changed.local) {
            return kept(ROOT);
        }
        let version = cx.read.info().version;
        let dot = Span::new("•").fg("text.feedback.success.base");
        Node::column(vec![
            Node::text(vec![
                dot.clone(),
                Span::new(" ").fg("text.muted"),
                Span::new("Open").fg("text.muted").bold(),
                Span::new("Code").fg("text.muted").bold(),
                Span::new(format!(" {version}")).fg("text.muted"),
            ]),
            Node::text(vec![dot, Span::new(" ").fg("text.muted"), Span::new(session).fg("text.muted")]),
        ])
        .gap(1)
        .layout(Layout::default().shrink(false))
        .with_id(ROOT)
    }));
    Ok(())
}
