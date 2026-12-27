//! A rename pencil beside the sidebar title.
//!
//! Port of the TS fork's `feature-plugins/sidebar/title-rename.tsx`: claims
//! the `sidebar.title.actions` slot, prompts for a title, and renames the
//! session through `session.update`. An empty title keeps the old one.

use opencode_api::client::Client;
use opencode_api::generated::SessionUpdateInput;
use opencode_plugin::abi::v2::{Node, Place, Surface};
use opencode_plugin::abi::{
    self, Action, Click, Command, Dialog, Layout, Placement, Prompt, RequestId, Span, Toast, Variant,
};
use opencode_plugin::slot;

use super::fetch::fetch_of;
use super::kept;

use crate::prelude::*;

const ASK: &str = "sidebar.title.ask";
const ROOT: &str = "title-rename";

pub fn plugin() -> abi::Plugin {
    abi::Plugin { id: "opencode.sidebar.title.rename", setup }
}

#[derive(Default)]
struct State {
    /// The session the open rename prompt belongs to, captured as it opened.
    prompted: RefCell<Option<String>>,
    pending: RefCell<HashMap<RequestId, String>>,
}

fn setup(setup: &mut abi::Setup) -> Result<(), String> {
    let state = Rc::new(State::default());
    let rename = state.clone();
    setup.command(Command::new("sidebar.title.rename"), move |host, input| {
        let Some(session) = input.filter(|session| !session.is_empty()) else { return };
        let title = host.session(session).and_then(|session| session.info.title).unwrap_or_default();
        *rename.prompted.borrow_mut() = Some(session.to_owned());
        host.dialog(Dialog::Prompt(
            Prompt::new("Rename session", Action::command(ASK)).placeholder("Session title").value(title),
        ));
    });
    let asked = state.clone();
    setup.command(Command::new(ASK), move |host, input| {
        let Some(session) = asked.prompted.borrow_mut().take() else { return };
        let Some(title) = input.map(str::trim).filter(|title| !title.is_empty()) else { return };
        let title = title.to_owned();
        let input = SessionUpdateInput {
            session_id: SessionID(session.clone()),
            title: Some(title.clone()),
            ..SessionUpdateInput::default()
        };
        let call = Client::session_update_call(&input).expect("the rename input encodes");
        match host.try_fetch(fetch_of(call)) {
            Ok(id) => drop(asked.pending.borrow_mut().insert(id, title)),
            Err(error) => host.toast(Toast::new(Variant::Error, format!("Failed to rename session: {error}"))),
        }
    });
    let replied = state.clone();
    setup.on_reply(move |host, id, reply| {
        if replied.pending.borrow_mut().remove(&id).is_none() {
            return;
        }
        if let Err(error) = reply {
            host.toast(Toast::new(Variant::Error, format!("Failed to rename session: {error}")));
        }
    });

    setup.surface(Surface::new("title-rename", Place::Slot(Placement::append(slot::SIDEBAR_TITLE_ACTIONS)), |cx| {
        let Some(session) = cx.input.slot.as_ref().and_then(|slot| slot.session_id.as_deref()) else {
            return super::hidden(ROOT);
        };
        let changed = &cx.input.changed;
        if !(changed.all || changed.local) {
            return kept(ROOT);
        }
        Node::text([Span::new("✎").fg("text.muted")])
            .layout(Layout::default().shrink(false))
            .on_click(Click::command("sidebar.title.rename").input(session))
            .with_id(ROOT)
    }));
    Ok(())
}
