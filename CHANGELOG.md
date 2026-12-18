# Changelog

All notable updates to **Vice Link**: the multiplayer mod `ViceLink.dll`, the server `vicelink-server`, and the server list `vicelink-master`.

---

## 0.26.0 (Vice Link) — Cars and seats

Protocol stays 7: 0.25.x players and servers still play with 0.26.0. The newer car events need 0.26.0 on the server and on both players.

- **Passengers stay passengers:** when the driver gets out, the game no longer moves a passenger into the driver's seat by itself.
- **Seat changes are animated:** a player sliding from the front passenger seat to the driver's seat is seen sliding over.
- **Getting into a car is seen from the first step,** also for a car nobody shared yet.
- **Burst tyres and locked doors** of a car are the same for everyone.
- **Pulling a driver out of their car** works for both players.
- **Smoother players** with less delay on a steady connection.

---

## 0.25.1 (Vice Link) — Fixes and smoother players

Protocol stays 7: 0.25.0 players and servers still play with 0.25.1.

- **Many fixes.**
- **An attempt at smoother movement between players.**
- **Please send your logs:** after you play with others, type `/sendlogs` in the game, or share the `ViceLink.*.log` files from the `mods\ViceLink` folder on the project page. They show us what still goes wrong.

---

## 0.25.0 (Vice Link) — The Vice Link phone, Team Deathmatch, money in the game's wallet, Player IDs

**Official release.** The **Vice Link phone** on the game's own phone button, **Team Deathmatch** (Experimental), the server's **money in the game's own wallet**, **Player IDs**, **Fluxer pictures** on players, a new **player card** over heads, **ammo that is kept**, **sounds** for every event, and a **safety valve** that turns a failing part into a message instead of a crash. Protocol stays 7: 0.24.0 players and servers still play with 0.25.0; the phone, Team Deathmatch, Player IDs and pictures need 0.25.0 on both sides. Everything new is covered by automated tests; none of it has been played with two players yet.

### New
- **The Vice Link phone:** on a server, the game's own phone button opens the Vice Link phone and the game's phone stays shut (**F2** does too; **Settings → Keys → Phone Key**). Arrows or the D-pad move, Enter or A chooses, Esc or B goes back. It does not open while you drive.
  - **Players:** everyone here with their picture and Player ID; open one to add or remove a friend, message, call, pay, challenge to a 1v1 or teleport to them. The scoreboard is one press away.
  - **Friends:** who is here and who is away; add a friend by code.
  - **Messages:** what was said to you and by you, unread count on the icon; reply in one press.
  - **Calls:** call anyone on the server and hear each other from anywhere; answer or decline. A ringing call opens the phone on **Answer**.
  - **Wallet:** your cash and bank on a card; deposit, withdraw, pay a player.
  - **My Cars:** spawn your saved cars, repair the one you sit in.
  - **Server:** name, players, ping, rules and help, leave.
  - In Arabic the phone reads from the right.
- **Team Deathmatch (Experimental):** **Events → Team Deathmatch**. Open a match, teams fill evenly, everyone travels to the map, 3-2-1, GO.
  - Kills to win or a time limit; the score bar, kill feed, callouts ("2 to win", last minute), a team board on the scoreboard key, and **VICTORY / DEFEAT / DRAW** at the end with the best player.
  - Your team in blue, the enemy in red, the score in gold. Enemies show on the map only while they shoot (the server decides).
  - Spawn points away from enemies, never the same one twice, facing the middle. **3 seconds of protection** after every spawn and at GO, gone as soon as you shoot.
  - Your weapon set every spawn, with ammo that never runs out; taken back after the match. Back where you were 3 seconds after the end.
  - A map border drawn as light pillars; leave it and the screen edges glow red while 8 seconds count down.
  - **Make a map** from the menu: spawn points for each team, border corners, the way each point faces.
  - Weapon, car and teleport tools are closed during a match.
- **Money in the game's own wallet:** the server's cash shows where the game shows money; the mod's own money card is gone. What you spend in the game is taken from the server's money. Your story money is kept aside and comes back when you leave the server, even after a crash.
- **Player ID:** every player has one lasting ID on a server (`ID 17`). Shown over heads, in the phone, `/players`, `/whoami` and the staff lists; commands take `17` or `ID17`.
- **Fluxer pictures:** the list service keeps your Fluxer picture when you sign in (PNG only, 256 KB and 1024x1024 at most, checked) and other players see it over your head and in their phone. The mod downloads it by its SHA-256, checks it, and shows at most 64 different pictures in one game run.
- **New player card over heads:** picture, a coloured ID label (pink for friends, cyan for team-mates), the name in bold, health and armour bars with their numbers; health turns red at 25.
- **Teleport Locations:** four worlds outside the map, the game's own arcade worlds (Street Trash III, Time Jackers, Tenebrae Lux, Bang! For Your Buck). The teleport looks for the ground and gives up with a reason after 12 seconds.
- **New death screen and end screens:** no box, the killer's name big, a smooth comeback bar; lines rise one after another.
- **Sounds** for countdowns, kills, the last minute, results and messages, from a licensed sound library (**Settings → Sound → Vice Link Sounds**).
- **Safety valve:** an error in any part of the mod or the server is caught and skipped instead of taking the game down, with a message asking you to send your logs. Parts that call into the game's own code leave a marker while they run: if the game ever closes there, the next start turns that part off (listed in `mods\ViceLink\turned-off.txt`) and says so, until the next Vice Link version.

### Fixed
- **Ammo is kept:** every weapon comes back with its ammo (it came back empty after a reload of the game).
- **Arabic numbers:** amounts like `$1,250,000`, times like `12:30` and `50%` no longer come out reversed in Arabic text.
- **"Your player number"** is now called **Player ID** everywhere.
- **Connecting to a server could close the game** while the server's money was put on the game's screen: the screen is now told from the game's own script thread.

### Logs (send them with `/sendlogs`)
- Mod: `[phone] taken out / put away ... (Player IDs known: N, pictures shown: N)`, `[phone] choice: ...` for every phone choice, `[phone] the game's phone button opens the Vice Link phone` the first time (or why it could not), `[avatars] picture ...: ready / not shown (<why>)`, `[safety] ...` for every caught error.
- Server: `[account] ... verified as Fluxer ... (picture: yes|none)`, `[tdm] ...` for every match event, every refused command with its reason.

### For server owners
- **Update your server to 0.25.0** to offer the phone, Team Deathmatch, Player IDs and pictures to 0.25.0 players. Protocol 7 and the scripting API 2 stay.
- New `server.ini` keys: `tdm`, `tdm_kills`, `tdm_minutes`, `tdm_team_max`, `tdm_respawn_s`, `tdm_enemy_blips` (never / shooting / always), `tdm_loadouts`. Maps are kept in `tdm_maps.txt`.

---

## 0.24.0 (Vice Link) — Official release: new menus, Events (races, 1v1 duels), mods for servers

**Official release**, the first since 0.20.0. **New menus** with pictures from your own game and bold fonts, **Arabic**, **server logos** in the Server Browser, a new **Events** menu with **races** and **1v1 duels** (both **Experimental**), **mods for servers** (SixM resources run with no changes), and fixes from the two-player tests. Protocol stays 7: 0.22.0 players and servers still play with 0.24.0, but races and server mods need 0.24.0 on both sides. The new parts are covered by automated tests; they have not been played with two players yet.

### New
- **New menus:** each kind of menu opens with a picture from your own game files (cars for the car menu, a race for races, a crowd for players, and so on), with a light colour filter and the whole Vice Link logo on top. The pictures are made on your PC at the first start (`menuart.rgba` in the mod's data folder, like the icons); the mod ships none. Home cards have pictures too.
- **Fonts:** Cairo (bold) for Arabic and Exo 2 Black Italic for titles, both under the SIL Open Font License ([NOTICE.md](NOTICE.md)).
- **Language:** English or Arabic, **Settings → Screen → Language** or `language = en|ar` in `mp.ini`. Arabic menus read from the right; names, chat and typed text are never translated.
- **Server logos:** the Server Browser shows each server's logo (PNG or animated GIF) next to its name and bigger in its details; until it arrives, the first letter of the name. Server owners set `icon = <file>` in `server.ini` (64 KB, 256x256 at most). The mod decodes the picture itself and keeps up to 36 frames.
- **Player list:** **you** and **host** tags beside the names, the ping on the right.
- **Events** in the main menu (free roam): two big cards, **Races** and **1v1 Duels**. Each page shows only what you can do right now.
- **Races (Experimental)**, the mod side of the server's races:
  - Open a race on a server track (only who you invite, or anyone), with the track's laps, a sprint, or 1 to 10 laps. The track list shows each track's laps and best time.
  - **Quick race to your map waypoint.**
  - Invitations and open races come as a card, answered with the duel keys or from the menu. Invite players, ask again who did not answer, start when two or more are ready.
  - **Ready** is sent for you once you sit in a car at your grid spot; **Take Me to My Grid Spot** in the menu.
  - 3-2-1 with your car held still, then **GO**.
  - A race panel: your place, lap or checkpoint, time, distance to the next checkpoint, standings. A pin over the next checkpoint and a yellow marker on the map and minimap.
  - The server checks every checkpoint; miss one and you are sent back to the last. Your place at the finish, then the results.
  - **Make a track** from the menu: name, kind, points where you stand, undo, save.
  - Players in another race are hidden, as the server's zones say.
- **1v1 duels from the menu (Experimental):** challenge a player, answer, give up; the host's duel rules.
- **Mods for servers (SixM resources):** the dedicated server runs folders of Luau scripts from `resources/` next to `server.ini`, with SixM's API, store and SQLite database. Their client scripts are sent to players and run in a closed box (no files, no network, 64 MiB, 100 ms a call). Five SixM examples run unchanged. Console: `resources`, `start`, `stop <name>`, `restart <name>`. Guide: [docs/MODDING.md](docs/MODDING.md). Code from SixM (GPL-3.0-or-later), used with permission.
- **What server mods can do:** set **the time and weather for every player** (`world.set_time`, `world.set_weather`, `world.freeze`; players who join later get the time as it is then), watch **areas** (`world.area`, `world.watch("enter"/"exit")`), move players to their own **dimensions** (`set_zone`), and ship **files** with `package.toml` (fetched by SHA-256, kept in a checked cache, only after the player agrees).
- **Calmer sync:** players far away arrive in one packet a second instead of one by one; while your camera is far from your body (the sky camera, a teleport) the server sends full detail around the camera; states that arrive mid-teleport are held back.

### Fixed
- **1v1 score:** a bystander's hit no longer takes the kill from your opponent (the death was counted with no killer); one death sent twice gives one point; the side notice no longer shows a different count than the duel bar. The HUD now calls **YOU SCORED**, **<NAME> SCORED** and **MATCH POINT**.
- **Smoother 3-2-1 and cards:** the menu thread asks Windows for a 1 ms timer while something animates, so the countdown is drawn at an even pace (it stepped by the 15.6 ms system timer).
- **Spawning a car while you drive** replaces the car you drive instead of putting one on top; it says why when it can't (another player's car, someone inside).
- **After connecting,** the menu closes by itself and opens on the main page next time.
- **Typing in the menu or the console no longer moves your character** (LarpCity turns keys into a game pad inside the game; the game's own controls are now held off while you type, the way SixM does it).
- **Other players' markers keep moving on the pause map.**
- **Races turn on** when you join or host: the mod now asks the server for them.
- **Long server names** are no longer cut at 32 characters in the Server Browser: names up to 64 characters are listed and cut to fit only when drawn.
- **Reading the game's lists of cars and people:** a slip in working out which memory page is safe to read could let the scan step past it (an order-of-operations mistake).

### Logs (send them with `/sendlogs`)
- Server: `[content] ...` (players fetching mod files, a file the server does not have), `[refused] <player> (#N): <why>` for every refused race or duel command, `caps=0x...` on every join, the ignored `tunnel = true`, the version and protocol at start.
- Mod: `[world_env] ...` when the server's clock, weather or freeze could not be applied (retried), `caps=0x...` on connect, `[ui] menu font: ...`, the language at start and on every save, menu pictures loaded.
- `[duel] point: ...` on the server for every point, with who died, the killer and the time; `[duel] score now ...` in the mod.
- `[race] ...` for every race event, claim, ready, teleport back and finish; `[markers] race checkpoint marker ...`.
- `[ui] animation drawn N times in X s ...`: how even the on-screen animations were.
- `[input] menu or console open: ...` when the controls are held off.
- `[markers] game paused: N player blip(s) ...`.
- `[players] we stand on something moving ...` and `'<name>' stands on something moving ...` (moving NPC cars are each game's own).
- `[projectile] '<name>' holds thrown weapon ...` (thrown weapons are not shared yet).
- `[players] first shots of '<name>' with <gun>: their copy holds <gun>` (to match odd gun sounds).
- `[players] copy of '<name>' stance -> ...` (crouching).
- `[res] ...` for every resource that starts, stops, is refused or has an error.

### For server owners and script makers
- **Update your server to 0.24.0** to offer races and mods to 0.24.0 players. Protocol 7 and the scripting API 2 stay: no script changes are needed.
- New: `resources/` folder for SixM resources ([docs/MODDING.md](docs/MODDING.md) · [العربية](docs/MODDING.ar.md)). `stop` alone still stops the server.
- New: `icon = <file>` for your logo in the Server Browser.
- A dedicated server is plain UDP only: `tunnel = true` is ignored with a warning (the tunnel stays for hosting from the game).
- Docker: the container gets a small `/tmp` in memory; without it the logo upload failed. `deploy.sh` uses the new `docker-compose.yml` by itself.
- The load test (`loadtest`) has `--resources <folder>` (run your mods during the test) and `--password`.

### Known issues
- **Grenades and other thrown weapons are not shared** yet.
- **Standing on a moving NPC vehicle** is not shared: you fall off on others' screens.
- Server mods: no car spawning, F3 pages or NUI pages yet ([docs/MODDING.md](docs/MODDING.md) lists what is missing and why).
- Logos: at most 128 logo squares per game run (a long GIF uses up to 36); after that, servers show their first letter. Logos are fetched again each game run.
- **Team Deathmatch** comes next.

## 0.22.0 (Vice Link) — Experimental: fixes from the first two-player test

**Experimental.** Fixes for what two players saw in the first test of 0.21.0, and much more in the logs. **Everyone on a server needs 0.22.0**: 0.21.0 is refused with a message to update (protocol 7). The scripting API stays 2. These fixes are covered by automated tests but have not been tested in game with two players yet.

### Fixed
- **Body poses work next to other mods.** On a PC where another mod hooked the game first, the pose system did not start, so nobody's body moved right. Vice Link now goes in front of the other mod's hook and the log says which mod it found.
- **Other players' cars and copies show up again.** A memory check read a number that never changes and kept every new car copy waiting forever on some PCs. It now waits only when the number really moves. A new limit of 40 new car copies a minute guards against the old crash.
- **No frozen body after a death.** The old body of a player who died no longer stands frozen beside them. Your own old body is hidden again if the game shows it.
- **Same clothes after a death.** With no look chosen, you keep the look your last body had.
- **Fist fights:** a punch is no longer sent twice, a bare-fist punch takes half the damage, and only a hard blow knocks you down. Before, three punches killed and every punch knocked down.
- **Rockets are shared:** each rocket is fired again from the shooter's copy, so others see and hear it. The shooter's game decides who it hit. Other players' rockets can't hurt you twice.
- **Doors stop flapping.** A loose, damaged door no longer opens and shuts on others' screens.
- **Getting in a car:** once the player sits, their copy stops climbing and is seated (no more riding on the roof).
- **Old versions get the right message:** "This server runs Vice Link 0.22.0. Please update Vice Link to join."

### Logs (send them with `/sendlogs`)
- `[pose] skeleton-build hooks installed (...)`: how the hooks went in, and the other mod's file name if one was there first.
- `[projectile]` for every rocket fired from a copy, and when your player ignores explosions while another player's rocket flies.
- `[doors]` when a door swings loose, `[seat]` when an entry is cut short, `[character]` the look a new body wears and a body the game showed again.
- `[sync_vehicles]` when new car copies wait for the per-minute limit.
- Server: `[events]` once a minute: what each player sent (hits, deaths, cars, seats, chat...).

### For server owners and script makers
- **Update your server to 0.22.0** (protocol 7). The scripting API stays 2: no script changes are needed.

### Known issues
- **Grenades and other thrown weapons are not shared** yet.
- **Standing on a moving NPC vehicle** (a fire truck) is not shared: you fall off on others' screens.
- **Changing seats** inside a car jumps to the new seat without the shuffle animation.

## 0.21.0 (Vice Link) — Experimental: other players move like in the real game

**Experimental.** This version changes how other players' bodies are shown on your screen, so they move like in single player: arms, legs, head, aiming, punches and getting in and out of cars. Some ideas come from the open-source mod SixM (GPL-3.0), credited in our license files. **Everyone on a server needs 0.21.0**: 0.20.x is refused with a message to update. Nothing here has been tested in game with two players yet. Every line is covered by automated tests.

### Players
- **Other players' bodies are built by the game itself.** Before, Vice Link swapped the finished picture of the body, so the game's own skeleton never knew the pose. Now the pose goes into the game before it builds the skeleton, so hands, weapons, clothes and physics follow the body.
- **Bones the game moves by itself are left to the game** (cloth, hair, small helper bones). Vice Link learns which ones they are for each body type in the first second and never sends or overwrites them.
- **Hips and root move with the body,** so jumps, falls, crouching and climbing keep the right height.
- **The pose is also sent inside cars,** so a driver or passenger turns, aims and leans like the real player.
- **Hits blend in:** when you hit another player, their own reaction plays for a moment, then their real pose takes over smoothly.
- **Weapons stay in the hand:** the gun is put back in the hand when it drifts.

### Cars
- **Car damage is shared:** body damage, broken windows and broken or lost doors now show on everyone's screen, and a repair fixes the car for everyone.
- Fixed: a copy of a car took its engine health as its body and fuel health too.

### Logs (send them with `/sendlogs`)
- `[smooth]` now says how often each player's pose was written, and why it was not (hidden, other body type, no skeleton...), how far their gun is from their hand, and how long their copy sat in the wrong car seat.
- `[smooth] us` shows the same for your own character as a baseline.
- `[pose] rig ... learned` once per body type, `[seat]` when a copy is in the wrong seat for over a second, `[veh_drift]` when a parked car copy slides away from its owner's car, `[veh_damage]` when car damage arrives.
- `[projectile]`: rockets and grenades are **not shared yet**. Others don't see them or their explosions. The log now says so when you use one or get hit by one.

### For server owners and script makers
- **Update your server to 0.21.0.** The connection protocol is now 6: 0.20.x players get a clear "update Vice Link" message, and the server list shows 0.20 servers as another version. The scripting API stays 2: no script changes are needed.

### Known issues
- **Rockets, grenades and explosions are not shared** with other players yet.
- **Crashing your car repeatedly can leave you on very low health without dying.** Still not found. Send your logs if it happens.

## 0.20.3 (Vice Link) — Experimental: crash guard, crowds, better logs

**Experimental.** A fix for a crash seen in a two-player session, lighter traffic in crowds, and many new log lines so the next problem can be found from your logs. **0.20.0 to 0.20.3 can play together.** Nothing here has been tested in game yet. Every line is covered by automated tests.

### Fixed
- **A crash when many other players' cars came and went.** *Cause:* in the 3 minutes before the crash about 190 copies of other players' cars were made and removed, using 65 different car models. That filled the game's "Pool" memory (98.8 % in the crash report), and the game closed when it could not get more. Now new copies of cars and people **wait** while that memory is 96 % full or more, and appear when there is room again.

### Changed
- **Crowds are lighter.** When many players stand near you, the nearest 4 move at full detail, the next 6 at half the body-update rate, the next 10 at a third, and the rest move normally without body detail. With 4 players or fewer near you nothing changes. This is decided by the server.

### Logs (send them with `/sendlogs`)
- `[smooth]` now tells our own planned pauses (pause menu, far away) apart from real stutters. New `[smooth] us` and `[net]` lines every 30 seconds show ping and hitches.
- `[mem]` shows how full the game's Pool memory is. A line says when copies start waiting for it, with how full it is, and when they resume, with how long they waited.
- `[health]`: one line when your health stays at 10 or less without dying for 5 seconds, and one when it ends. This is for the known issue below.
- The server logs refused hits once a minute, with who hit whom and why (PvP off, duel rule, racing). This is for reports of damage working one way only.
- The server logs how much the crowd limit slowed body updates, once a minute.

### For server owners and script makers
- **Groundwork for races, on the server only.** You can't race yet: the mod side comes in a later version. The server already has the `/race` commands, invitations, public races, the lobby, checkpoints checked by the server, standings, and tracks with best times in `races.txt`. New `server.ini` settings: `races = true` and `race_makers = all` (or `signed_in`, `staff`).
- **Parts of the world (zones):** the server can now put players in a part of the world of their own. They don't see the others and the others don't see them, but chat still reaches everyone. Races will use this.
- **Scripting API 2:** a new `on_race` event (a race opened, started, a checkpoint, a finish, the end). Scripts for API 1 keep working. See [docs/SCRIPTING.md](docs/SCRIPTING.md).

### Known issues
- **Crashing your car repeatedly can leave you on very low health without dying.** Still not found. The new `[health]` line will show it in your log: please send your logs if it happens.

## 0.20.2 (Vice Link) — Experimental: Tools and car fixes

**Experimental.** Fixes from the first 0.20.1 test, played alone on the official server. **0.20.0, 0.20.1 and 0.20.2 can play together.** Nothing here has been tested in game yet. Every line is covered by automated tests.

### Fixed
- **"Remove All" weapons removes them now.** *Cause:* the game marks every weapon inventory with its top bit set, so Vice Link read it as a negative number. It took that as an error and stopped before removing anything. The same bug stopped a server from taking weapons back. Now Remove All checks again half a second later. If weapons are still there, it uses the game's own "remove every weapon" call.
- **Spawned cars take damage again**, and they explode, whether empty or driven. *Cause:* since 0.19.0 the Tools spawner used the same code as other players' cars. That code makes a car immune to damage, and nothing switched it off for your own car. A car you take over from another player also kept part of that protection. That is fixed too.
- **Spawning while sitting in your spawned car now replaces it.** *Cause:* the game still had you in the old car at that moment, so the old car was never removed, and two cars ended up in the same spot.
- **"Load Saved Loadout" no longer hands out tools** (binoculars, camera, fishing rod, flashlight) or sports items. It keeps one melee weapon. *Cause:* a loadout saved before 0.20.0 still had them in it.

### Changed
- **"Give Every Weapon" is now "Give Weapon Set":** 11 weapons instead of 61, because you can't carry 61. You get one gun of each kind (pistol, SMG, rifle, shotgun, sniper, machine gun, launcher) and four throwables.
- **Up to 3 spawned cars each.** A 4th spawn removes your oldest empty one. If all 3 have someone in them, the spawn is refused with a message.
- **New: "Delete This Car"** in Tools → Cars. It deletes the spawned car you sit in, or your last one within 50 m. It never deletes a car with someone else inside, a story car, or another player's car, and the car is removed for everyone.
- **Logs:** each weapon give names the button that caused it, and car replace, cap and delete each log a line.

### Known issues
- **Crashing your car repeatedly can leave you on very low health without dying.** We found nothing in Vice Link that keeps you alive: the log shows the game's own crash damage stopping at 4 to 6 health. With car damage working again this may change. Please send your logs if it still happens.

## 0.20.1 (Vice Link) — Experimental: smoother play and better sync

**Experimental.** This update is about how other players look and feel in your game: smoother movement, hits, cars, doors and weapons. It is built from the logs of our last two-player sessions. **Nothing in it has been tested in game with two players yet**: every line is covered by automated tests only. Please play, then send your logs with `/sendlogs`.

**0.20.0 and 0.20.1 can play together.** Some new things (hit body parts, parked cars) need both players on 0.20.1; with an older player you get the 0.20.0 behaviour.

### Combat
- **Hits now land on the right body part.** A shot or punch to the leg, arm or chest plays that part's reaction. Before, every hit was treated as a hit to the hips.
- **An instant flinch.** When you hit another player, their character on your screen reacts right away, then hands over smoothly to their real reaction.
- **A deadly hit now kills.** The game sometimes took less damage than the hit dealt (a player could stay alive at 0). Health now follows the hit.
- **Players no longer die on the shooter's screen only.** Other players can't be killed on your screen by mistake any more. A dead player's body now stays for 5 seconds.
- **No phantom shots or hits** when another player respawns or changes character.
- **No doubled gunshot sounds after lag.** Shots that came in together played in the same frame and stacked into one loud crack. Now one plays per frame.

### Movement
- **No more snapping after lag.** When an update arrives late, the player slides back into place over 0.2 s instead of jumping.

### Cars and doors
- **Getting in together:** the wrong seat was used in cars and planes where the driver's seat isn't the first one. This pulled players out and swapped seats.
- **Doors no longer open and close by themselves** after you get in or out of someone's car.
- **Parked cars stay.** A car you leave stays parked for everyone, sending nothing, until someone gets in, shoots it or hits it. Players who join later see it too. You can keep up to 4 parked cars.
- **Pause:** when a car's driver pauses, a passenger keeps the car going, so it no longer freezes in the air. The driver gets it back when they return.
- **Street cars no longer all vanish** after a one-second gap in the connection. Cars are kept for 5 s, and new ones are created nearest first instead of failing.
- **Fixed a crash** when reading a car the game had just removed (exiting a plane in the sky).

### Weapons and Tools
- **No more false weapon drops** after a respawn or a change of look. Players lost items, and others saw balls and rackets on the ground.
- **After a respawn you keep the weapons you had.** Before, you got the story character's old weapons.
- **One melee weapon at a time.** "All weapons" in Tools no longer gives every tool and melee weapon.
- **Remove weapons works.**
- **The car list in Tools is fixed:** Super no longer gives a motorbike, boats and drones are in the right groups, and the train is gone.

### Co-op (Experimental)
- **Police follow your settings** in Co-op. They are forced on only during a shared story mission.
- **The barber's hair is shared:** beard, its colour, and chest, body and leg hair.
- **Joining and leaving a Co-op session is faster:** the sky camera no longer waits 20 s for your character.
- **The server list shows the real Co-op player limit (6).**
- **Story events:** a story event that keeps restarting is now left alone instead of being stopped over and over.

### Menus
- **The player list keeps your place** when it refreshes, instead of jumping to the top.
- **Clearer update messages.** A player on an older version is told "Vice Link 0.20.1 is out! … Update yours to join". The server's update countdown says the same.

### Logs (for bug reports)
- New lines show who paused and when, memory use every 30 s, parked cars, and where a bad memory read came from.
- Fewer repeated lines.

### Known issues
- **A gunshot can still sound different now and then.** The game builds each replayed shot from the weapon name alone, so a suppressor is not heard. A new log count will show the cause of the remaining cases.
- **Exactly what a plane does while its pilot is paused** is not known yet.

## 0.20.0 (Vice Link) — Server Browser, encrypted connection, crash fixes, server owners

**Everyone in a session needs 0.20.0.** The connection is now encrypted, so older versions cannot join; they are told to update.

**Coming from 0.17.1?** This release also includes everything in 0.19.0 and 0.19.1 (below).

✔ = tested in game by the Vice Link team on 0.20.0. Lines without it are built and covered by automated tests; send us your logs (`/sendlogs`) if something is wrong.

### Highlights
- **A new Server Browser:** live ping (older servers too), quick filters, search, Favourites, Quick Join, servers on your own network, and you can use it while you play. ✔
- **Encrypted connection and server keys:** nobody on the way can read or change passwords, chat or game traffic, and a fake server is refused, even on your first visit.
- **Crash fixes** from testers' logs, and every wait or retry now has a limit instead of freezing the game.
- **For server owners:** server rules, Scripting API 1, staff roles and console tabs, bans and reports, up to 200 players, easy setup on Linux and Windows, and a signed `update`.
- **Co-op (Experimental):** pick Jason, Lucia or your own character from the menu; Story Saves and Sessions. ✔
- **New menus and console:** Online, Co-op Story and Me; every console tab drawn as one terminal; a smooth mouse; a new money display. ✔
- Also: Tune works on every slot, with slot names, Stock and Factory Look.

### Server Browser
- **One list, two panes:** the servers on the left, everything about the selected one on the right. **Enter** joins, **Right** copies its link or address, **Left** (or the star) adds a favourite. ✔
- **Quick chips:** Has space, My version, No password, Under 80 ms. **Search** by server name, player name or tag. **Sort** from the toolbar (ping or players). ✔
- **Favourites and Recent**, saved in `mp.ini`. ✔
- **Quick Join** picks the nearest server you can join and says why. ✔
- **Real ping** for every server, tunnel servers too. **Servers still on an older version now show their ping** as well (they answer in their own protocol). ✔
- **On my network:** servers on your LAN or VPN show up by themselves. **Your own server shows once** (no double rows). ✔
- **Use it while you play:** the browser is a card on the in-game home page. Your server's row says **You are here**. Picking another server asks "Leave … and join …?" first; if you are the host, it warns that your server stops for everyone. ✔
- **Badges:** green joins; yellow joins, but says what will not work; red cannot join and says why (version, full, banned, password, account).
- **Server details:** description, tags, version, players and **peak players today**, uptime, PvP, world, connection, who is playing, mods, website. A full server shows "Full" once.
- **Status line** with servers up and players online; refreshes every 30 s.
- A locked server asks for its password before you join (hidden as you type, never saved).
- **What's new:** a news panel from the server list, with this version's notes when there is no news.

### Safety
- **The connection is encrypted** (X25519 + ChaCha20-Poly1305): nobody on the way can read or change passwords, chat or game traffic. Movement keeps its full detail.
- **Your game remembers each server's key** and refuses a server whose key changed (a fake server). Servers in the list publish their key, so this works on the first visit too.
- **The in-game host is known by a secret key**, never by name: a player with the same name cannot act as the owner.
- **Your saved sign-in (`account.dat`) is protected by Windows** for your user account.
- **Logs never hold IP addresses or your Windows user name.**

### Crash fixes
- **A refused car or person model no longer closes the game.** The game's own model request stops the game when its queue is full; Vice Link now asks the same way without that stop, and tries again later. *Thanks to csorby for the report.*
- **Two host crashes in Co-op are fixed:** reading a person or a car the game was removing. Vice Link now checks the game's own records first and skips anything being removed. *Thanks to ydior1337 for the report.*
- **Cars are not deleted with someone inside**, and an old character body is removed a few seconds after control comes back.
- **Every wait and retry has a limit** and gives up with the reason in the log, instead of trying forever or freezing.
- **The crash log is written only for a real crash**, not for errors the game handles itself.

### Fixes from testers' logs
- People around a Co-op area owner no longer vanish and come back each time the owner opens the pause menu. *Thanks to ydior1337 for the report.*
- Kill-feed weapon icons now show under VODKA. *Thanks to ydior1337 for the report.*

### For server owners
- **Roles:** Owner, Admin, Moderator, Helper, with permissions the owner can change (`staff.txt`). Bans with a length, a reason and undo; `/report` to staff; an audit log of every staff action. Every player gets a number (`17` or `No.17`) that commands accept.
- **Owner controls:** `restart`, `shutdown`, `cancel`, `status`, and `mods on|off <name>`, from the server console or in game. The server saves everything and makes a backup first; under Docker, systemd or the Windows setup it comes back by itself after `restart`.
- **Private servers:** a join password, or **server accounts** (the server's own names and passwords, stored with Argon2id), with a whitelist or join requests.
- **Server rules** (`rules.txt`): players see them on first join (and after a change) and press **I Agree**.
- **Server scripts** (WebAssembly) for your own game modes, in a sandbox with limits.
- **`update`:** the server downloads the newest release, checks our signature, backs up, and restarts. Rolls back if the new version fails its check.
- **Your page in the list:** description, tags, website, icon, needed mods, and the peak player count of the day.
- **Up to 200 players** on a strong machine: the owner sets `max_players`. How many a machine holds depends on its cores, its network and crowds; measure yours with the load test (`--remote` works from your PC against your own server). Our own small VPS is the low end: one of its 2 cores held 50 players spread over the map smoothly ([docs/LOADTEST.md](docs/LOADTEST.md)).
- **Easy setup:** one command on Linux, a setup script on Windows. See [docs/HOSTING.md](docs/HOSTING.md).
- **Linux fix:** IPv4 players on a Linux server now match IP bans written by hand and the per-address limits. The Docker image builds again.
- **Private reports:** `sendlogs` (console) and `/sendlogs` (game) make an encrypted file only the Vice Link team can open; send it anywhere.

### For script makers
- **Scripting API 1** (the first): events, chat, money, teleport, kick, timers, saved data. Scripts write `api = 1` in their manifest; a server too old for a script says "update the server" instead of an error.
- **The promise:** nothing is forced and nothing is taken away. A server may stay on an older version; a script for API 1 keeps running on every later server. Each API change is listed here and in [docs/SCRIPTING.md](docs/SCRIPTING.md#updates-and-compatibility).
- **The safety rule:** server code runs only on the server; players receive data, never code. Money and things a script gives live on the server.

### Staff tools in the console
- Tabs: **Console, Players, Server, Report** for everyone; **Moderation, Bans, Staff, Rules, Logs** for staff, each only with its permission.
- Mute, invisible (your position is not sent), go next to a player hidden, player info.
- `/connect <address>`, `/disconnect`, `/reconnect`, `/rules`.

### Co-op (Experimental)
- **Who plays whom:** everyone sees who plays Jason, Lucia or their own character. Pick from the menu: your own character, back to your story character, or **Jason ↔ Lucia** (Vice Link gives you the other one's body; on a mission, or if that fails, the game's character wheel is used). Two or more players may play the same story character. ✔
- **Me → Story Saves:** your story saves by mission, slot and age. Back one up to `mods\ViceLink\save-backups\`; put one back only with the game closed. ✔
- **Me → Sessions:** your last 30 sessions (server, when, how long, how many players you met), kept only on your PC. ✔
- **Players on the same mission are told when one game's copy of it ends.** Each game runs its own copy, so a mission counts in your story only when you finish it in yours. See [docs/COOP.md](docs/COOP.md#does-a-mission-count-for-everyone).

### Menus and screen
- **New home pages:** Online, Co-op Story and Me, with the game's own cards inside each. Console and Scoreboard sit on top of Players. Long card names get smaller before they are cut.
- **Console as a terminal:** every tab (Console, Players, Server, Report, the staff tabs and a player's page) is drawn inside the console, with the newest lines under it. Up/Down walk your command history, **Tab** completes a command, **PgUp/PgDn** or the wheel scroll, Left/Right on an empty line switch tabs. ✔
- **Smooth menu mouse:** the pointer moves every frame and keeps small movements, so it no longer jumps or drifts at high resolutions. ✔
- **New money display:** Vice-style digits under the game's own HUD, easy to read on a bright sky. It shows when the money or the weapon in your hand changes, with the change next to it, then fades. ✔
- **Waypoint pin:** your map waypoint shows as a gold pin with its distance.
- **Nameplates show armour** next to health (PvP on).
- **Staff announcements** (`/announce`) show as a large card at the top.
- The footer's **Change** hint shows its arrows (they showed as question marks).

### Tools
- **A car from Tools stands on the ground** under you, at the height of its wheels, instead of dropping from the air. ✔
- Weapons from Tools come with full ammo.
- Taking many weapons no longer makes the game drop and swap the weapon in your hand again and again.

### Tune (Tools page)
- **Every slot works.** Half the Tune page did nothing before: Vice Link read at most 64 fitted parts, and many cars have more. It now reads up to 256. *New in this release.*
- **Slot names** from the game (livery, colours, wear and more); slots the game gives no name are under **More Parts**. *New in this release.*
- **Stock** on every slot puts back what the car had at first. *New in this release.*
- **Factory Look:** the paint and part sets the car's maker built in. *New in this release.*
- **Save This Car keeps every part** (up to 256), and a saved car gets its parts fitted again after it spawns. *New in this release.*
- The Tune list itself (many slots, parts that fit) was played in an earlier 0.20.0 build. ✔

### Logs
- Every problem has a code (for example `VL-NET-003`), listed in [docs/LOG_CODES.md](docs/LOG_CODES.md).
- The last 5 runs are kept (`ViceLink.1.log` is the run before), with a summary at the end of each session.
- A hang watcher writes where the game got stuck.

### Cutscene study (for testers)
- While a mission cutscene plays, the log notes its time and speed. `/cutscene dump`, `/cutscene rate`, `/cutscene pause` help us learn how to show the same cutscene to every player. `/cutscene off` turns it off.

---

## 0.19.1 (Vice Link, pre-release for testing) — fixes only

Fixes on top of 0.19.0, from a tester's logs. Everything new in 0.19.0 (below) is in it too. Plays with 0.19.0.

### Fixes from a tester's logs (Co-op and hosting)
- **Two players can both be Jason (or both Lucia).** Chapter 1 has only Jason, and each player's save needs its own Jason to go on. Before, the second Jason was put in their own character and kicked after 2 minutes. Now nobody is kicked or made to change body: the second one is told once, and pointed to the free character if their story can switch. *Thanks to LimeColobus.*
- **Weapons no longer vanish and come back every few seconds** for a story player in Co-op. The server used to push them into their own character (none saved), then the game put the story character back. *Thanks to LimeColobus.*
- **Hosting again right away now tells the new server your story.** Before, a quick re-host left the server without it, so it could treat a player as "only Jason" by mistake. *Thanks to LimeColobus.*
- **"Could not host on UDP port 27460" no longer blocks hosting by link.** When something still holds that port, the server takes a free one (friends join through the tunnel, so the port does not matter to them). *Thanks to LimeColobus.*
- **Cloudflare's "429" now says what to do:** too many tunnels were asked for in a short time, so wait a minute, then host again (hosting again at once only makes it worse). *Thanks to LimeColobus.*
- **A friend's car no longer vanishes while their game is paused** (a Co-op cutscene wait, up to 60 s). Before, the car was removed after 10 s and the friend was taken out of it and hidden. *Thanks to LimeColobus.*
- **Nothing from the server is lost after a long pause any more.** While the game stood still (pause menu, a long wait), one ping a second filled the message queue in about 4 minutes; after that, zone changes, chat and Co-op messages were dropped without a word, so shared people stopped working until the next zone change. *Thanks to LimeColobus.*
- **One mission car for everyone.** In Co-op each game runs its own copy of a story mission, so a mission's car, boat, plane or helicopter was there twice. Now the area owner's mission car is the one everyone sees: a player on the same mission hides their own (it stays alive, placed on the shared one, so their mission still works), and when the shared one is wrecked, theirs is wrecked too and their mission goes on. *Thanks to LimeColobus.*

---

## 0.19.0 (Vice Link, pre-release for testing) — not the official release yet

This pre-release holds everything since 0.17.1 (0.18.0 was never released on its own, so its notes below are part of it). Please test it and send your logs before the official release.

### New: Tools menu (weapons, cars, waypoint)
A **Tools** page in the menu, on servers whose host allows it (**Free Tools** in Host Rules, `free_tools = true` in `server.ini`, on by default).
- **Teleport to Waypoint:** set a waypoint on the map, choose it, and you go up into the sky, the place loads, and you come down on the ground there. Works in a car you drive too.
- **Weapons:** every weapon by group (pistols, rifles, shotguns, melee...), a whole group at once, or every weapon. **Save My Loadout** keeps the weapons you carry now; **Load Saved Loadout** gives them back any time, on any server.
- **Cars:** spawn any of 291 cars, bikes, boats and aircraft, sorted by type; you sit in it at once. **Save This Car** keeps the model, paint and every part; **My Saved Cars** brings it back exactly. **Repair This Car** fixes it. **Tune This Car** changes paint, wheels and every other part slot by slot.
- Your saved loadout and saved cars follow your **account**: signed in with Fluxer, they come back on any PC (the newest copy wins, as for your character). All 12 saved cars with every part fit (the server list now takes 20 KB per profile).
- A waypoint now shows on screen as a marker with its distance (with name tags on).

### Sky camera everywhere
- The sky view now plays when you join or leave **every** server, Co-op too (before: only with Empty World).
- A teleport farther than 300 m (to a player, to the waypoint) goes through the sky: the camera rises, you are moved while it is up, the new place loads, and the camera comes down. No more landing in an empty, unloaded world.

### Zones: less data for far players
- Players outside your zone (more than 1 km away) are sent only every 2.5 seconds, enough for their map blip. Most of the network now goes to the players near you (`relay_zone_m` in `server.ini`).
- A player farther than 600 m gets no body in your game until they come closer: less loading and smoother play.

### Shared hits on cars
- Your bullets on another player's car (or a shared street car) now damage the real car in its owner's game, and everyone sees the new damage. Explosions and crashes still count only in the owner's game.

### 1v1 duels, smoother
- Both players start every round at full health.
- A death during the 3-2-1 no longer counts as a point.
- The 3-2-1 freeze can no longer end early after a duel teleport.
- After a death you come back facing your opponent.
- A duel with the server's weapon set takes those weapons back at the end: you leave with what you brought.
- A duel gather never uses the sky (it would still be up at FIGHT).

### Menu
- **Host Rules** is hidden when you join someone else's server (it only applies to the server you host).
- The new Tools page is hidden on servers that do not allow it.

### Under the hood
- Everyone in a session needs 0.19.0.
- Car list from the open-source VISE project (MIT licence).

---

## 0.18.0 (Vice Link, test build) — not published

### Shared people and cars (online and Co-op)
Players in the same area now see the same people and the same street cars. The player who owns the area (the server picks one, as before) shares them; everyone near them sees copies.
- **People in full:** how they walk and run, the clothes they wear, the weapon in their hand, where they aim, their shots, falls and deaths, and the car seat they sit in. Up to 24 people within 120 m.
- **Street cars:** driven and parked cars around the area owner, up to 16 within 150 m, with their colours and parts. The people inside sit in them on every screen. Get in and drive one: it becomes yours, as with any player's car.
- **Hits count:** your shots on a shared person hurt the real one in the owner's game (and can kill it). A person who shoots you in the owner's game hurts you on your screen too.
- **Co-op story missions:** the mission's people (enemies and crew) are shared with every player in the area, so the helpers who did not start the mission see and fight the same enemies. A player who runs the same mission in their own game keeps their own mission people.
- Near another player, your own people and street cars are hidden while theirs are shown, so nobody is seen twice.
- On a normal server the host turns it on with the **Shared NPCs** setting (`npc_sync = true` in `server.ini`), as before. A Co-op server always has it.

### Under the hood
- Everyone in a session needs 0.18.0 for shared people and cars; an older mod keeps its own people.
- New messages: a person's full state, their clothes, hits on shared people, hits from shared people, and the release of a shared car.

---

## 0.17.1 (Vice Link, test build) — 2026-12-14

### Co-op (Experimental): early chapters with only Jason
- **Fixed:** in chapter 1 the story has only Jason, so a second player was told "X plays Jason, pick another character" and removed after 2 minutes. Now one player is Jason and the others **help with their own characters**: the mod puts them in their Profile character at once, without a kick.
- A second Jason or Lucia whose story can already switch characters gets 60 seconds to switch to the free one with the character wheel; otherwise they help with their own character.
- Helpers wait during story cutscenes and are brought next to Jason afterwards, as before.
- Save a character in **Profile** before you join as a helper, so the mod can put you in it.
- The Co-op log now writes which other story character your save can switch to.

### Under the hood
- Everyone in a session needs 0.17.1.

---

## 0.17.0 (Vice Link, test build) — 2026-12-14

### New: Co-op story mode (Experimental)
Play the GTA VI story together: one player is Jason, one is Lucia, and up to 4 friends join them. **This mode is experimental:** read [docs/COOP.md](docs/COOP.md) · [العربية](docs/COOP.ar.md) before you play.
- **Host it:** tick **Co-op** on the Host page (or `coop = true` in `server.ini`). The server list now shows **Co-op** next to the server's name. A Co-op server holds **6 players** at most.
- **The story world stays:** police, random events, trains and traffic work as in the story; no empty world, no mission lock.
- **Jason and Lucia, one player each:** the first player on each character keeps it. A second one is warned, then removed after two minutes.
- **Shared missions:** the player on a mission owns the area, and its people (enemies included) are shared with the players near them.
- **Cutscenes start together:** the first player who reaches a cutscene waits on its first frame until the other reaches it, then it plays for both (60 s at most).
- **Mission buttons together:** a door, a window, knocking or hitting starts a short scene. The first player waits there until the other does the same, then it plays for both.
- **Skip by vote:** pressing the game's skip button is a vote. The cutscene is skipped when everyone in it presses skip.
- **Dialogue choices by vote:** when you lock on to someone and choose (talk, insult, accept, decline...), your choice is a vote. The most chosen option is played for everyone; a tie goes to the first choice.
- **Players who are not Jason or Lucia** are told to wait during a story cutscene, then brought next to the story players if they are more than 5 m away.
- **No double Jason or Lucia:** in a mission, the player is the one you see; in a cutscene, the story's own character plays its part and the players are hidden. When a mission seats the story's own character in a player's seat, it is shown there instead of fighting the player for the seat.
- Each Co-op session writes its own log, `mods\ViceLink\ViceLink-coop-<date>_<time>.log` (chat text is never written).

### Everyone, Co-op or not
- **Fixed:** a player who opens the pause menu (ESC) no longer disappears for the others after 8 seconds. They stay where they are with **(paused)** next to their name.
- **Fixed:** a dropped weapon could be refused by the server minutes later (it was matched with another player's weapon).
- **Fixed:** a weapon someone else picked up stayed on the ground on its owner's screen.
- **Fixed:** a weapon the server removed after 10 minutes was treated as taken, and could be taken out of your hand.
- **Fixed:** a player's copy walked to the car for 6 seconds while its owner was already sitting in it.
- **Fixed:** a car copy blew up when its owner's game only said "wrecked" (a sound jet ski blew up for the other player). Now it blows up only when the owner's car is really destroyed.
- **Fixed:** a car door opening again and again when a player's copy kept being put back in its seat.
- New log lines for the next round of fixes: shots per player every 30 s, the server's reason when it refuses a dropped weapon, and more.

### Under the hood
- Everyone in a session needs 0.17.0.
- The server list service stores the Co-op flag (already live).

---

## 0.16.0 (Vice Link, test build) — 2026-12-13

### Weapons stay in your hand
- **Fixed:** a weapon no longer falls out of your hand a moment after you take it out, aiming or not.
- **Fixed:** other players no longer keep losing and taking out their weapon again on your screen.
- Weapon attachments are no longer shared with other players or put back on weapons the server returns: the only way the game gives to read them is what made the weapon fall. Attachments already saved on a server stay saved.

### Under the hood
- Everyone in a session needs 0.16.0.

---

## 0.15.0 (Vice Link, test build) — 2026-12-13

### Weapons: only real drops
- **Fixed:** picking up a weapon for a full slot, or changing weapons, no longer "drops" the weapon you had. A weapon counts as dropped only when a real weapon appears on the ground next to you.
- The name of a dropped weapon now shows **above the weapon itself**, and `[E]` appears only when you are close enough to take it.
- No more duplicated weapons: the server refuses to drop a weapon you don't have, and if someone takes your dropped weapon first, it is taken off you even if you pick it up late.
- **Your weapons stay after you die:** they come back, with their attachments, a few seconds after you respawn.
- Other players' copies now also lose the weapons their owner no longer carries.
- All attachments of a weapon are kept (up to 40), not only the first 15.
- The server saves the economy safely, so a crash can't leave a broken `economy.txt`.

### Smoother players and cars
- Other players are shown about **100–150 ms** behind instead of up to 400 ms. Standing still no longer makes the delay grow.
- After a short network stall, players and cars no longer replay old movement in a rush: only the newest state of each player and car is sent.
- A player far away gets fewer updates (full rate within 60 m, less further out), so busy servers use less bandwidth. Nobody disappears: map blips keep moving.
- Swapping drivers no longer makes the car jump between players.
- Fixed: a player you stayed far from for about 18 minutes could freeze in place.

### A server that stays on
- **Server update countdown:** before an update, every player sees a banner at the top of the screen with the reason and a countdown. When it reaches zero the server restarts, the banner shows "Restarting…" then "Reconnecting…", and players who joined come back by themselves.
- Admin commands `update-notice <seconds> <reason>` and `update-cancel` (console or `/` in chat).
- The server keeps the same identity in the server list across restarts (`server.id`).
- Daily log files (kept 14 days, `log_days` in `server.ini`), a full console (`say`, `who`, `invite`, `save`, `backup`, `help`...), and a clean shutdown that saves everything.
- Linux: the server now reaches the server list over https, and comes with Docker, systemd and deploy scripts that build first, back up, switch, and roll back if the new version fails.
- New guide for running your own always-on server: [docs/HOSTING.md](docs/HOSTING.md) · [العربية](docs/HOSTING.ar.md).

### New look
- Every menu and overlay is redrawn: rounded glass panels, soft shadows, clearer text, switches and key hints.
- Server Browser: one card per server with version, region, players, ping and signal bars.
- New status pill, notifications, death card, scoreboard and 1v1 screens.

### Under the hood
- Everyone in a session needs 0.15.0.
- The `[smooth]` log line now shows the playback delay, clock offset and how the other player was moving.

---

## 0.14.0 (Vice Link, test build) — 2026-12-13

### Joining and leaving: the sky camera
- **Host** and **Join** now lift the camera into the sky like the game's own character switch. Up there the world is cleared and your MP character is put on, then the camera comes down. Nobody sees cars vanish in front of them.
- **Leave** does the same the other way: the story world, the traffic and your story character come back while the camera is up.
- The camera can't get stuck: leaving while it is still up brings it down by itself, and a 40 s limit stops it in any case.

### A really empty world (Empty World)
- **Moving traffic is stopped where the game makes it**, not only removed afterwards: the game's street car spawners are asked to make no random cars during a session. Everything goes back to normal when you leave.
- New cars far from you are removed the first time they are seen. Cars near you still get a short wait, so nothing pops out in front of you.
- **Police cars, ambulances and fire trucks** and their crews are never removed, like trains.
- **Light World** now also clears people who just walk the street, but keeps shop staff, people doing something (sitting, working, talking) and gangs.
- The world clearing works without a distance limit for the whole session.

### Money and weapons saved on the server
- **Every player has money** (cash and bank) and **their weapons with attachments**, saved by the server in `economy.txt` next to `server.ini`. The key is your verified Fluxer account (or your name on servers that check no accounts).
- When you join, your saved weapons come back and you see your money next to your name in **Players**.
- Chat: `/money`, `/pay <player> <amount>`, `/deposit <amount>`, `/withdraw <amount>`.
- Server admins: `/give <player> cash|bank <amount>`, `/give <player> weapon <name>`, `/take ...`, `/inv <player>`.
- **Attachments** (scopes, silencers, grips...) of the weapon in your hand are sent, so other players' copies carry them too.
- **Dropped weapons are shared:** drop a weapon and everyone near sees its name where it lies. The first one to press **E** next to it gets it. If someone takes it before you pick yours back up, the copy in your hands is taken off, so weapons are never duplicated.

### Looks
- New server status pill: rounded, with players, signal, ping, HOST or PLAYER and the session clock.
- **Icons everywhere:** the mod builds its own icons from your game files the first time it starts (about 0.1 s): 106 weapon pictures, menu icons and kill causes. Nothing from the game is shipped.
- The `↑ ↓ Move` hint is gone from the bottom of the menu.
- Menu sounds no longer pile up.

### Your privacy in the log
- The log no longer contains your friend key, your friends list, the join password, the last server's address or your own address when you copy a host link. You can share `ViceLink.log` safely.

### Under the hood
- Everyone in a session needs 0.14.0.
- The log now explains where the remaining street cars come from (counts by spawner and by population type), and which people on foot are kept and why.
- Thanks to **SparkIV** (GPL-3): the icon readers are ports of its code.

---

## 0.13.0 (Vice Link, test build) — 2026-12-13

### Your account
- **Your character follows your account.** While signed in with Fluxer, your character, its look and your saved characters go to your online profile together with your stats. Sign in on another PC, or after a reinstall, and they come back.
- The online copy is read once per sign-in, **before** anything is sent, so an old copy on one PC never overwrites a newer one. The newest character wins; stats are merged and keep the larger count of each.

### Fixes from the test session
- **Stuck in a car:** a player's copy is taken out of the car if it was left sitting there while the player walks.
- **Getting in:** the copy starts its get-in animation as soon as the player starts getting in, and a passenger walks into the seat with the game's animation instead of popping in.
- **Cars of other players** can no longer be wrecked on your screen only: their copies take no damage on your side. When the owner's car really is wrecked, it is wrecked for everyone.
- **Damage between players:**
  - Hits go through the game's own damage, so there is blood and a hit reaction (before, only the health bar moved).
  - Players hurt each other **by default** (`players_hurt_each_other`).
  - One hit can take at most 40% of your health, so a kill always takes at least three hits.
- **Fists and melee land:** the copy no longer loses its collision at close range during a fist fight.
- **No slow motion** in a session: not on death, not in focus mode, not in hard car crashes.
- **Trying a character in the picker** and then closing the menu keeps it (only Cancel goes back).
- **Story companions** (Jason or Lucia following you) are hidden during a session and come back after it. They are never deleted.
- **Phone calls** from the game's contacts no longer ring during a session.
- **Shots from a car window** start at the copy's real gun, so they sound right.
- **Aiming:** copies aim at what your crosshair really hits (ground, walls, cars), not at a point behind it.
- **The `G` button** shows only when you really look at a player (the game's own line of sight must hit them), at the bottom right like the game's own button hints.
- **Copy Link without the tunnel** gives the same public address the server list shows, with a clear note when the port must be opened on the router.

### Looks
- The server status (ping, players, host) is now a calm glass panel at the top centre.
- The server list shows each server's version: green when it matches yours, red when it doesn't.

### Settings
- **Shared NPCs** (`shared_people`) are now on by default.

### Under the hood
- Everyone in a session needs 0.13.0.
- The log now says why a hit was ignored.
- Tests that shared global state no longer fail at random.

---

## 0.12.0 (Vice Link, test build) — 2026-12-13

### Fixes
- **Trains:** the world clearing never removes train engines or carriages any more. Removing parts of a train made the game send new trains onto the remains, so they piled up and crashed into each other.
- **Nothing vanishes in front of you:** traffic and people are only removed where the camera can't show them (behind you, or farther than 350 m). The clearing area grows from 150 m to 400 m, so it still keeps up with fast cars. This also stops police cars from appearing and vanishing.

### New
- **`trains` setting** (`mp.ini` `[sync]`, default `true`): `false` = no random trains while in a session. Normal trains come back when the session ends.

### Under the hood
- Everyone in a session needs 0.12.0.
- The 30-second world log also counts what was left alone because it was in view, and train checks.

---

## 0.11.0 (Vice Link, test build) — 2026-12-13

### Fixes
- **Drive-by pose:** a player shooting or aiming from a car now leans out of the window on the other screen and points where they aim. Aiming from a car is now sent (it was only sent on foot), and the copy uses the game's own seated-aim task, which fires nothing: the mirrored shots stay harmless. When the player stops, the copy sits back in its seat.

### Under the hood
- Same protocol as 0.10.0 (4): 0.10.0 and 0.11.0 play together, but both players need 0.11.0 to see the lean-out.

## 0.10.0 (Vice Link, test build) — 2026-12-13

### Fixes
- **Weapons in hand:** a copy now takes the weapon through the same game call your own character uses, and it is only counted as held once the game confirms it. Before, copies kept a gun after the player put it away, or were re-equipped every half second (which also cut punches short).
- **Gun in the right place:** while a player holds a weapon, their copy moves with the game's own animations, so the gun sits in the hand instead of floating beside it.
- **Weapons on the back:** each player's carried weapons are sent to the others, and the copy gets them too, so holstered guns show on the body.
- **Shots and their sound:** the real number of shots (from the ammo in the clip) is sent, so the copy fires exactly as many rounds as the player, in the same rhythm. No more doubled or machine-gun-like sounds from a pistol.
- **Aim:** where you really aim (your camera, or the player you look at) is sent, so the copy points and fires there, not straight ahead.
- **Drive-by:** shots fired from a car now show on the other screen (they were dropped before), toward where the shooter aims.
- **Getting out of a car:** the copy plays the game's own get-out animation instead of popping out. A cancelled entry now stops the copy (it kept climbing in while walking away), changing seats in the same car is instant instead of a 6 s get-in from inside, and a copy is never left sitting in the car.
- **Fist fights:** punches are detected through the game (the melee state was never read, so it never reached the other player), a hit is credited by the game's own record of who hurt whom, and a hard punch knocks the victim down for a moment.
- **Hair, face and eyes:** hair, hair colour, head, eyes, brows, lashes, teeth and body are now sent, so a copy looks like the real player instead of the random face it spawned with.
- **No story character at the start:** while your own body loads, neither your state nor the story character's clothes are sent (others saw the wrong model for about 1.7 s).
- **Weather on death:** when a player died and the game restarted at the hospital, it moved the clock and changed the weather for everyone. That jump is now undone and not shared.
- **Smoother movement:** the aim state no longer flickers on and off between shots, a short network stutter holds the last pose instead of switching animations, and the playback delay changes gradually instead of freezing or skipping the copy.

### Under the hood
- The protocol version is now 4: **0.10.0 only plays with 0.10.0**, and older servers are not listed.

### Known limits
- A copy shooting from a car fires its bullets but does not lean out of the window (the game has no call for that pose that we could find yet).

## 0.9.0 (Vice Link, test build) — 2026-12-13

### Fixes
- **A player's game no longer closes after a while near shared NPCs.** The copies of other players' NPCs asked the game for too many different models; when its request slots ran out the game shut itself down. Copies now come one at a time (one every 0.3 s), use at most 6 different models, and at most 2 models load at once.
- **Shared NPCs are off by default again** while they are tested. The setting is now called `shared_npcs` (in `mp.ini` and `server.ini`); the old `npc_sync = true` from 0.8.0 no longer turns them on. Turn them on in Host Rules → Shared NPCs.
- **Smoother movement on busy connections:** NPC updates are skipped when the outgoing queue is half full, so player movement is never pushed out by them.
- **Invite sounds:** game sounds are played with a script owner so they are heard; a sound waiting more than 1.5 s is dropped instead of piling up, and the menu no longer freezes on it.
- **Cars:** another player's copy now plays the real get-in animation from up to 10 m (was 6 m) and gets 6 s to finish (was 3 s, which cut the animation short). A copy the game no longer has in its seat is seated again, so it no longer stands in a moving car.

- **Shots:** a pistol, revolver, shotgun or sniper fires once per trigger pull on the other screen (one pull used to become two shots and a doubled sound). Automatic weapons repeat only while the trigger is held past 0.15 s. Shots now play when the copy's movement reaches them, not when the packet arrives, so they no longer come in bursts.
- **Weapons:** after a copy is given a weapon, what it really holds is checked 0.5 s later (was 3 s), so a wrong weapon is fixed sooner.
- **Respawn and character change:** while you step from one body to the next (about 0.1-0.2 s), your state is not sent. Before, the others saw the story character for a moment: two model swaps, and the copy lost its looks and weapon each time.
- **Looks log:** each looks send now lists the items sent and the base-body parts that are not sent, to find why hair can look different on the other screen.

### Under the hood
- Internal parts are renamed to `vicelink-*` (crates, folders, deploy files). The network magic is now `VLMP`, so **0.9.0 only plays with 0.9.0**: everyone updates together. The server settings file is now `vicelink-mp-server.ini`.

### Known limits
- Weapons on the back are not shown on other players yet (only the weapon in hand is sent).
- Bullets from other players fly toward where they face, not the exact point they aim at.

### New look
- **Teleport requests** show a card with Accept / Decline on your duel keys, like a duel invite; it disappears after 20 s.
- **Who is talking:** names on the right side of the screen with a headset icon, no dark box; you are shown too while you talk.
- **Player joined / left:** its own card at the top with an icon, instead of a line in the notifications.
- **About** shows the version and short help; technical lines (paths, hook owner, position) stay in the log only.
- **Chat:** quick messages are one row — pick with Left/Right, then "Send quick message".
- **Move menu** (Settings → Screen): the arrows move the menu live, Enter keeps it, Esc undoes. Replaces the X / Y offset lists.

---

## 0.8.0 (Vice Link, test build) — 2026-12-13

### Fixes
- **Choosing a character no longer closes the game.** The switch asked the game for the player number from a place where that call crashes (it needs a script thread). The local player is always number 0, so the mod uses that now.
- **Server list address:** the list moved to `https://vicelink.vicelink-mp.workers.dev`. An `mp.ini` with an old default address moves to the new one by itself; a custom address is kept.

### Shared NPCs on by default
- `npc_sync` is now on for new players and new servers. Turn it off in Host Rules → Shared NPCs, or `npc_sync = false` in `server.ini`.

### New menus
- **Home page:** cards with the game's own icons and one line under each name. Arrow keys move in all four directions. Players, Scoreboard, Chat and Leave show as cards while you are in a session.
- **Key bar** at the bottom of every page: the key and what it does right now (Open, Switch, Join, Try on...).
- **Character:** Enter tries a character on; Enter again on the same one keeps it. The tried one is marked, and Keep / Cancel have icons.
- **Settings, Host Rules and Account** are split into titled sections (You, Keys, Sound, Screen · Fights, World, Voice, Your Server · Fluxer, Your Stats), each row with an icon. "Host Settings" is now called "Host Rules". Saved settings are unchanged.
- **Server list:** names in normal case, the host with an icon, "IP hidden" for tunnel servers, and a bar under the player count that shows how full it is.
- **Voice:** a headset icon next to "Talking" and "... is talking".
- The UI icons come from your own game files, like the weapon icons (`icons.rgba`, not shipped). Without it the menus work the same, just without icons.

### Testing help
- The log now follows each invite-sound test for 3 s (`[sound] slot ...` lines), to find why some game sounds stay silent.

---

## 0.7.0 (Vice Link, test build) — 2026-12-12

### New name: Vice Link
- The mod's new name and look. Its banner is at the top of every menu page and of the README (`docs/brand/vice-link-banner.png`), and is drawn by code: `make_banner.py`.
- The menu uses the banner's colors: night purple, a pink selection bar and cyan accents.
- Names shown to players and server owners changed:
  - the menu, `mp.ini`, the server name, its messages and `server.ini`;
  - the UPnP entry.
- **The files are renamed too:**
  - `ViceLink.dll` with its folder `ViceLink\`;
  - `vicelink-server.exe` and `vicelink-master.exe`.
  - If both DLLs were loaded in the same session, Vice Link stays off until the next start, so the two never fight over the game. Delete the old DLL first and this never happens.
- Server owners: `server.ini` and `bans.txt` keep working as they are.

### 1v1 duels
- **Challenge:** aim at a player and press **G** (`interact_key`) to open their page, then pick "Challenge to 1v1". Or type `/duel <player>` (also `/1v1`). Aiming picks the player under the crosshair, never just the nearest one, so a crowd is no problem.
- **Invite card:** it plays a chime and shows a 20 s bar. Press **Y** to accept or **X** to decline (`duel_accept_key`, `duel_decline_key`), or type `/accept` or `/deny`. N stays voice.
- **Start:**
  - If the two of you are far apart, the invited player is brought to the challenger.
  - Both are held still for a 3-2-1-FIGHT countdown in big neon block letters.
  - **Weapons:** by default each player fights with the weapons they carry, with endless ammo; nothing is given or taken. The host can pick **Duel Set** instead (Host Settings → 1v1 Duel Settings → Weapons, or `duel_weapons = set` in `server.ini`): both get the same weapons (`duel_loadout`; default Girardi ES9, Wortham W-10, Duke 556, Girardi AZ1200) and other weapons can't be taken out. The duel set stays in your inventory afterwards.
  - The log lists how many weapons you carried before and after a duel, and which ones the duel added (`[duel] over: ... added by the duel: [...]`), to help find a safe way to take them back later.
- **Rules:**
  - Duelists hurt only each other, even with PvP off, and nobody else can hurt them. The server checks this too.
  - The first to `duel_first_to` kills wins (default 10).
  - The arena is a circle of `duel_arena_m` (default 60 m). 10 s outside it or in a vehicle loses the duel.
  - After a death you come back inside the arena, away from your opponent, on ground someone stood on.
- **On screen:**
  - A score bar with both names, both scores and one light per kill.
  - At the end, a VICTORY or DEFEAT card with the score.
  - Everyone else gets a chat line with the result.
- `/forfeit` gives up. Leaving the server loses the duel.
- **Time limit:** 30 minutes by default (`duel_minutes`, 0 = none). When it runs out, the most kills wins; equal kills is a **DRAW**. The score bar shows the time left, red in the last minute.
- **1v1 Duel Settings** (Host Settings): kills to win (3 to 50), time limit (none to 120 min), arena size (40 to 200 m) and weapons (your own / duel set). Saved in `mp.ini`. While you host, a change goes to the server at once (`/duelrules <kills> <minutes> <arena> [own|set]`, host or admin only) and applies from the next duel; a running duel keeps its rules.
- **Keys:** `G`, `Y` and `X` can be changed in Settings (a key already in use swaps with it). They are kept from the game only while they mean something to the mod (the `[G] Name` hint, a waiting invite), and stay kept until you let go.
- **No hint through walls:** the `[G] Name` hint uses the game's own line-of-sight check (`HAS_ENTITY_CLEAR_LOS_TO_ENTITY`), five times a second. Each change is logged as `[aim] line of sight ...`.
- **Needs an MP character** (Profile). Jason and Lucia respawn through the game's hospital, which would end the duel.
- **Compatibility:** a new capability bit (`DUEL`). Old mods never get an invite, and old servers simply have no duels.

### Stereo voice
- Voices come from where people stand, left or right of your camera. A voice is never cut from one ear completely.

### Stats
- Your PvP kills and deaths and your 1v1 wins, losses and draws, on the **Account** page. Kept in `mods\ViceLink\stats.txt`; while signed in they go to your online profile at most once a minute (numbers only).

### Shared NPCs and zones (new, on by default)
- Players near each other see the **same people**: the player whose area it is (the zone owner) shares the people their game made around them, up to 48 within 200 m; the others hide their own people there and show the owner's.
- Zones: you join one within 250 m of its owner and leave at 350 m. About 7 KB/s for each player following a zone.
- On by default. The host can turn it off in **Host Settings → Shared NPCs** (from the next host) or with `npc_sync = false` in `server.ini` / `mp.ini`. Old mods and servers are unaffected (a new capability bit).
- With Light World (the default) the shared people are the ones Light World keeps: shopkeepers, gangs, people at work. Full Empty World has none to share.
- Jason and Lucia, players and copies are never touched. Every decision is logged as `[npc] ...`. Design: `docs/research/npc-sync/NOTES.md`.

### Invite sound from the game
- The 1v1 invite now plays one of the game's own UI sounds, made with the game's sound calls (`_AUDIO_SOUND_SET_CREATE` / `_SOUND_CREATE` / `_PLAY_FRONTEND`, handlers read in the exe).
- Their names aren't in the game files (numbers only), so **Settings → 1v1 Invite Sound** lists 17 sounds the game's own scripts play, plus the Vice Link chime. Picking one plays it at once; pick the one you like (`invite_sound` in `mp.ini`, default 1).
- If a game sound can't be made, the chime plays instead and the log says why (`[sound] ...`).

### Server list and accounts on Cloudflare
- The default list address is now Vice Link's own service (`https://vicelink.vicelink-mp.workers.dev`, the `cloud/` Worker). A saved copy of the old default address moves over by itself; any other address you set is kept.

- More log lines, so a problem can be understood from the log alone: `[stats]` (loaded, each +1, saved or not, online upload), `[keys]` (when G/Y/X are kept from the game and given back), `[voice]` (stereo output), `[duel]` (own or set weapons; the chime failing to play).
- The HUD corner and About show `Vice Link 0.7.0`.
- Tests: the memory-guard tests no longer fail now and then when run in parallel.

### Teleport in a vehicle
- **Driver:** the vehicle is teleported with you and everyone in it. It lands 5 m from the other player and is held for 2 s while the area loads.
- **Passenger:** a message says the driver can teleport the vehicle. Moving a car another player drives would fight the sync.

## 0.6.0 (modified version, test build, stages B–F) — 2026-12-12

Old mods and servers keep working: every new feature has its own capability bit (`SERVER_EXTRAS`, `VOICE`), so an older side never sees it.

### Chat and admins (server)
- **Commands:**
  - `/w <player> <text>` (whisper) and `/r` (reply)
  - `/me`
  - `/l` (nearby chat, `nearby_chat_m`, default 40 m)
  - `/players`
  - `/help`
- **Admins:**
  - `/login <password>` (`admin_password` in `server.ini`; three wrong tries means a kick)
  - `/kick`, `/ban`, `/unban` (`bans.txt`, by name and IP), `/announce`
- **Spawn points:** `spawn_points` in `server.ini`. You come back at the one nearest to where you died.
- **Fix:** coming back after a death now restores health. `SET_ENTITY_HEALTH` was refused because its "no source" argument was 0 (`Arg::NoEntity`).

### On screen
- **Notifications** in the top right: joins, leaves, kills, friends, whispers.
- **Death screen:** who killed you, with which weapon, and a countdown ring.
- **Scoreboard:** hold `~` (`scoreboard_key`).

### Teleport to a player (new)
- **How to start one:** Players → a player → **Teleport to Player**, or `/tp <player>`.
- **Server rule:** `teleport = off | ask | on` (default `ask`). With `ask`, the other player answers `/accept` or `/deny` within 30 s. Admins never need to ask.
- **What happens:** a blue loading card shows, and you are held still for 2 s while the area loads, then let go. It is refused while you are in a vehicle or down.

### Light World (new, default on)
- With Empty World on, **Keep Shops, Gangs & Parked Cars** (`light_world`) removes only:
  - moving traffic with its drivers;
  - new pedestrians walking the streets.
- **What stays:** shop and scenario people (gang spots are scenario places), parked cars, and the game's map icons.
- **Addresses checked in the game executable:**
  - wandering density is `0x06DD5888`, written by `_SET_WANDERING_PED_DENSITY_MULTIPLIER_THIS_FRAME`;
  - scenario density is `0x06DD588C`, which we leave alone.

### Proximity voice (new)
- **How to talk:** hold `N` (`voice_key`). Or turn **Open Mic** on, and then one press turns the mic on and the next turns it off (`voice_mode = hold | toggle`).
- **Range:** you hear players within `voice_range_m` (server, default 60 m). The volume falls off with distance.
- **Sound:** 16 kHz IMA ADPCM, about 66 kbit/s while talking and nothing while silent.
- **Microphone:** it opens only while you talk, so Windows' mic mark shows only then.
- **On screen:** "Talking" and "X is talking" indicators.
- **Settings:** `voice`, `voice_key`, `voice_mode`, `voice_volume`.

### Accounts and the server list on Cloudflare (new, `cloud/`)
- **One Worker with D1:**
  - The same server-list API as `master/`.
  - Fluxer sign-in.
  - One-use join tickets.
  - A small profile per player.
- **Setup:** see `cloud/README.md`. You create the Cloudflare account and the Fluxer app, and you keep the secrets.
- **In the mod:** an **Account** page in the menu, with "Sign in with Fluxer" (opens your browser). The token is kept in `account.dat`.
- **In the server:** a signed-in player shows as verified in `/players`. `accounts_url` in `server.ini` sets where accounts are checked.
- **Dedicated server:** it can now reach an `https://` server list (through WinHTTP).

### Not done in this build
- Zones and shared NPCs ("bubble" sync).
- Stereo panning of voices.
- Stats written to the online profile.

## 0.5.0 (modified version, test build, stage A) — 2026-12-12

### Your MP character (new)
- **Profile:** `GotTwoApplesMP\player_profile.ini` keeps your character (model and look) and up to 5 saved characters. Jason and Lucia are refused in the file, the menu and the code.
- **Picker on first connect:** connected without a character, the menu opens on **Choose Character** (6 categories, 1,400 people from Kerosene's list; each model is checked with the game first, so only models that exist are shown). Pick to try someone on (once per 2.5 s), **Confirm** to keep them. Closing the menu without a character opens it again.
- **Profile page** (main menu): your character, its status, its looks (Look 1..N, read from the game's outfit store), saved characters, and **Delete My Profile** (asks first).
- **How it works:** a body of your character is made where you stand, control moves into it (`_CHANGE_PLAYER_TO_PED`), and Jason/Lucia stay hidden 25 m under you (invisible, no collision, frozen, invincible): they are never deleted, so the story keeps working. Side, brawling style, the player health config, health and every weapon you carry go with you; four flags that block fighting are cleared.
- **After death:** 2.5 s after your body dies you come back as the same character, where you fell (no hospital). Leaving the session gives Jason/Lucia back where you stand.
- Your body and the hidden story character are excluded from Empty World.
- Everything is logged as `[character]` and `[profile]` in the mod log.
- If another mod (Kerosene "Become") puts you in a body, this one leaves it alone and says so in the log.

### Server
- `require_character = true` in `server.ini` (default false): a player still Jason or Lucia 2 minutes after joining is kicked with "Choose a character (Profile) to play on this server".

### Not done yet in this build
- Stages B to E (spawn points and death screen, scoreboard key, chat commands, notifications, vehicle doors/lights sync, server and accounts on Cloudflare, voice chat).
- Turning `require_character` on from the Host Settings page (server.ini only for now).

## 0.4.0 (modified version, test build) — 2026-12-12

From the 0.3.0 test logs, the game files (SparkIV) and the game executable.

### PvP and weapons
- **Every weapon the game has:** a table of 218 weapon hashes read from the game's weaponinfo files gives each hash its class and name. Only guns mark a shot (knives, bats and throwables no longer fire phantom bullets).
- **Shots are sent again:** the shooting flag reached the wire state, so copies fire with sound.
- **Fair damage:** a hit is scaled to the victim's own health bar and capped at 40% of it (a takedown no longer removes the whole bar). A respawned copy starts a new health baseline.
- **Weapon check:** every 3 s each copy's real weapon is read back and fixed when it differs.
- **Kill feed:** "A killed B [icon Girardi ES9]", and "B died" when nobody gets the kill.

### World (`mp.ini` `[sync]`)
- `police = false` (default): max wanted level 0, no random cops, any wanted level cleared. Restored when the session ends.
- `random_events = false` (default): the 25 random street-event scripts (muggings, frisks, carjackings ...) are asked to exit when they start. Shops, banks and the story controller are never touched.
- `enter_vehicle_anim = true` (default): a copy within 6 m of the car walks to it and gets in with the game's own animation; after 3 s it is seated anyway.

### Players
- Late joiners get everyone's health bar at once (it was only sent on change).
- Friends: duplicates merge, adding a friend says whether they are online, friends' map blips use the companion style.
- Parked cars keep sending their state, so late joiners see them with the right look.
- Clothes no longer drift on armed copies (arm release off).
- Smoothness: a copy just past the snap distance gets 0.4 s to catch up before it is teleported.

### HUD
- Nameplates: a health bar under the name (PvP), friends' names in green.
- Ping bars before the corner text; chat names in colors.
- Color icons: the overlay renderer has a second RGBA texture. Weapon class icons come from `GotTwoApplesMP\icons.rgba` (built from your own game files, not included in the source).

### Not done in this build
- Getting the same character back after death: the game switches the character through an asynchronous script task (`_CHANGE_PLAYER_PERSCHAR_ASYNC`), which is not safe to call from outside the scripts yet.
- A Tab scoreboard: Tab is the game's weapon wheel; the Scoreboard page in the menu stays.

## 0.3.0 (modified version, test build) — 2026-12-12

Fixes from the 0.2.0 two-player test logs.

### PvP
- **Shots were never detected** (no `local firing` line in either log), so copies never fired (no gun sound) and no hit was ever sent. Shooting is now read three ways: the shooting component, the `IS_PED_SHOOTING` leaf the upstream mod uses, and the attack input (left mouse / right trigger) while aiming a weapon.
- **Punches count:** a copy hurt while we punch is credited to us when it is within 3.5 m.
- **Copies no longer fall on their own** under PvP (ragdoll off; the victim's own fall still shows through the synced pose).
- **No respawn loop:** a copy that dies on our side is respawned at most every 1.5 s (the log showed up to 10 respawns per second).

### Weapons
- While a player holds a weapon, their copy's arms follow the copy's own weapon-holding animation, so the gun sits in the hand instead of floating; the rest of the body stays synced. Experimental.

### Smoothness
- Received-state buffer 32 -> 64 states, pose buffer 16 -> 32, max playback delay 300 -> 400 ms: tunnel stalls delivered 50+ states in one burst and overflowed it.

### Logging
- `[local]` / `[remote]`: every change of state, flags, weapon and vehicle seat.
- `[combat]`: each copy health drop that was not credited, with the reason; attack start shows shooting, attack button and aiming.
- `[smooth]` shows the buffer delay; `[story]` shows the real state byte and up to 200 lines per scan.
- Log file limit 8 MiB -> 1 GiB, log queue 512 -> 8192 lines.

## 0.2.0 (modified version, test build) — 2026-12-12

### Fixes for "no damage" and "no weapons"
- **Copies were spawned fully damage-proof.** Under host PvP they now have no immunity at all (bullets, fire, falls, explosions) and can be attacked by friendly peds (config flag 464). With PvP off they stay protected as before.
- **Weapon sync:** each copy is given and holds the weapon its player holds, through `CWeaponInventory::AddWeapon` with a fallback and an equip step (never `GIVE_WEAPON_TO_PED`, which crashes). Weapons are retried every 250 ms and the result is logged.
- Explosive kills are credited for 5 s; there are 5 s of spawn protection after a revive.

### New
- **Host Settings** entry in the main menu, greyed out unless you host or are not connected: PvP, time of day, next weather, freeze time, password, empty world, public, tunnel, max players, port.
- **Server password** (`[server] password`); joiners type it on the Join page (`[mp] join_password`). Old servers and clients are unaffected while no password is set.
- **Health in nameplates** (`name  NN%`) while PvP is on (`Health` event, tag 17, cap `HEALTH`).
- **Scoreboard** page sorted by kills.
- **Friend codes** without accounts: each install gets a random id; your code is `Name#1234` (Friends page). Add a friend by code or from the Players page. Friends get `*` in Players and the Server Browser, where their servers are listed first. `FriendId` event (tag 18, cap `FRIENDS`); the server replays ids to late joiners.
- **Quick messages** on the Chat page.

### Logging
- `[story]`: the script threads running at start, then each one that starts or ends (to find story phone calls and events).
- Grouped map-marker summary on entering a session (category, owning script, count, hidden).
- `[seat]`: each change in how a copy is placed in a car, with the reason (not found, not spawned yet, seat taken, ...).
- `[smooth]`: every 30 s per player: updates per second, longest gap, stutters, copy position error, teleports.
- `[weapons]`, `[combat]` and `[world_env]` lines for weapon changes, firing, PvP changes, copy immunity.

## 0.1.0 (modified version, test build) — 2026-12-12

### New: shooting sync and PvP (`mp`, `mp-server`, `mp-proto`)
- **Shots are mirrored:** while a remote player fires (wire `SHOOTING` flag), their copy fires visual/audio bullets with `damage = 0`. Automatic fire is approximated at 10 rounds/s.
- **Host PvP switch:** `Settings -> PvP (host: players can kill each other)` / `[server] pvp = false` in `mp.ini` (off by default). The host sends it in the `World` event (`wflag::PVP`).
- **Victim-authoritative damage:** the shooter reports health its bullets took from a copy (`EventPayload::PlayerHit`, tag 16, cap `PVP`); the victim applies it to its own ped and announces its death with the killer (`Death { killer_id }`). The copy is healed back so it only mirrors the victim.
- **Server enforcement:** hits are dropped while PvP is off, can only target another connected player, and are delivered only to the victim. A `Death` killer is cleared when PvP is off.
- **Kill counter:** `K x / D y` against each player on the Players page, a 4 s on-screen notice, and a kill feed in chat.
- With PvP off nothing changes in how players and copies behave, apart from mirrored bullets.

### Logging (`mp`)
- Panics anywhere in the mod are now written to `GotTwoApplesMP.log` with thread, file:line and backtrace.
- The log is moved to `GotTwoApplesMP.old.log` at startup once it exceeds 8 MiB (1 GiB since 0.3.0).
- Lines dropped because the log queue was full are reported.
- Full `mp.ini` snapshot at startup; `[combat]` lines for hits, damage, deaths, a capability check, and 30 s totals.


### Security (`mp-server`)
- **Session tokens are now unpredictable:** generated from OS-seeded randomness instead of a near-constant seed.
- **`Bye` only from the player's own address:** a known token from another address can no longer disconnect a player.
- **Server-side vehicle ownership:** `VehicleState` is relayed only from the current driver; a takeover is accepted after the driver has been silent for 300 ms (below the client's 350 ms), and new ids must carry the sender's own prefix or that of a player who has left.

### Fixes
- `gottwoapples-hookhub`: `patch_iat_slot` is now `unsafe fn` (clippy `not_unsafe_ptr_arg_deref` error).
- `mp/README.md`: build instructions point at the repository root.

---

## MP v2 (`mp-v2-seperate`) — 2026-12-11

### What's New

#### Revamped F11 UI & Server Browser (`crates/gottwoapples-mp-ui`, `mp`)
- **Modern F11 Interface:** Clean dark translucent panels, uppercase headers with breadcrumb subtitles, inverted high-contrast selection bars with crisp unshadowed dark text, hairline row dividers, and context-aware footer key hints.
- **Tabular Server Browser:** Dedicated `NAME`, `PLAYERS`, and `PING` / transport columns with two-line rows showing host name, **Cloudflare Tunnel** / **Direct** badge, region, `FULL` status, version mismatch tags, 4-bar signal indicator, and a right-side join indicator.
- **Auto-Close on Join:** Selecting a server from the Server Browser automatically closes the F11 menu for a fluid transition into the session.
- **Customizable On-Screen Placement:** Added **Menu Position** (`Top-Left`, `Top-Center`, `Top-Right`, `Left`, `Center`, `Right`, `Bottom-Left`, `Bottom-Center`, `Bottom-Right`) and **Menu X / Y Offset** (`-40%` to `+40%` in `5%` steps, defaulting to **Left / -25%**), persisted in `mp.ini`. Chat overlay automatically repositions so right-anchored or centered menus never clip chat off-screen.
- **Expanded Renderer Capacity:** Increased `MAX_QUADS` from `512` to `2048` (`256 KiB` persistently mapped upload ring) while keeping a single `DrawInstanced` D3D12 pass with zero work when idle.

#### Networking, Hosting & Server List (`mp`, `mp-server`, `master`)
- **Standalone MP Mod (`GotTwoApplesMP.dll`):** Runs independently from `mods\` with the v3 session protocol (`UDP` + bundled **Cloudflare Tunnel** `wss://` relay via `cloudflared.exe`, enabled by default to hide host IPs).
- **Public Server Browser & Master Service (`master`, `mp-server`):** Heartbeat registration and `/v1/servers` public listing support (`servers.hykits.club`), with Docker / Caddy deployment support for 24/7 dedicated `gottwoapples-mp-server` instances.

#### Gameplay, Player, Vehicle & World Sync (`mp/src/sync`, `crates/gottwoapples-game`)
- **Player Sync:** 30 Hz state sync with 100 ms interpolation, standing jump & climb/vault animations, live player model & additive outfit sync (fixing invisible remote copies), and passenger/seat resolution.
- **Vehicle Sync:** Network IDs, driver takeover, projective velocity blending, 3D aircraft sync, headlights, high beams, brake lights, indicators, doors (including post-exit door shut), siren/horn/engine, and vehicle radio station/track sync.
- **World & Session Protection:** Host-driven time-of-day and weather sync (`world_env`), **Empty World** ambient traffic/pedestrian clearing (on by default, preserving MP copies and your last 3 vehicles), HookHub v1.1 protected-entity sharing, and MissionLock blip/autosave management.
- **Social & Controls:** In-game text **Chat** (default `]`), floating player nameplates, map-wide player blips, **Players** roster page with host kick, and rebindable Menu (`F11`), Chat (`]`), and controller toggle chords (`RB + D-pad Right` default).

### Known Issues & Currently Working On

- **Pre-Join Server Browser Ping:** The master `/v1/servers` listing does not measure per-server RTT prior to connecting; Server Browser rows currently display transport (`TUNNEL` / `UDP`) until connected, after which live RTT appears on the HUD and Players list.
- **Mid-Mission Detection Check:** The unverified mid-mission native check currently logs diagnostics instead of refusing sessions in free roam while native verification continues.
- **Long-Range Player Blips:** When a remote player is outside ped streaming range, their map blip falls back to last-known synced coordinates until their ped streams back in.
- **Build / Protocol Compatibility:** Hosts, dedicated `gottwoapples-mp-server` instances, and clients must run compatible `v3` protocol / `MP_VERSION` builds.
- **Game & Loader Target:** Targets the game under LarpCity (requires `LARP_TRAINER=1` in `bin\launch.ps1` for controller button interception).

---

## 1.0.0 — 2026-12-09 — Initial Open-Source Release

- Initial public open-source release under `GPL-3.0-or-later`.
- Unified **GotTwoApples** branding and configuration layout.
