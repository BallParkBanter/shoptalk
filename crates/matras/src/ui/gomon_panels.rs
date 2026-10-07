//! Extensions of the big call view: in-call chat, people and moderation,
//! recording, lobby… (meeting-web parity). The call code calls the hooks below
//! at fixed points; this placeholder gives them their plain behaviour until
//! the panels land.
//!
//! Extension points on the stage (`self.stage`, see `gomon_stage.rs`):
//! `menu()` + `actions()` (the header's "more" menu, `call.<name>` actions),
//! `set_side_panel()` / `show_side_panel()`, `add_header_widget()`,
//! `add_header_widget_wide()`, `add_overlay()`; `Ui::set_stage_open(true)`
//! opens the stage.

use std::rc::Rc;

use super::call_dock::HostAction;
use super::Ui;

/// Whatever state the extensions keep, on `Ui::gomon`.
#[derive(Default)]
pub(super) struct Panels {}

/// What to tell the user when the server takes us out of the call.
pub(super) fn ended_text(reason: &str) -> &'static str {
    match reason {
        "REMOVED" => "Вас удалили из звонка.",
        "AUTH_REVOKED" => "Доступ к звонку отозван.",
        _ => "Звонок завершён.",
    }
}

impl Ui {
    /// Once, when the window is built.
    pub(super) fn gomon_panels_init(self: &Rc<Self>) {}

    /// We joined a call.
    pub(super) fn gomon_started(self: &Rc<Self>) {}

    /// The call is over for us.
    pub(super) fn gomon_ended(self: &Rc<Self>) {}

    /// After every redraw of the call UI (dock and stage).
    pub(super) fn gomon_refresh(&self) {}

    /// A fresh media-API snapshot of the call we are in.
    pub(super) fn gomon_snapshot(self: &Rc<Self>, _snapshot: &gomon::media::Call) {}

    /// A server control message (reaction, muted, unmute request).
    pub(super) fn gomon_server(self: &Rc<Self>, msg: gomon::ServerMsg) {
        match msg {
            gomon::ServerMsg::Muted { by, .. } => {
                self.toast(&format!("{by} выключил(а) ваш микрофон."))
            }
            gomon::ServerMsg::UnmuteRequest { by, .. } => {
                self.toast(&format!("{by} просит включить микрофон."))
            }
            gomon::ServerMsg::Reaction { .. } => {}
        }
    }

    /// Ends the call for everyone (a confirmation comes with the panels).
    pub(super) fn confirm_end_for_all(self: &Rc<Self>) {
        self.host_control(String::new(), HostAction::EndCall);
    }
}
