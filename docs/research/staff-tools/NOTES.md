# Staff tools: spectate camera and noclip (0.20.0 study)

Game build: GTA VI Xbox 1.0.2.1 (`game_scarlett_master.exe`). Rule: no game code goes in
unless every function it calls is proven in this repo. This note says what is proven, what is
not, and why both features stay out of 0.20.0.

## What shipped instead

- **Invisible** is server-only (`mp-server/src/server/moderation.rs`): the server stops relaying
  the staff member's `PlayerState`, `PlayerPose`, the `VehicleState` of a car they drive, and
  events that give a place away (jump, climb, vault, enter/exit, ragdoll, melee, emote, death,
  respawn, hits). Other games drop the copy after `REMOTE_PLAYER_TIMEOUT` (8 s,
  `mp/src/sync/players.rs`). No game function is called.
- **Spectate** = invisible (with the `invisible` permission) plus the existing server-granted
  teleport (`$VLMP:T`), which the mod already runs through the proven sky-camera travel
  (`mp/src/sync/sky_camera.rs`, `request_travel`). The camera stays on our own character.

## Camera that follows another player: not proven

What exists:

- `cam_mat_base` (`g_RenderedCamFrame`, 0x0a02cf40) is **read** by the mod
  (`crates/vicelink-game/src/camera.rs`) for nametags. Nothing in this repo **writes** it.
- The `CamUpdate` callsite (`cam_update_callsite` 0x0a81960, original target 0x05489f0 in
  `config/rvas.json`) is supported by `vicelink-hookhub` (`CallsiteKind::CamUpdate`,
  `PRIORITY_CAM_OVERRIDE`), but `mp/src/runtime.rs` registers only `MainTick` and `Present`.
  `docs/research/mp2/s1-loading-hookhub.md` says a trainer writes the matrix there for its
  free camera; that code is not in this repo and was not checked against 1.0.2.1.
- Script camera natives have handler addresses in `docs/research/leonida/leonida-natives.tsv`
  (`CREATE_CAMERA` 0x03CCFE80, `ATTACH_CAM_TO_ENTITY` 0x03CCD8E0, `POINT_CAM_AT_ENTITY`
  0x03CD5560, `SET_CAM_ACTIVE` 0x03CD64A0, `RENDER_SCRIPT_CAMS` 0x03CD5EE0, `SET_CAM_COORD`
  0x03CD6540, `SET_CAM_ROT` 0x03CD67E0). Their argument layouts were never read in the exe, and
  none has been called by the mod.
- The sky camera (`_START_PLAYER_MULTI_SWITCH` and friends) is proven, but it is a fixed
  up/down move between two points, not a follow camera.

Open questions before it can go in:

1. Does a write to `g_RenderedCamFrame` from `CamUpdate` change what is rendered, or only what
   later readers see (culling, audio listener, streaming focus)?
2. Streaming: the world around a far player is not loaded. `SET_FOCUS_POS_AND_VEL`
   (0x0446A220) and `CLEAR_FOCUS` (0x0445C750) are proven by the sky travel and could move
   streaming to the target, but the hold time and cost are unknown.
3. The server would also need to relay the target's states to the spectator past the distance
   tiers (`max_relay_distance_m`).

Test plan for a later version: register a `CamUpdate` callback that writes a fixed offset of the
current matrix (no other change) behind a debug command, log the read-back each frame, and
check on screen. Only then attach it to a remote copy's position.

## Noclip / fly: not proven

Handlers the mod already calls, but **only on its own spawned copies of other players**
(`mp/src/pose/mirror.rs`, `crates/vicelink-game/src/ped.rs`): `set_entity_collision`
(0x020833e0), `phys_freeze` / unfreeze, `set_entity_coords_no_offset` and
`set_entity_coords_heading_no_offset`. `FREEZE_ENTITY_POSITION` (0x03C08A00) and
`SET_ENTITY_COORDS_NO_OFFSET` (0x03C136D0) are listed in `natives.rs`.

Not proven for the local player:

- Moving the player's own ped every frame by coordinates while its motion task, ground probe,
  fall/ragdoll logic and the game camera keep running. A copy has none of the player's control
  tasks, so what works on a copy says nothing here.
- Collision off on the player: what happens on landing (fall damage, ragdoll, falling through
  the map when collision comes back inside geometry).
- Input for flying (up/down/speed) without the game also acting on the same keys.
- How it looks to other players: the relayed `PlayerState` would show a floating ped; the
  copies' own physics may fight it.

Until each of these is tested, the `noclip` permission exists (so owners can already hand it
out) but nothing uses it. The badge shows only Invisible and the report count.
