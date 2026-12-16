//! The join gate page (0.20.0, `crate::gate`): a server's rules with "I agree", or its account
//! form. Opens by itself while the server holds us and comes back if closed; "Leave Server"
//! is always there. The server checks everything; this only shows and sends.

use super::*;
use crate::gate::View;

/// Display width of one rules row, in characters.
const ROW_CHARS: usize = 64;

pub(super) fn gate_pages() -> Vec<MenuPage> {
    vec![MenuPage::new("gate", "Server Rules", vec![MenuItem::label("gate_none", "", "")]).with_wide(true).with_max_visible_rows(14)]
}

/// `line` cut into rows of at most [`ROW_CHARS`] characters, at spaces where it can.
pub(super) fn wrap(line: &str) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    for word in line.split(' ') {
        let fits = row.chars().count() + usize::from(!row.is_empty()) + word.chars().count() <= ROW_CHARS;
        if !fits && !row.is_empty() {
            rows.push(std::mem::take(&mut row));
        }
        let mut w: Vec<char> = word.chars().collect();
        while w.len() > ROW_CHARS {
            rows.push(w.drain(..ROW_CHARS).collect());
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.extend(w);
    }
    rows.push(row);
    rows
}

impl MpMenuController {
    /// Rebuilds the gate page from [`crate::gate::view`] and opens it (or leaves it when done).
    pub(super) fn sync_gate_page(&mut self) {
        let view = crate::gate::view();
        let (title, items): (&str, Vec<MenuItem>) = match &view {
            View::None => ("Server Rules", vec![MenuItem::label("gate_none", "", "")]),
            View::Rules { lines, .. } => {
                // Every row can be selected, so arrows scroll through all of them to "I agree".
                let mut items: Vec<MenuItem> =
                    lines.iter().flat_map(|l| wrap(l)).enumerate().map(|(i, r)| MenuItem::action(format!("gate_line_{i}"), r)).collect();
                items.push(MenuItem::action("gate_agree", "I Agree").with_detail("You play by these rules on this server"));
                items.push(MenuItem::action("gate_leave", "Leave Server"));
                ("Server Rules", items)
            }
            View::Content { lines } => {
                let mut items: Vec<MenuItem> =
                    lines.iter().flat_map(|l| wrap(l)).enumerate().map(|(i, r)| MenuItem::action(format!("gate_line_{i}"), r)).collect();
                items.push(MenuItem::action("gate_allow", "Allow and Join").with_detail("Downloads what it needs; asked again only if it wants more"));
                items.push(MenuItem::action("gate_leave", "Leave Server"));
                ("Server Content", items)
            }
            View::Account { note } => (
                "Server Account",
                vec![
                    MenuItem::label("gate_note", "", note.clone()),
                    MenuItem::label("gate_warn", "", "Only for this server: never reuse a password from anywhere else"),
                    MenuItem::text_input("gate_name", "Account Name", TextInputField::new("3 to 24 letters, numbers, _ or -", 24)),
                    MenuItem::text_input("gate_pw", "Password", TextInputField::new("12+ characters: capitals, small letters, numbers, symbols", 128).masked()),
                    MenuItem::action("gate_login", "Sign In"),
                    MenuItem::action("gate_register", "Make Account").with_detail("New here: makes this name yours on this server"),
                    MenuItem::action("gate_leave", "Leave Server"),
                ],
            ),
        };
        let open = view != View::None;
        // Keep a typed name when the form comes back with a note (a wrong password).
        let name = self.read_text_field("gate", "gate_name").unwrap_or_default();
        self.ui.with_menu_mut(|m| {
            if let Some(page) = m.page_mut("gate") {
                page.title = title.to_owned();
                page.items = items;
                page.selected = 0;
                page.select_first_selectable();
                page.sync_scroll();
            }
            if open {
                m.page_stack = vec!["root".to_owned(), "gate".to_owned()];
                m.open_menu();
            } else if m.current_page_id() == "gate" {
                m.page_stack = vec!["root".to_owned()];
                m.close_menu();
            }
        });
        if matches!(view, View::Account { .. }) && !name.is_empty() {
            self.set_text_field("gate", "gate_name", &name);
        }
    }

    /// Gate page actions (and keeping the page up while the server holds us); `true` when
    /// `action` was one of them.
    pub(super) fn gate_action(&mut self, action: &UiAction, fx: &mut MenuSideEffects) -> bool {
        let held = crate::gate::view() != View::None;
        match action {
            // Closed or backed out while held: the page comes back (Leave Server is on it).
            UiAction::Closed | UiAction::PageChanged(_) if held && (!self.ui.menu.is_open() || self.ui.menu.current_page_id() != "gate") => {
                self.sync_gate_page();
                fx.menu_closed = false;
                true
            }
            UiAction::Triggered(id) if id.starts_with("gate_line_") => true,
            UiAction::Triggered(id) if id == "gate_allow" => {
                crate::content::answer(true);
                true
            }
            UiAction::Triggered(id) if id == "gate_agree" => {
                crate::gate::agree();
                true
            }
            UiAction::Triggered(id) if id == "gate_leave" => {
                crate::content::answer(false);
                fx.session_action = Some(MenuSessionAction::Leave);
                true
            }
            UiAction::Triggered(id) if id == "gate_login" || id == "gate_register" => {
                let name = self.read_text_field("gate", "gate_name").unwrap_or_default();
                let pw = self.read_text_field("gate", "gate_pw").unwrap_or_default();
                match crate::gate::sign_in(id == "gate_register", &name, &pw) {
                    Ok(()) => {
                        self.set_text_field("gate", "gate_pw", "");
                        self.set_label_value("gate", "gate_note", "Checking...");
                    }
                    Err(e) => self.set_label_value("gate", "gate_note", e),
                }
                true
            }
            // Typed values stay in the fields until a button sends them.
            UiAction::TextSubmitted { id, .. } if id == "gate_name" || id == "gate_pw" => true,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::wrap;

    #[test]
    fn rules_rows_wrap_at_spaces_and_split_long_words() {
        assert_eq!(wrap("1. Be nice"), vec!["1. Be nice".to_owned()]);
        assert_eq!(wrap(""), vec![String::new()]);
        let rows = wrap(&format!("{} {}", "a".repeat(60), "bb cc"));
        assert_eq!(rows, vec![format!("{} bb", "a".repeat(60)), "cc".to_owned()], "64 characters at most, cut at a space");
        let rows = wrap(&"z".repeat(130));
        assert_eq!(rows.iter().map(|r| r.chars().count()).collect::<Vec<_>>(), vec![64, 64, 2]);
        assert!(wrap("٢. احترم الجميع ولا تغش أبداً").iter().all(|r| r.chars().count() <= 64));
    }
}
