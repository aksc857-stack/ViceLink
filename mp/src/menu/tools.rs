//! Tools pages (0.19.0): waypoint teleport, weapons, cars, saved cars and tuning.
//! Shown only while connected to a server that allows the free tools.

use super::*;
use crate::free_tools::{self as ft, CarReq, WeaponReq};

pub(super) fn tools_pages() -> Vec<MenuPage> {
    use vicelink_mp_ui::icons::ui;
    let tools = MenuPage::new(
        "tools",
        "Tools",
        sectioned(
            vec![
                MenuItem::action("tools_waypoint", "Teleport to Waypoint").with_detail("Through the sky, lands on the ground"),
                MenuItem::submenu("places", "Teleport Locations", "places").with_detail("Hidden worlds outside the map"),
                MenuItem::submenu("weapons", "Weapon List", "weapons").with_detail("Pick any weapon"),
                MenuItem::action("tools_weap_all", "Give Weapon Set").with_detail("One gun of each kind and four throwables"),
                MenuItem::action("tools_loadout_save", "Save My Loadout").with_detail("The weapons you carry now, kept with your account"),
                MenuItem::action("tools_loadout_load", "Load Saved Loadout"),
                MenuItem::action("tools_weap_remove", "Remove All Weapons"),
                MenuItem::submenu("cars", "Spawn a Car", "cars").with_detail(format!("{} cars, boats and aircraft", crate::cars_table::CARS.len())),
                MenuItem::submenu("saved_cars", "My Saved Cars", "saved_cars")
                    .with_detail(if crate::phone::apps::live() { "Also in your phone: My Cars" } else { "With every part, kept with your account" }),
                MenuItem::action("tools_car_save", "Save This Car").with_detail("Model, paint and every part"),
                MenuItem::action("tools_car_repair", "Repair This Car"),
                MenuItem::action("tools_car_delete", "Delete This Car").with_detail("The spawned car you sit in, or your last one within 50 m"),
                MenuItem::action("tools_tune", "Tune This Car").with_detail("Paint, wheels, parts"),
            ],
            &[
                (ui::LOCATION, "Travel", &[("tools_waypoint", ui::LOCATION), ("places", ui::FLAG)]),
                (
                    ui::HEALTH,
                    "Weapons",
                    &[("weapons", ui::HEALTH), ("tools_weap_all", ui::STAR), ("tools_loadout_save", ui::CHECK), ("tools_loadout_load", ui::ARROW), ("tools_weap_remove", ui::CROSS)],
                ),
                (
                    ui::RACING,
                    "Cars",
                    &[("cars", ui::RACING), ("saved_cars", ui::STAR), ("tools_car_save", ui::CHECK), ("tools_car_repair", ui::SETTINGS), ("tools_car_delete", ui::CROSS), ("tools_tune", ui::FLAG)],
                ),
            ],
        ),
    )
    .with_wide(true)
    .with_max_visible_rows(14);
    let empty = |id: &str, title: &str| MenuPage::new(id, title, vec![MenuItem::label(format!("{id}_none"), "", "")]).with_wide(true).with_max_visible_rows(14);
    let places = MenuPage::new(
        "places",
        "Teleport Locations",
        ft::PLACES.iter().enumerate().map(|(i, (name, detail, _))| MenuItem::action(format!("place_{i}"), *name).with_detail(*detail)).collect(),
    )
    .with_wide(true);
    vec![tools, places, empty("weapons", "Weapons"), empty("cars", "Spawn a Car"), empty("saved_cars", "My Saved Cars"), empty("tune", "Tune This Car")]
}

/// The Tune page: the factory looks, then one row per slot (Stock, then its parts), named slots
/// first and the slots the game gives no name under their own heading.
pub(super) fn tune_items(t: &ft::Tune) -> Vec<MenuItem> {
    let mut items = vec![MenuItem::action("tune_read", "Read This Car Again").with_detail("After a change, or in another car")];
    if t.slots.is_empty() && t.presets.len() < 2 {
        items.push(MenuItem::label("tune_none", "No parts read yet", "Sit at the wheel, then Read"));
        return items;
    }
    if t.presets.len() > 1 {
        let n = t.presets.len();
        let looks = (1..=n).map(|k| format!("Look {k} of {n}")).collect();
        items.push(MenuItem::choice("tune_preset", "Factory Look", looks, t.preset.unwrap_or(0)).with_detail("The maker's paint and parts sets for this car"));
    }
    let mut heading = false;
    for s in &t.slots {
        if ft::slot_known_name(s.slot).is_none() && !heading {
            heading = true;
            items.push(MenuItem::label("tune_more", "More Parts", "The game gives these no name"));
        }
        let n = s.items.len();
        let mut labels = vec!["Stock".to_owned()];
        labels.extend((1..=n).map(|k| format!("Option {k} of {n}")));
        items.push(MenuItem::choice(format!("tune_{:08x}", s.slot), ft::slot_name(s.slot), labels, s.current.map_or(0, |i| i + 1)));
    }
    items
}

pub(super) fn replace_items(m: &mut vicelink_mp_ui::Menu, id: &str, items: Vec<MenuItem>) {
    if let Some(page) = m.page_mut(id) {
        let sel = page.selected;
        page.items = items;
        page.selected = sel.min(page.items.len().saturating_sub(1));
        if !page.items.get(page.selected).is_some_and(MenuItem::is_selectable) {
            page.select_first_selectable();
        }
        page.sync_scroll();
    }
}

impl MpMenuController {
    /// Rebuilds the weapon, car, saved-car and tune pages.
    pub(super) fn sync_tools_pages(&mut self) {
        self.sync_home_pages();
        let (class, class_name) = crate::weapons::MENU_CLASSES.get(self.weap_class).copied().unwrap_or(crate::weapons::MENU_CLASSES[0]);
        let mut weapons = vec![MenuItem::choice("weap_class", "Group", crate::weapons::MENU_CLASSES.iter().map(|c| c.1.to_owned()).collect(), self.weap_class)];
        if class == crate::weapons::WeaponClass::Melee {
            weapons.push(MenuItem::label("weap_class_one", "You carry one melee weapon", "Pick it below"));
        } else {
            weapons.push(MenuItem::action("weap_class_all", format!("Give All {class_name}")));
        }
        weapons.extend(crate::weapons::of_class(class).into_iter().map(|h| MenuItem::action(format!("weap_{h:08x}"), crate::weapons::display_name(h))));

        let mut cars = vec![MenuItem::choice("car_cat", "Type", crate::cars_table::CATEGORIES.iter().map(|c| (*c).to_owned()).collect(), self.car_cat)];
        cars.extend(
            crate::cars_table::CARS
                .iter()
                .enumerate()
                .filter(|(_, c)| usize::from(c.2) == self.car_cat)
                .map(|(i, c)| MenuItem::action(format!("car_{i}"), c.1)),
        );

        let saved_list = ft::saved_cars();
        let mut saved = Vec::new();
        if saved_list.is_empty() {
            saved.push(MenuItem::label("saved_cars_none", "Nothing saved yet", "Sit in a car, then Tools > Save This Car"));
        }
        for (i, c) in saved_list.iter().enumerate() {
            saved.push(MenuItem::action(format!("saved_{i}"), c.name.clone()).with_detail(format!("{} parts", c.parts.len())));
        }
        if !saved_list.is_empty() {
            saved.push(MenuItem::label("sec_delete", "Delete", ""));
            for (i, c) in saved_list.iter().enumerate() {
                saved.push(MenuItem::action(format!("saved_del_{i}"), format!("Delete {}", c.name)));
            }
        }

        let tune = tune_items(&ft::tune());

        self.ui.with_menu_mut(|m| {
            replace_items(m, "weapons", weapons);
            replace_items(m, "cars", cars);
            replace_items(m, "saved_cars", saved);
            replace_items(m, "tune", tune);
        });
    }

    /// Tools actions; `true` when `action` was one of them.
    pub(super) fn tools_action(&mut self, action: &UiAction) -> bool {
        let refused = |ok: bool| {
            if !ok {
                let why = ft::blocked().unwrap_or("This server does not allow the tools");
                crate::toasts::push(crate::toasts::ToastKind::Warn, why, std::time::Instant::now());
            }
        };
        match action {
            UiAction::ChoiceChanged { id, index, .. } if id == "weap_class" => {
                self.weap_class = *index;
                self.sync_tools_pages();
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "car_cat" => {
                self.car_cat = *index;
                self.sync_tools_pages();
            }
            UiAction::ChoiceChanged { id, index, .. } if id == "tune_preset" => {
                if let Some(&p) = ft::tune().presets.get(*index) {
                    refused(ft::push_car(CarReq::Preset(p)));
                }
            }
            UiAction::ChoiceChanged { id, index, .. } if id.starts_with("tune_") => {
                let Ok(slot) = u32::from_str_radix(&id["tune_".len()..], 16) else { return true };
                // Row 0 is Stock (item 0), then the parts.
                let item = match index.checked_sub(1) {
                    None => Some(0),
                    Some(i) => ft::tune().slots.iter().find(|s| s.slot == slot).and_then(|s| s.items.get(i).copied()),
                };
                if let Some(item) = item {
                    refused(ft::push_car(CarReq::Tune { slot, item }));
                }
            }
            UiAction::Triggered(id) => {
                let id = id.as_str();
                let num = |p: &str| id.strip_prefix(p).and_then(|n| n.parse::<usize>().ok());
                if let Some(h) = id.strip_prefix("weap_").and_then(|h| u32::from_str_radix(h, 16).ok()) {
                    refused(ft::push_weapon(WeaponReq::Give(h, "Weapon List")));
                } else if let Some(i) = num("car_") {
                    if let Some(c) = crate::cars_table::CARS.get(i) {
                        refused(ft::push_car(CarReq::Spawn(c.0)));
                    }
                } else if let Some(i) = num("place_") {
                    refused(ft::request_place(i));
                } else if let Some(i) = num("saved_del_") {
                    ft::delete_car(i);
                } else if let Some(i) = num("saved_") {
                    refused(ft::push_car(CarReq::SpawnSaved(i)));
                } else {
                    match id {
                        "tools_waypoint" => refused(ft::request_waypoint()),
                        "weap_class_all" => refused(ft::push_weapon(WeaponReq::Class(self.weap_class))),
                        "tools_weap_all" => refused(ft::push_weapon(WeaponReq::All)),
                        "tools_loadout_save" => refused(ft::push_weapon(WeaponReq::SaveLoadout)),
                        "tools_loadout_load" => refused(ft::push_weapon(WeaponReq::LoadLoadout)),
                        "tools_weap_remove" => refused(ft::push_weapon(WeaponReq::RemoveAll)),
                        "tools_car_save" => refused(ft::push_car(CarReq::SaveCurrent)),
                        "tools_car_repair" => refused(ft::push_car(CarReq::Repair)),
                        "tools_car_delete" => refused(ft::push_car(CarReq::Delete)),
                        "tools_tune" | "tune_read" => {
                            refused(ft::push_car(CarReq::ReadTune));
                            if id == "tools_tune" {
                                self.ui.with_menu_mut(|m| {
                                    m.push_page("tune");
                                });
                            }
                        }
                        _ => return false,
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
