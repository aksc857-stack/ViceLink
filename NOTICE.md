# Third-Party Notices and Attribution

## Vice Link: a modified version

**Vice Link is a modified version of GotTwoApples MP.** Based on GotTwoApples by TideOPL and contributors: https://github.com/TideOPL/GotTwoApples

The changes since GotTwoApples MP 1.0.2 (0.1.0 to 0.7.0, December 2026) are listed in [CHANGELOG.md](CHANGELOG.md):
- the new name and look;
- the renamed files: `ViceLink.dll`, `vicelink-server`, `vicelink-master`;
- MP characters, voice chat, chat commands and admins, 1v1 duels, teleport;
- the Cloudflare Worker (`cloud/`).

The work stays under the same licence (GPL-3.0-or-later with the attribution terms below).

---

**GotTwoApples**
Copyright (c) 2026 GotTwoApples contributors.

This project is free software licensed under the **GNU General Public License v3.0 or later** (`GPL-3.0-or-later`). See [LICENSE](LICENSE) for the full licence text.

**Credit required.** The GPL-3.0 additional terms in [LICENSE-ATTRIBUTION.md](LICENSE-ATTRIBUTION.md) (section 7(b)/(c)) require anyone who conveys this work, or a work based on it, to keep the credit *"Based on GotTwoApples by TideOPL and contributors: https://github.com/TideOPL/GotTwoApples"* and to mark modified versions as modified.

---

## Upstream & Third-Party Material

### menyoo-dx12
GotTwoApples is based on **menyoo-dx12** by **joeplenty**, licensed under the MIT License.
- Copyright (c) 2026 joeplenty
- Upstream project: <https://github.com/joeplenty/menyoo-dx12>
- Full MIT licence notice: [LICENSES/MIT-menyoo-dx12.txt](LICENSES/MIT-menyoo-dx12.txt)

### VISE
Natives catalogue research and filtered native reference lists in `docs/research/` (`docs/research/netcode/natives-motion.json`, `docs/research/netcode/natives-net.json`, and `docs/research/vise/leonida-natives-refresh-proposal.tsv`) drew on **VISE** by **letilav0**, licensed under the MIT License.
- Copyright (c) 2026 letilav0
- Upstream project: <https://github.com/letilav0/VISE>
- Full MIT licence notice: [LICENSES/MIT-VISE.txt](LICENSES/MIT-VISE.txt)
- VISE's native catalogue and ABI metadata build on community research including `ragetools/vi-natives`, `reditec/SparkIV` (MIT), and `reditec/openrage` (MIT).

### Kerosene (character list and techniques)
The character picker's list (`mp/data/characters.txt`) is taken from Kerosene's `peds.txt`, and the way the player is moved into a new body (`_CHANGE_PLAYER_TO_PED`, keeping the story character hidden, what is carried over) was learned from Kerosene's source. Our code is our own.
- Copyright (c) 2026 ACDevkit and the Kerosene contributors, MIT licence.
- Upstream project: <https://github.com/ACDevkit/Kerosene>
- Full MIT licence notice: [LICENSES/MIT-Kerosene.txt](LICENSES/MIT-Kerosene.txt)
- sixm (<https://github.com/traidy2222/sixm>, GPL-3.0) was studied for the same technique; no code was copied.

### SixM (other players' poses)
How other players' poses are written into the game before it builds their skeleton (`mp/src/pose/frame.rs`: the two game addresses, the pose frame and slot layout, learning which bones the game moves by itself, the blend) is ported from SixM's `mods/sixm/src/pose.rs`. The car damage calls (windows, doors, repair, body health) follow SixM's car code. Holding the game's controls while the menu or console is open (`DISABLE_ALL_CONTROL_ACTIONS` every frame, `mp/src/game_bridge.rs`) follows SixM's `mods/sixm/src/resources.rs`.
- Copyright the SixM authors, GNU General Public License v3.0 or later, the same licence as Vice Link: see [LICENSE](LICENSE).
- Upstream project: <https://github.com/traidy2222/sixm>

### SixM (resource scripts)
SixM-style resources (docs/MODDING.md) use SixM's resource script code:
- `crates/vicelink-luau` (`lib.rs`, `fivem.rs`, `nui.rs`, `fivem/*.luau` and their tests) is SixM's `crates/sixm-script`: the Luau sandbox, events, timers, commands and JSON. Our additions there: `manifest.rs`, `wire.rs`, `client.rs`, `stubs.rs`.
- The database guards in `mp-server/src/resources/db.rs` (the authorizer, the limits and the connection settings) follow SixM's `apps/sixm-server/src/database/sql.rs`.
- The example resources in `mp-server/examples/resources` (`hello`, `notes`, `delivery`, `lap`, `shop`) are SixM's examples, unchanged.
- The script API (names, arguments, events, limits) follows SixM's `docs/modding/reference.md`, so SixM resources run on Vice Link servers.
- Copyright the SixM authors, GNU General Public License v3.0 or later, the same licence as Vice Link: see [LICENSE](LICENSE). Used with their permission.
- Upstream project: <https://github.com/traidy2222/sixm>

### SparkIV (game archive and texture readers)
The icon builder (`crates/vicelink-icons`: inflate, BC1/BC3/BC7 decoding, RPF9, ttpf and ztd readers) is a port of SparkIV's readers to Rust. It reads only the player's own game files at run time; nothing from the game is shipped, and the archive keys are read from the player's own game executable.
- Copyright the SparkIV authors (reditec and contributors), GNU General Public License v3.0 or later, the same licence as Vice Link: see [LICENSE](LICENSE).

### Cairo and Exo 2 (menu fonts)
The menus use bold instances of **Cairo** (Arabic and Latin body text) and **Exo 2 Black Italic** (titles), built into `ViceLink.dll`. Both are under the SIL Open Font License 1.1.
- Cairo: Copyright 2009 The Cairo Project Authors (https://github.com/Gue3bara/Cairo). Our files `VLCairoBold.ttf` and `VLCairoExtraBold.ttf` are modified (static instances, presentation forms added to the character map, a wider space; `tools/fonts/make_vl_cairo.py`) and renamed "VL Cairo". Licence: [crates/vicelink-mp-ui/assets/fonts/OFL-Cairo.txt](crates/vicelink-mp-ui/assets/fonts/OFL-Cairo.txt)
- Exo 2: Copyright 2013 The Exo 2 Project Authors (https://github.com/googlefonts/Exo-2.0), unmodified. Licence: [crates/vicelink-mp-ui/assets/fonts/OFL-Exo2.txt](crates/vicelink-mp-ui/assets/fonts/OFL-Exo2.txt)

### cloudflared (Cloudflare Tunnel client)
Release packages bundle the unmodified official `cloudflared` executable by **Cloudflare, Inc.** under the Apache License 2.0 so co-op hosts can share a `trycloudflare.com` link without revealing their public IP address.
- Copyright Cloudflare, Inc.
- Upstream project: <https://github.com/cloudflare/cloudflared>
- Full Apache-2.0 licence notice: [LICENSES/Apache-2.0-cloudflared.txt](LICENSES/Apache-2.0-cloudflared.txt)

---

## Disclaimer

GotTwoApples is an independent, unofficial fan project. It is not affiliated with, endorsed by, or associated with Rockstar Games or Take-Two Interactive. This repository contains no copyrighted game assets, game executables, or disassembly dumps.
