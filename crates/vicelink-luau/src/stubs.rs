//! SixM functions Vice Link doesn't have yet. Each still exists, so a script that checks
//! `if x then` or handles a `false` goes on; it answers as SixM does where a game or server
//! can't do it, and the resource's host is told which ones a resource used (logged once).

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use mlua::{MultiValue, Value};

use crate::Vm;

/// What a missing function answers.
#[derive(Clone, Copy, Debug)]
pub enum Ret {
    /// Nothing (a void function, or "not known").
    Nil,
    False,
    /// `false` and why.
    FalseWhy,
    /// `nil, "unavailable"` (SixM's reserved world functions).
    Unavailable,
    /// An empty table (a list of events, ids, ...).
    Empty,
    /// An empty string.
    Text,
}

/// The names a resource used that are stubs, for its host to log.
pub type Used = Rc<RefCell<BTreeSet<String>>>;

/// Puts each `(table, name, answer)` in `vm` (a global when `table` is empty), unless the host
/// already gave it a real one.
pub fn install(vm: &Vm, list: &[(&str, &str, Ret)], used: &Used) -> Result<(), String> {
    for &(table, name, ret) in list {
        let exists = if table.is_empty() {
            vm.has_global(name)
        } else {
            vm.api(table).raw_get::<Value>(name).is_ok_and(|v| !v.is_nil())
        };
        if exists {
            continue;
        }
        let full = if table.is_empty() { name.to_owned() } else { format!("{table}.{name}") };
        let used = used.clone();
        vm.function(table, name, move |lua, _: MultiValue| {
            used.borrow_mut().insert(full.clone());
            let mut out = MultiValue::new();
            match ret {
                Ret::Nil => {}
                Ret::False => out.push_back(Value::Boolean(false)),
                Ret::FalseWhy => {
                    out.push_back(Value::Boolean(false));
                    out.push_back(Value::String(lua.create_string("not supported on Vice Link yet")?));
                }
                Ret::Unavailable => {
                    out.push_back(Value::Nil);
                    out.push_back(Value::String(lua.create_string("unavailable")?));
                }
                Ret::Empty => out.push_back(Value::Table(lua.create_table()?)),
                Ret::Text => out.push_back(Value::String(lua.create_string("")?)),
            }
            Ok(out)
        })?;
    }
    Ok(())
}

use Ret::*;

/// The game side's missing functions (docs/modding/reference.md, "Client").
pub const CLIENT: &[(&str, &str, Ret)] = &[
    ("", "execute", Nil),
    ("", "weapon_step", Nil),
    ("skin", "set", Nil),
    ("skin", "reset", Nil),
    ("skin", "current", Nil),
    ("anim", "play", False),
    ("anim", "stop", False),
    ("anim", "playing", False),
    ("teleport", "sky_optional", Nil),
    ("teleport", "player", Nil),
    ("", "car_tool", Nil),
    ("car", "repair", FalseWhy),
    ("car", "flip", FalseWhy),
    ("car", "health", Nil),
    ("", "god", Nil),
    ("", "god_state", Nil),
    ("", "IsTitleOverlayOpen", False),
    ("ui", "page", False),
    ("ui", "show", False),
    ("ui", "hide", Nil),
    ("ui", "game_notice", False),
    ("map", "marks", False),
    ("health", "set", False),
    ("health", "revive", False),
    ("health", "hold", False),
    ("phone", "available", False),
    ("phone", "app_add", Nil),
    ("phone", "app_remove", False),
    ("phone", "picture", Nil),
    ("phone", "app_icon", Nil),
    ("phone", "screen_texts", Nil),
    ("phone", "screen_rows", Nil),
    ("phone", "screen_list", Nil),
    ("phone", "screen_gallery", Nil),
    ("phone", "screen_picture", Nil),
    ("phone", "capture", False),
    ("phone", "hide", False),
    ("phone", "take", False),
    ("phone", "events", Empty),
    ("text", "set", False),
    ("text", "clear", False),
    ("text", "get", Nil),
    ("text", "label", Nil),
    ("text", "hash", Nil),
    ("input", "capture", Nil),
    ("input", "text", Nil),
    ("input", "typed", Text),
    ("input", "has_key", False),
    ("input", "pressed", False),
    ("input", "down", False),
    ("input", "pad_pressed", False),
    ("input", "action_pressed", False),
    ("input", "action_pad_pressed", False),
    ("input", "action_key", Nil),
    ("input", "action_types_nothing", False),
    ("input", "overlay_busy", False),
    ("input", "hide_pad", Nil),
    ("voice", "wideband", Nil),
    ("voice", "settings", Nil),
    ("voice", "talking", False),
    ("voice", "mutes", Nil),
    ("voice", "mute", False),
    ("chat", "show_ids", False),
    ("chat", "set_tags", Nil),
    ("playerblips", "enable", False),
    ("race", "marks", False),
    ("race", "seat", False),
    ("race", "organizers", False),
    ("race", "menu", False),
    ("race", "menu_highlight", False),
    ("race", "menu_ok", False),
    ("race", "focused", Nil),
    ("race", "prompt", False),
    ("race", "organizer_prompt", False),
    ("race", "organizer_states", Empty),
    ("race", "organizer_pressed", Nil),
    ("race", "prompt_pressed", False),
    ("race", "menu_pressed", Nil),
    ("race", "hold", False),
    ("race", "respawn", False),
    ("race", "resets", Nil),
    ("race", "hud", False),
    ("race", "lobby", False),
    ("race", "ghost_only", False),
    ("race", "ghost", False),
    ("race", "world", False),
    ("", "IsNuiReady", False),
    ("", "IsNuiFocused", False),
    ("", "SendNUIMessage", FalseWhy),
    ("", "SetNuiVisible", False),
    ("", "SetNuiRect", False),
    ("", "SetNuiPersistent", False),
    ("", "SetNuiFocus", FalseWhy),
    ("", "SetNuiFocusKeepInput", FalseWhy),
    ("", "RegisterNUICallback", Nil),
];

/// The server side's missing functions (docs/modding/reference.md, "Server" and "Logical areas").
pub const SERVER: &[(&str, &str, Ret)] = &[
    ("", "moderate", Text),
    ("", "step_move_group", False),
    ("", "move_refused", Nil),
    ("", "give_weapon", Nil),
    ("", "spawn_car", Nil),
    ("", "remove_held_car", False),
    ("", "remove_object", False),
    ("", "set_zone", False),
    ("", "set_zone_ambient", Nil),
    ("world", "set_time", FalseWhy),
    ("world", "set_minute_ms", FalseWhy),
    ("world", "set_traffic", FalseWhy),
    ("world", "set_people", FalseWhy),
    ("world", "set_weather", FalseWhy),
    ("world", "area", Unavailable),
    ("world", "inside", False),
    ("world", "inspect", Unavailable),
    ("world", "move", False),
    ("world", "remove", False),
    ("world", "supports", False),
    ("world", "marker", Unavailable),
    ("world", "route", Unavailable),
    ("world", "place", Unavailable),
    ("voice", "set_mode", Nil),
    ("voice", "join", False),
    ("voice", "leave", False),
    ("chat", "admin_tag", Nil),
];
