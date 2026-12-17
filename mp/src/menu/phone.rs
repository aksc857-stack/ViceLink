// SPDX-License-Identifier: GPL-3.0-or-later
//! The menu's side of the phone apps (0.25.0, `crate::phone::apps`): what they show, and their
//! choices done the way the menu's own pages do them.

use super::{MenuSessionAction, MenuSideEffects, MpMenuController};
use crate::phone::apps::{Peer, Req, Snapshot};
use vicelink_mp_ui::UiAction;

impl MpMenuController {
    /// What the phone apps show now.
    pub fn phone_snapshot(&self) -> Snapshot {
        let me = self.session.local_player_id;
        let players: Vec<Peer> = self
            .session
            .roster
            .iter()
            .filter(|p| p.id != me)
            .map(|p| Peer { id: p.id, name: p.name.clone(), friend: crate::friends::is_friend_player(p.id) })
            .collect();
        let here: Vec<u64> = players.iter().filter_map(|p| crate::friends::player_id_of(p.id)).collect();
        let friends_away = self.config.friends.iter().filter(|f| f.id.is_none_or(|id| !here.contains(&id))).map(|f| f.name.clone()).collect();
        Snapshot {
            connected: self.session.is_connected(),
            server: if self.session.server_name.is_empty() { "Vice Link".into() } else { self.session.server_name.clone() },
            ping_ms: self.session.rtt_ms,
            version: env!("CARGO_PKG_VERSION").into(),
            players,
            friends_away,
            balance: crate::economy::balance(),
            cars: crate::free_tools::saved_cars().into_iter().map(|c| c.name).collect(),
            tools: crate::free_tools::allowed(),
            call: crate::calls::current(),
            ringing: crate::calls::ringing(),
        }
    }

    /// Does what a phone app's choice asks.
    pub fn phone_request(&mut self, req: Req) -> MenuSideEffects {
        let mut fx = MenuSideEffects::default();
        let now = std::time::Instant::now();
        let refused = |why: &str| crate::toasts::push(crate::toasts::ToastKind::Warn, why, now);
        match req {
            Req::Player(id, action) => {
                if self.can_open_player(id) {
                    self.selected_player_id = Some(id);
                    self.apply_action(UiAction::Triggered(action.to_owned()), &mut fx);
                }
            }
            Req::Send(line) => fx.session_action = Some(MenuSessionAction::SendChat(line)),
            Req::Compose(text) => {
                if self.open_chat() {
                    self.ui.with_menu_mut(|m| {
                        if let Some(page) = m.page_mut("chat")
                            && let Some(item) = page.items.iter_mut().find(|i| i.id == "chat_input")
                            && let vicelink_mp_ui::MenuItemKind::TextInput(field) = &mut item.kind
                        {
                            text.chars().for_each(|c| {
                                field.insert_char(c);
                            });
                        }
                    });
                }
            }
            Req::Leave => fx.session_action = Some(MenuSessionAction::Leave),
            Req::Page(page) => {
                if !self.ui.menu.is_open() {
                    self.ui.with_menu_mut(|m| {
                        if m.page(page).is_some() {
                            m.page_stack = vec!["root".to_owned()];
                            if m.push_page(page) {
                                m.open_menu();
                            } else {
                                m.page_stack = vec!["root".to_owned()];
                            }
                        }
                    });
                    self.refresh_hud();
                }
            }
            Req::SpawnCar(i) => {
                if !crate::free_tools::push_car(crate::free_tools::CarReq::SpawnSaved(i)) {
                    refused(crate::free_tools::blocked().unwrap_or("Can't spawn it now"));
                }
            }
            Req::RepairCar => {
                if !crate::free_tools::push_car(crate::free_tools::CarReq::Repair) {
                    refused(crate::free_tools::blocked().unwrap_or("Can't repair now"));
                }
            }
        }
        fx
    }
}
