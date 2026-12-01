//! What stands in for `web_share_ui.rs` in a build without the `web-share` feature: the
//! same functions, doing nothing, so the rest of the app calls them without a `cfg`.

use super::*;
use iced::widget::column;

pub const AVAILABLE: bool = false;

#[derive(Debug, Clone)]
pub enum Msg {}

#[derive(Default)]
pub struct Ui;

pub fn update(_state: &mut State, msg: Msg) -> Task<Message> {
    match msg {}
}

pub fn sync(_state: &mut State) {}

pub fn subscription() -> Subscription<Message> {
    Subscription::none()
}

pub fn shutdown() {}

pub fn header_button(_state: &State, _key: &str, _pane: pane_grid::Pane) -> Option<Element<'static, Message>> {
    None
}

pub fn menu_open(_state: &State) -> bool {
    false
}

pub fn dismiss(_state: &mut State) -> bool {
    false
}

pub fn menu_view(_state: &State) -> Option<Element<'static, Message>> {
    None
}

pub fn tab_dot(_ws: &Workspace) -> Option<Element<'static, Message>> {
    None
}

pub fn overview_chip(_key: &str) -> Option<(Element<'static, Message>, f32)> {
    None
}

pub fn settings_view(_state: &State) -> iced::widget::Column<'static, Message> {
    column![]
}
