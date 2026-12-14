//! Every part a car can take, per slot, read from the game's kit data with memory reads only.
//!
//! The natives `_GET_MOD_SLOTS_FOR_VEHICLE` / `_GET_MOD_ITEMS_IN_SLOT_ON_VEHICLE` build script
//! arrays through the running script's allocator and closed the game when called from here
//! (0.20.0). Their C++ worker (`0x3817190`, 1.0.2.1) only reads data, so this module walks the
//! same data the same way, without calling anything:
//!
//! 1. the car's mod component (`get_veh_mod_comp`) holds the kit key at `+0x2E0`;
//! 2. the kit is looked up in a table (pointer at `0xA922F20`); items in another (pointer at
//!    `0xAB83EB8`). A table has `count` u32 at `+0x14`, u32 offsets at `[+0x18]` into one entry
//!    base (pointer at `0xAB83EC0`), sorted by the entry's key at `+0x20` when byte `+0x20` is 1
//!    and byte `+0x21` is not 1 (binary search), otherwise searched in order;
//! 3. a kit (byte `+0x19` == 1) has three lists (count/pointer): groups at `+0x4C`/`+0x50` (each with a slot
//!    list at `[g+0x10]+0x10` and sub-groups at `g+0x28` on the group itself, not its definition:
//!    `0x38172e9 mov rcx, r14(g); call 0x9672d0` = `rcx+0x28`), groups at `+0x5C`/`+0x60`,
//!    and single items at `+0x6C`/`+0x70`. A group gives its item keys (`[g+0x10]+0x20`) when its
//!    slot list has the slot; an item counts when it is enabled (`+0x19` == 1) and its definition
//!    (`[item+0x10]`) has the slot at `+0x0C`. Item keys are the same hashes a fitted part has
//!    (`OFF_VEH_MOD_ITEM_HASH` 0x20).
//!
//! A list is `{ u32 cap, u32 count, ptr }` read as count at `+4` and pointer at `+8`.

use std::collections::BTreeMap;

/// Kit table pointer, item table pointer and the entries' base, as rvas (1.0.2.1).
pub const RVA_KIT_TABLE: u64 = 0x0A92_2F20;
pub const RVA_ITEM_TABLE: u64 = 0x0AB8_3EB8;
pub const RVA_ENTRY_BASE: u64 = 0x0AB8_3EC0;
const OFF_KIT_KEY: u64 = 0x2E0;

/// Bounds: no list read can run away on bad memory.
const MAX_TABLE: u32 = 200_000;
const MAX_LIST: u32 = 4096;
const MAX_ITEMS_PER_SLOT: usize = 400;
const MAX_SLOTS: usize = 64;

/// Memory as the walk sees it (the game's, or a fake one in tests).
pub trait KitMem {
    fn u8_at(&self, addr: u64) -> Option<u8>;
    fn u32_at(&self, addr: u64) -> Option<u32>;
    fn u64_at(&self, addr: u64) -> Option<u64>;
}

/// The game's memory, read with the guarded reader.
pub struct GameMem;

impl KitMem for GameMem {
    fn u8_at(&self, addr: u64) -> Option<u8> {
        readable(addr).then(|| crate::mem::veh_read::<u8>(addr as usize)).flatten()
    }
    fn u32_at(&self, addr: u64) -> Option<u32> {
        readable(addr).then(|| crate::mem::veh_read::<u32>(addr as usize)).flatten()
    }
    fn u64_at(&self, addr: u64) -> Option<u64> {
        readable(addr).then(|| crate::mem::veh_read::<u64>(addr as usize)).flatten()
    }
}

fn readable(addr: u64) -> bool {
    (addr as usize) >= crate::mem::USER_MIN_ADDR
}

/// Where the tables are (absolute addresses of the three pointers).
#[derive(Clone, Copy, Debug)]
pub struct KitTables {
    pub kit_table: u64,
    pub item_table: u64,
    pub entry_base: u64,
}

impl KitTables {
    pub fn at(base: u64) -> Self {
        Self { kit_table: base + RVA_KIT_TABLE, item_table: base + RVA_ITEM_TABLE, entry_base: base + RVA_ENTRY_BASE }
    }
}

/// `(count, pointer)` of a `{cap, count, ptr}` list at `at`.
fn list<M: KitMem>(m: &M, at: u64) -> Option<(u32, u64)> {
    let n = m.u32_at(at + 4)?;
    if n == 0 {
        return Some((0, 0));
    }
    if n > MAX_LIST {
        return None;
    }
    Some((n, m.u64_at(at + 8).filter(|&p| readable(p))?))
}

fn u32_list<M: KitMem>(m: &M, at: u64) -> Vec<u32> {
    let Some((n, p)) = list(m, at) else { return Vec::new() };
    (0..u64::from(n)).filter_map(|i| m.u32_at(p + i * 4)).collect()
}

fn ptr_list<M: KitMem>(m: &M, at: u64) -> Vec<u64> {
    let Some((n, p)) = list(m, at) else { return Vec::new() };
    (0..u64::from(n)).filter_map(|i| m.u64_at(p + i * 8)).collect()
}

/// The entry with `key` in the table whose pointer is at `table_ptr` (as the game looks it up).
fn lookup<M: KitMem>(m: &M, t: &KitTables, table_ptr: u64, key: u32) -> Option<u64> {
    let table = m.u64_at(table_ptr).filter(|&p| readable(p))?;
    let base = m.u64_at(t.entry_base)?;
    let n = m.u32_at(table + 0x14)?;
    if n == 0 || n > MAX_TABLE {
        return None;
    }
    let offs = m.u64_at(table + 0x18).filter(|&p| readable(p))?;
    let entry = |i: u32| -> Option<u64> {
        let off = m.u32_at(offs + u64::from(i) * 4)?;
        (off != 0).then(|| base + u64::from(off))
    };
    let key_of = |e: Option<u64>| e.and_then(|e| m.u32_at(e + 0x20));
    let sorted = m.u8_at(table + 0x20) == Some(1) && m.u8_at(table + 0x21) != Some(1);
    if sorted {
        let (mut lo, mut hi) = (0i64, i64::from(n) - 1);
        while lo <= hi {
            let mid = ((lo + hi) as u64 / 2) as u32;
            let e = entry(mid);
            match key_of(e)?.cmp(&key) {
                std::cmp::Ordering::Equal => return e,
                std::cmp::Ordering::Less => lo = i64::from(mid) + 1,
                std::cmp::Ordering::Greater => hi = i64::from(mid) - 1,
            }
        }
        None
    } else {
        (0..n).map(entry).find(|&e| key_of(e) == Some(key)).flatten()
    }
}

/// The slot an item's definition is for.
fn slot_of<M: KitMem>(m: &M, item: u64) -> Option<u32> {
    m.u32_at(m.u64_at(item + 0x10).filter(|&d| readable(d))? + 0x0C)
}

/// Item keys a group gives for `slot` (each one checked in the item table).
fn group_items<M: KitMem>(m: &M, t: &KitTables, def: u64, slot: u32, out: &mut Vec<u32>) {
    for key in u32_list(m, def + 0x20) {
        if out.len() >= MAX_ITEMS_PER_SLOT {
            return;
        }
        let ok = key != 0
            && lookup(m, t, t.item_table, key).is_some_and(|e| m.u8_at(e + 0x19) == Some(1) && slot_of(m, e) == Some(slot));
        if ok && !out.contains(&key) {
            out.push(key);
        }
    }
}

/// The kit of the car whose mod component is at `comp` (`None`: no kit, or not readable).
fn kit_of<M: KitMem>(m: &M, t: &KitTables, comp: u64) -> Option<u64> {
    let key = m.u32_at(comp + OFF_KIT_KEY).filter(|&k| k != 0)?;
    lookup(m, t, t.kit_table, key).filter(|&k| m.u8_at(k + 0x19) == Some(1))
}

/// The parts slot `slot` can take on kit `kit`, in the game's order.
fn items_for_slot<M: KitMem>(m: &M, t: &KitTables, kit: u64, slot: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for g in ptr_list(m, kit + 0x48) {
        let Some(def) = m.u64_at(g + 0x10).filter(|&d| readable(d)) else { continue };
        if !u32_list(m, def + 0x10).contains(&slot) {
            continue;
        }
        for sub in ptr_list(m, g + 0x28) {
            let Some(sdef) = m.u64_at(sub + 0x10).filter(|&d| readable(d)) else { continue };
            if u32_list(m, sdef + 0x10).contains(&slot) {
                group_items(m, t, sdef, slot, &mut out);
            }
        }
    }
    for g in ptr_list(m, kit + 0x58) {
        let Some(def) = m.u64_at(g + 0x10).filter(|&d| readable(d)) else { continue };
        if u32_list(m, def + 0x10).contains(&slot) {
            group_items(m, t, def, slot, &mut out);
        }
    }
    for item in ptr_list(m, kit + 0x68) {
        if item != 0 && readable(item) && slot_of(m, item) == Some(slot) && out.len() < MAX_ITEMS_PER_SLOT {
            if let Some(key) = m.u32_at(item + 0x20).filter(|&k| k != 0 && !out.contains(&k)) {
                out.push(key);
            }
        }
    }
    out
}

/// Every slot the kit names (group slot lists and single items' slots), in order.
fn slots_of<M: KitMem>(m: &M, kit: u64) -> Vec<u32> {
    let mut slots: Vec<u32> = Vec::new();
    let add = |s: u32, slots: &mut Vec<u32>| {
        if !slots.contains(&s) && slots.len() < MAX_SLOTS {
            slots.push(s);
        }
    };
    for g in ptr_list(m, kit + 0x48).into_iter().chain(ptr_list(m, kit + 0x58)) {
        if let Some(def) = m.u64_at(g + 0x10).filter(|&d| readable(d)) {
            for s in u32_list(m, def + 0x10) {
                add(s, &mut slots);
            }
        }
    }
    for item in ptr_list(m, kit + 0x68) {
        if readable(item)
            && let Some(s) = slot_of(m, item)
        {
            add(s, &mut slots);
        }
    }
    slots
}

/// Every slot the game lists for the car whose mod component is at `comp` (as
/// `_GET_MOD_SLOTS_FOR_VEHICLE`'s worker `0x3816db0`), with the parts it can take (empty when
/// none). Empty when the car has no kit.
pub fn kit_parts<M: KitMem>(m: &M, t: &KitTables, comp: u64) -> BTreeMap<u32, Vec<u32>> {
    let Some(kit) = kit_of(m, t, comp) else { return BTreeMap::new() };
    slots_of(m, kit).into_iter().map(|s| (s, items_for_slot(m, t, kit, s))).collect()
}

/// The factory presets (looks) of the car whose mod component is at `comp`, in the kit's order,
/// read as `_GET_POSSIBLE_PRESETS_FOR_VEHICLE`'s worker `0x3816a70` reads them (1.0.2.1): the
/// same kit lookup (tables at `0xA922F20` / `0xAB83EC0`, enabled byte `+0x19`), then the kit's
/// list at `+0x28` (count `+0x2C`, pointers `+0x30`), each preset's key at `+0x20`. The native
/// itself builds a script array (closed the game for the mod-slot natives), so it is not called.
pub fn kit_presets<M: KitMem>(m: &M, t: &KitTables, comp: u64) -> Vec<u32> {
    let Some(kit) = kit_of(m, t, comp) else { return Vec::new() };
    let mut out: Vec<u32> = Vec::new();
    for p in ptr_list(m, kit + 0x28) {
        if readable(p)
            && let Some(key) = m.u32_at(p + 0x20).filter(|&k| k != 0 && !out.contains(&k))
            && out.len() < MAX_ITEMS_PER_SLOT
        {
            out.push(key);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Little-endian fake memory from writes.
    #[derive(Default)]
    struct Fake(HashMap<u64, u8>);

    impl Fake {
        fn put(&mut self, at: u64, bytes: &[u8]) {
            for (i, b) in bytes.iter().enumerate() {
                self.0.insert(at + i as u64, *b);
            }
        }
        fn w8(&mut self, at: u64, v: u8) {
            self.put(at, &[v]);
        }
        fn w32(&mut self, at: u64, v: u32) {
            self.put(at, &v.to_le_bytes());
        }
        fn w64(&mut self, at: u64, v: u64) {
            self.put(at, &v.to_le_bytes());
        }
        fn read<const N: usize>(&self, at: u64) -> Option<[u8; N]> {
            let mut out = [0u8; N];
            for (i, b) in out.iter_mut().enumerate() {
                *b = *self.0.get(&(at + i as u64))?;
            }
            Some(out)
        }
        /// A `{cap, count, ptr}` list at `at` pointing to `data`.
        fn list32(&mut self, at: u64, data: u64, items: &[u32]) {
            self.w32(at, items.len() as u32);
            self.w32(at + 4, items.len() as u32);
            self.w64(at + 8, data);
            for (i, v) in items.iter().enumerate() {
                self.w32(data + i as u64 * 4, *v);
            }
        }
        fn list64(&mut self, at: u64, data: u64, items: &[u64]) {
            self.w32(at, items.len() as u32);
            self.w32(at + 4, items.len() as u32);
            self.w64(at + 8, data);
            for (i, v) in items.iter().enumerate() {
                self.w64(data + i as u64 * 8, *v);
            }
        }
    }

    impl KitMem for Fake {
        fn u8_at(&self, a: u64) -> Option<u8> {
            self.read::<1>(a).map(|b| b[0])
        }
        fn u32_at(&self, a: u64) -> Option<u32> {
            self.read::<4>(a).map(u32::from_le_bytes)
        }
        fn u64_at(&self, a: u64) -> Option<u64> {
            self.read::<8>(a).map(u64::from_le_bytes)
        }
    }

    const M: u64 = 0x1_0000_0000; // well above USER_MIN_ADDR

    /// A table at `at` (sorted or not) of entries at `base + off`, each with key at +0x20.
    fn table(f: &mut Fake, ptr_at: u64, at: u64, offs: &[u32], sorted: bool) {
        f.w64(ptr_at, at);
        f.w32(at + 0x14, offs.len() as u32);
        f.w64(at + 0x18, at + 0x100);
        f.w8(at + 0x20, u8::from(sorted));
        f.w8(at + 0x21, 0);
        for (i, o) in offs.iter().enumerate() {
            f.w32(at + 0x100 + i as u64 * 4, *o);
        }
    }

    /// An item entry at `base + off`: key, enabled, definition with `slot`.
    fn item(f: &mut Fake, base: u64, off: u32, key: u32, slot: u32, enabled: bool) {
        let e = base + u64::from(off);
        f.w32(e + 0x20, key);
        f.w8(e + 0x19, u8::from(enabled));
        let def = e + 0x800;
        f.w64(e + 0x10, def);
        f.w32(def + 0x0C, slot);
    }

    #[test]
    fn the_walk_finds_parts_as_the_game_does() {
        let mut f = Fake::default();
        let t = KitTables { kit_table: M, item_table: M + 8, entry_base: M + 16 };
        let base = M + 0x10_0000;
        f.w64(t.entry_base, base);
        // Items: 0xA1/0xA2 for slot 7, 0xB1 for slot 9, 0xC1 disabled (slot 7).
        item(&mut f, base, 0x1000, 0xA1, 7, true);
        item(&mut f, base, 0x2000, 0xA2, 7, true);
        item(&mut f, base, 0x3000, 0xB1, 9, true);
        item(&mut f, base, 0x4000, 0xC1, 7, false);
        item(&mut f, base, 0x5000, 0xD1, 11, true);
        item(&mut f, base, 0x6000, 0xD2, 11, true);
        table(&mut f, t.item_table, M + 0x1000, &[0x1000, 0x2000, 0x3000, 0x4000, 0x5000, 0x6000], true);
        // Kit 0x55 at base+0x9000.
        let kit = base + 0x9000;
        f.w32(kit + 0x20, 0x55);
        f.w8(kit + 0x19, 1);
        table(&mut f, t.kit_table, M + 0x2000, &[0x9000], false);
        // List 2: one group for slot 7 giving A1, C1 (disabled), B1 (wrong slot), A2.
        let g = M + 0x3000;
        let def = M + 0x3100;
        f.w64(g + 0x10, def);
        f.list32(def + 0x10, M + 0x3200, &[7]);
        f.list32(def + 0x20, M + 0x3300, &[0xA1, 0xC1, 0xB1, 0xA2]);
        // List 3: the single item B1 (slot 9).
        f.list64(kit + 0x68, M + 0x3500, &[base + 0x3000]);
        // List 1: a group for slot 11 whose sub-groups are on the group (g+0x28), as 0x3817190
        // reads them; a decoy list at def+0x28 must not be used.
        let g1 = M + 0x5000;
        let def1 = M + 0x5100;
        f.w64(g1 + 0x10, def1);
        f.list32(def1 + 0x10, M + 0x5200, &[11]);
        let sub = M + 0x5300;
        let sdef = M + 0x5400;
        f.w64(sub + 0x10, sdef);
        f.list32(sdef + 0x10, M + 0x5500, &[11]);
        f.list32(sdef + 0x20, M + 0x5600, &[0xD1]);
        f.list64(g1 + 0x28, M + 0x5700, &[sub]);
        let decoy = M + 0x5A00;
        let ddef = M + 0x5B00;
        f.w64(decoy + 0x10, ddef);
        f.list32(ddef + 0x10, M + 0x5C00, &[11]);
        f.list32(ddef + 0x20, M + 0x5D00, &[0xD2]);
        f.list64(def1 + 0x28, M + 0x5800, &[decoy]);
        f.list64(kit + 0x48, M + 0x5900, &[g1]);
        // List 2 also names slot 12, which has no part: listed, empty.
        let g2 = M + 0x6000;
        let def2 = M + 0x6100;
        f.w64(g2 + 0x10, def2);
        f.list32(def2 + 0x10, M + 0x6200, &[12]);
        f.list64(kit + 0x58, M + 0x3400, &[g, g2]);
        let comp = M + 0x4000;
        f.w32(comp + OFF_KIT_KEY, 0x55);

        let parts = kit_parts(&f, &t, comp);
        assert_eq!(parts.get(&7), Some(&vec![0xA1, 0xA2]), "enabled slot-7 items in order, none twice");
        assert_eq!(parts.get(&9), Some(&vec![0xB1]));
        assert_eq!(parts.get(&11), Some(&vec![0xD1]), "list-1 sub-groups read from g+0x28");
        assert_eq!(parts.get(&12), Some(&vec![]), "a listed slot with no part is still listed");
        assert_eq!(parts.keys().copied().collect::<Vec<_>>(), vec![7, 9, 11, 12]);
        assert_eq!(lookup(&f, &t, t.item_table, 0xB1), Some(base + 0x3000), "binary search on a sorted table");
        assert_eq!(lookup(&f, &t, t.item_table, 0xFF), None);
        // Presets: the kit's list at +0x28 of pointers, key at +0x20 (worker 0x3816a70).
        let (p1, p2) = (M + 0x7000, M + 0x7100);
        f.w32(p1 + 0x20, 0x0100_0001);
        f.w32(p2 + 0x20, 0x0100_0002);
        f.list64(kit + 0x28, M + 0x7200, &[p1, p2, p1]);
        assert_eq!(kit_presets(&f, &t, comp), vec![0x0100_0001, 0x0100_0002], "in order, none twice");
        f.w32(comp + OFF_KIT_KEY, 0x56);
        assert!(kit_parts(&f, &t, comp).is_empty(), "an unknown kit gives nothing");
        assert!(kit_presets(&f, &t, comp).is_empty());
    }
}
