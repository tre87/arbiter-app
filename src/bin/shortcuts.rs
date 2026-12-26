//! The shortcuts dialog (the titlebar's button with the four arrows): the keys the app
//! takes and what the mouse does, in groups, in as many columns as the window has room
//! for. A test holds the list against `handle_key`, so a new key cannot be left out.

use iced::widget::column;

use super::*;

/// One section of the dialog.
struct Group {
    title: &'static str,
    /// What happens, and what to press for it, joined by " + ". `Mod` is Cmd on macOS and
    /// Ctrl elsewhere.
    rows: &'static [(&'static str, &'static str)],
    /// Whether the last part of each row's input is a mouse action rather than a key.
    mouse: bool,
    note: Option<&'static str>,
}

const WORKSPACES: Group = Group {
    title: "Workspaces",
    rows: &[
        ("New workspace", "Ctrl + Shift + T"),
        ("Next workspace", "Ctrl + Tab"),
        ("Previous workspace", "Ctrl + Shift + Tab"),
        ("Go to a workspace", "Ctrl + 1 to 9"),
    ],
    mouse: false,
    note: None,
};

const PANES: Group = Group {
    title: "Panes",
    rows: &[
        ("Split right", "Ctrl + Shift + R"),
        ("Split down", "Ctrl + Shift + D"),
        ("Move between panes", "Ctrl + Shift + Arrows"),
        ("Resize", "Alt + Shift + Arrows"),
        ("Make all the same size", "Ctrl + Shift + E"),
        ("Close the pane", "Ctrl + Shift + W"),
    ],
    mouse: false,
    note: None,
};

const TOOLS: Group = Group {
    title: "Windows and tools",
    rows: &[
        ("Overview", "Ctrl + Shift + O"),
        ("Claude's activity log", "Ctrl + Shift + G"),
        ("Wake a machine", "Ctrl + Shift + M"),
        ("Test notification", "Ctrl + Shift + P"),
        ("Bring all windows back", "Ctrl + Shift + H"),
        ("Close a dialog or menu", "Esc"),
    ],
    mouse: false,
    note: None,
};

const TERMINAL: Group = Group {
    title: "Terminal",
    rows: &[
        ("Copy the selection", "Mod + C"),
        ("Paste", "Mod + V"),
        ("Find", "Mod + F"),
        ("Next match", "Enter"),
        ("Attach a screenshot", "Ctrl + Shift + S"),
        ("Attach files", "Ctrl + Shift + A"),
    ],
    mouse: false,
    note: None,
};

const CLAUDE: Group = Group {
    title: "Claude",
    rows: &[("New line in a prompt", "Shift + Enter"), ("Switch mode", "Shift + Tab"), ("Stop", "Esc")],
    mouse: false,
    note: None,
};

const FILES: Group = Group {
    title: "Files",
    rows: &[
        ("Show the explorer", "Ctrl + Shift + F"),
        ("Save", "Ctrl + S"),
        ("Undo", "Ctrl + Z"),
        ("Redo", "Ctrl + Y"),
        ("Close the file", "Ctrl + W"),
    ],
    mouse: false,
    note: None,
};

const MOUSE: Group = Group {
    title: "Mouse",
    rows: &[
        ("Select a word", "Double-click"),
        ("Select a line", "Triple-click"),
        ("Open a link", "Mod + Click"),
        ("Terminal menu", "Right-click"),
        ("Pane menu", "Right-click its header"),
        ("Workspace menu", "Right-click its tab"),
        ("Reorder workspaces", "Drag a tab"),
        ("Resize panes", "Drag the divider"),
        ("Attach files", "Drop on the window"),
        ("Open a file", "Double-click"),
        ("Select several files", "Mod + Click"),
        ("Select a range of files", "Shift + Click"),
    ],
    mouse: true,
    note: None,
};

const MOUSE_IN_CLAUDE: Group = Group {
    title: "Mouse in Claude",
    rows: &[("Terminal menu", "Shift + Right-click"), ("Select text", "Shift + Drag")],
    mouse: true,
    note: Some("Claude handles the mouse itself. Hold Shift to use it in Arbiter instead."),
};

/// A column's width: two fit the main window at its narrowest (720). The gap between two,
/// and the room around them all.
const COL_W: f32 = 284.0;
const GAP: f32 = 44.0;
const PAD: f32 = 26.0;
/// The least the dialog leaves of the window on each side.
const MARGIN: f32 = 24.0;

/// The dialog's width with `n` columns.
fn width_of(n: usize) -> f32 {
    n as f32 * COL_W + (n - 1) as f32 * GAP + 2.0 * PAD
}

/// The groups by column, in three columns where a window `width` wide has room for them
/// and two otherwise, of about the same height each.
fn columns(width: f32) -> Vec<Vec<&'static Group>> {
    if width >= width_of(3) + 2.0 * MARGIN {
        vec![vec![&WORKSPACES, &PANES, &TOOLS], vec![&TERMINAL, &FILES, &CLAUDE], vec![&MOUSE, &MOUSE_IN_CLAUDE]]
    } else {
        vec![vec![&WORKSPACES, &PANES, &TOOLS, &FILES], vec![&TERMINAL, &CLAUDE, &MOUSE, &MOUSE_IN_CLAUDE]]
    }
}

/// `window` is the main window's size; `explorer` whether the file explorer is switched on.
pub fn view(window: iced::Size, explorer: bool) -> Element<'static, Message> {
    let cols = columns(window.width);
    let width = width_of(cols.len());
    let mut body = row![].spacing(GAP);
    for groups in cols {
        let mut col = column![].spacing(22).width(Length::Fill);
        for g in groups {
            let off = (g.title == FILES.title && !explorer).then_some("The explorer is off. Switch it on in Settings, General.");
            col = col.push(group_view(g, off.or(g.note)));
        }
        body = body.push(col);
    }
    let close = button(cmdi(mdi_path::CLOSE, 16.0, TXT_SECONDARY)).padding(4).on_press(Message::CloseShortcuts).style(
        |_t: &iced::Theme, s| button::Style {
            background: matches!(s, button::Status::Hovered)
                .then(|| iced::Background::Color(iced::Color::from_rgb8(0x36, 0x36, 0x36))),
            border: iced::Border { radius: 4.0.into(), ..Default::default() },
            ..Default::default()
        },
    );
    let title = text("Shortcuts").size(15).font(ui_semibold()).color(TXT_PRIMARY);
    // The scrolling part is last and as tall as it needs to be: in a low window it takes
    // all that is left, so anything under it would be cut off.
    let card = container(column![
        container(row![title, horizontal_space(), close].align_y(iced::Center)).padding(iced::Padding {
            top: 16.0,
            right: PAD - 8.0,
            bottom: 14.0,
            left: PAD,
        }),
        scrollable(container(body).padding(iced::Padding { top: 0.0, right: PAD, bottom: PAD, left: PAD }))
            .direction(scrollable::Direction::Vertical(thin_scrollbar()))
            .style(thin_scrollbar_style),
    ])
    .width(Length::Fill)
    .max_width(width)
    .style(|_t: &iced::Theme| container::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgb8(0x25, 0x25, 0x25))),
        border: iced::Border { color: iced::Color::from_rgb8(0x2c, 0x2c, 0x2c), width: 1.0, radius: 8.0.into() },
        ..Default::default()
    });
    // A click on the card is its own; one on the dim margin dismisses.
    let card = mouse_area(card).on_press(Message::Noop);
    mouse_area(container(card).center(Length::Fill).padding(MARGIN).style(|_t: &iced::Theme| container::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgba8(0x00, 0x00, 0x00, 0.5))),
        ..Default::default()
    }))
    .on_press(Message::CloseShortcuts)
    .into()
}

fn group_view(g: &Group, note: Option<&'static str>) -> Element<'static, Message> {
    let mut col = column![settings_section(g.title), Space::with_height(Length::Fixed(5.0))];
    for (action, input) in g.rows {
        col = col.push(
            row![
                text(*action).size(13).color(TXT_SECONDARY).width(Length::Fill),
                input_view(input, g.mouse)
            ]
            .spacing(8)
            .height(Length::Fixed(27.0))
            .align_y(iced::Center),
        );
    }
    if let Some(note) = note {
        col = col.push(
            container(text(note).size(12).color(TXT_MUTED)).padding(iced::Padding { top: 5.0, ..iced::Padding::ZERO }),
        );
    }
    col.into()
}

/// What to press: the modifiers in plain muted text, since they are the same on most rows,
/// and what tells the row from the others brighter, a key in a cap.
fn input_view(input: &'static str, mouse: bool) -> Element<'static, Message> {
    let mut r = row![].spacing(7).align_y(iced::Center);
    let mut parts = input.split(" + ").peekable();
    while let Some(part) = parts.next() {
        r = r.push(match part {
            "Mod" => modifier(if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" }),
            p if parts.peek().is_some() => modifier(p),
            p if mouse => text(p).size(12).color(iced::Color::from_rgb8(0xc9, 0xce, 0xd6)).into(),
            p => key_cap(p),
        });
    }
    r.into()
}

fn modifier(label: &'static str) -> Element<'static, Message> {
    text(label).size(12).color(iced::Color::from_rgb8(0x82, 0x8c, 0x9a)).into()
}

fn key_cap(label: &'static str) -> Element<'static, Message> {
    let mut cap = container(text(label).size(12).color(TXT_PRIMARY)).center_y(Length::Fixed(20.0)).padding([0, 7]);
    // Letters share one width, so they and the modifiers before them line up down a list.
    if label.chars().count() == 1 {
        cap = cap.padding(0).center_x(Length::Fixed(22.0));
    }
    // Opaque colours: iced blends in linear light, where a faint white comes out far brighter
    // than its alpha suggests.
    cap.style(|_t: &iced::Theme| container::Style {
        background: Some(iced::Background::Color(iced::Color::from_rgb8(0x36, 0x37, 0x3a))),
        border: iced::Border { radius: 4.0.into(), ..Default::default() },
        ..Default::default()
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::keyboard::{self, key, Key, Location, Modifiers};

    fn inputs() -> Vec<&'static str> {
        columns(0.0).concat().iter().flat_map(|g| g.rows.iter().map(|r| r.1)).collect()
    }

    fn press(key: Key, modifiers: Modifiers) -> Option<Message> {
        handle_key(iced::Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
            location: Location::Standard,
            modifiers,
            text: None,
        }))
    }

    /// Whether the app keeps this key for itself: not typed into the terminal, and not
    /// copy or paste, which are listed by their shorter chord.
    fn is_a_shortcut(m: &Option<Message>) -> bool {
        !matches!(m, None | Some(Message::Input(_) | Message::Copy(_) | Message::Paste))
    }

    #[test]
    fn every_ctrl_shift_key_is_listed_and_every_listed_one_works() {
        let listed = inputs();
        for c in 'A'..='Z' {
            let taken = is_a_shortcut(&press(Key::Character(c.to_string().into()), Modifiers::CTRL | Modifiers::SHIFT))
                // Taken from any window, before `handle_key` (see `subscription`).
                || c == 'H';
            let shown = listed.contains(&format!("Ctrl + Shift + {c}").as_str());
            assert_eq!(taken, shown, "Ctrl+Shift+{c}: taken by the app, shown in the dialog");
        }
    }

    #[test]
    fn the_named_keys_listed_do_what_they_say() {
        let named = |k: key::Named, m: Modifiers| press(Key::Named(k), m);
        let (ctrl, shift, alt) = (Modifiers::CTRL, Modifiers::SHIFT, Modifiers::ALT);
        assert!(matches!(named(key::Named::Tab, ctrl), Some(Message::NextWorkspace)));
        assert!(matches!(named(key::Named::Tab, ctrl | shift), Some(Message::PrevWorkspace)));
        assert!(matches!(named(key::Named::ArrowLeft, ctrl | shift), Some(Message::NavigatePane(_))));
        assert!(matches!(named(key::Named::ArrowLeft, alt | shift), Some(Message::ResizePane(_))));
        assert!(matches!(named(key::Named::Enter, shift), Some(Message::ShiftEnter)));
        assert!(matches!(press(Key::Character("7".into()), ctrl), Some(Message::SelectWorkspaceNum(7))));
        assert!(matches!(press(Key::Character("f".into()), ctrl), Some(Message::ToggleFind)));
    }

    #[test]
    fn the_columns_hold_every_group_once_and_fit_the_window() {
        // 720: the main window's `min_size`.
        for (width, n) in [(720.0, 2), (1000.0, 2), (1280.0, 3), (3840.0, 3)] {
            let cols = columns(width);
            assert_eq!(cols.len(), n, "at {width}");
            assert!(width_of(n) + 2.0 * MARGIN <= width);
            let mut titles: Vec<_> = cols.concat().iter().map(|g| g.title).collect();
            titles.sort_unstable();
            titles.dedup();
            assert_eq!(titles.len(), 8);
        }
    }
}
