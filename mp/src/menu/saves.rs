// SPDX-License-Identifier: GPL-3.0-or-later
//! Story Saves and Sessions pages (0.20.0, from Me; Story Saves also from Co-op Story).

use super::*;
use crate::history::Entry;
use crate::story_saves::{Save, ago};
use vicelink_mp_ui::icons::ui;

fn section(id: &str, icon: u8, title: &str) -> MenuItem {
    MenuItem::label(format!("sec_{id}"), format!("{}{title}", ic(icon)), "")
}

/// The Story Saves page: `saves` `None` when the game's folder was not found.
pub(super) fn saves_items(saves: Option<&[Save]>, backups: &[(String, Save)], now: u64) -> Vec<MenuItem> {
    let mut items = vec![section("story_saves", ui::FLAG, "Your Story Saves")];
    match saves {
        None => items.push(MenuItem::label("saves_none", "Story saves not found", "Only LarpCity's data folder is read")),
        Some([]) => items.push(MenuItem::label("saves_none", "No story saves yet", "")),
        Some(list) => items.extend(list.iter().map(|s| {
            // List rows draw no detail: slot and age go in the label.
            MenuItem::action(format!("save_bk_{}", s.container), format!("{}  \u{b7}  {}, {}", s.mission, s.slot(), ago(now, s.saved_at)))
        })),
    }
    items.push(section("save_backups", ui::SHIELD, "Backups (mods\\ViceLink\\save-backups)"));
    if backups.is_empty() {
        items.push(MenuItem::label("save_backups_none", "No backups yet", ""));
    }
    items.extend(backups.iter().enumerate().map(|(i, (folder, s))| MenuItem::label(format!("save_backup_{i}"), s.mission.clone(), format!("{}, {folder}", s.slot()))));
    items.push(section("save_restore", ui::HELP, "Putting One Back"));
    items.push(MenuItem::label("save_restore_how", "Close the game first", "Then copy the backup's folders into the game's saves folder"));
    items.push(MenuItem::label("save_restore_why", "Not from here", "The game writes its saves while it runs and would undo it"));
    items
}

/// The Sessions page.
pub(super) fn sessions_items(list: &[Entry], now: u64) -> Vec<MenuItem> {
    if list.is_empty() {
        return vec![MenuItem::label("sessions_none", "No sessions yet", "Join a server and it shows here")];
    }
    list.iter()
        .enumerate()
        .map(|(i, e)| {
            let met = match e.met {
                0 => "nobody else".to_owned(),
                1 => "1 player".to_owned(),
                n => format!("{n} players"),
            };
            MenuItem::label(format!("session_{i}"), e.server.clone(), format!("{}, {}, {met}", ago(now, e.start), crate::history::duration(e.secs)))
        })
        .collect()
}

pub(super) fn saves_pages() -> Vec<MenuPage> {
    vec![
        MenuPage { enter_hint: Some("Back up".into()), ..MenuPage::new("saves", "Story Saves", saves_items(None, &[], 0)).with_wide(true).with_max_visible_rows(14) },
        MenuPage::new("sessions", "Sessions", sessions_items(&[], 0)).with_wide(true).with_max_visible_rows(14),
    ]
}

impl MpMenuController {
    pub(super) fn sync_saves_page(&mut self) {
        let (saves, backups) = crate::story_saves::current();
        let items = saves_items(saves.as_deref(), &backups, crate::story_saves::unix_now());
        self.ui.with_menu_mut(|m| tools::replace_items(m, "saves", items));
    }

    pub(super) fn sync_sessions_page(&mut self) {
        let items = sessions_items(&crate::history::list(), crate::story_saves::unix_now());
        self.ui.with_menu_mut(|m| tools::replace_items(m, "sessions", items));
    }

    /// Story Saves actions; `true` when `action` was one of them.
    pub(super) fn saves_action(&mut self, action: &UiAction) -> bool {
        let UiAction::Triggered(id) = action else { return false };
        let Some(container) = id.strip_prefix("save_bk_") else { return false };
        let (kind, text) = match crate::story_saves::back_up(container) {
            Ok(folder) => (crate::toasts::ToastKind::Info, format!("Backed up to save-backups\\{folder}")),
            Err(why) => (crate::toasts::ToastKind::Warn, format!("Not backed up: {why}")),
        };
        crate::toasts::push(kind, text, std::time::Instant::now());
        self.sync_saves_page();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(container: &str, name: &str, mission: &str, autosave: bool, at: u64) -> Save {
        Save { container: container.into(), name: name.into(), mission: mission.into(), autosave, saved_at: at, version: 2, dir: Default::default() }
    }

    #[test]
    fn saves_page_rows() {
        let none = saves_items(None, &[], 0);
        assert_eq!(none[1].id, "saves_none");
        let list = [save("SARC0015~a", "SARC0015", "Dubious Provenance", true, 9_400), save("SARC0003~b", "SARC0003", "Slam Dunk", false, 10_000 - 7200)];
        let items = saves_items(Some(&list), &[("20261214-221648-SARC0003".into(), list[1].clone())], 10_000);
        assert_eq!(items[1].id, "save_bk_SARC0015~a");
        assert_eq!(items[2].label, "Slam Dunk  \u{b7}  Slot 4, 2 h ago");
        assert!(items.iter().any(|i| i.id == "save_backup_0" && i.label == "Slam Dunk"));
        assert!(items.iter().all(|i| !i.id.starts_with("save_restore_") || !i.is_selectable()), "nothing restores from the game");
    }

    #[test]
    fn sessions_page_rows() {
        assert_eq!(sessions_items(&[], 0)[0].id, "sessions_none");
        let rows = sessions_items(&[Entry { start: 1000, secs: 4800, met: 3, server: "Kai's Story".into() }], 1000 + 3 * 86_400);
        assert_eq!(rows[0].label, "Kai's Story");
        assert_eq!(rows[0].kind, MenuItemKind::Label { value: "3 days ago, 1 h 20 min, 3 players".into() });
    }
}
