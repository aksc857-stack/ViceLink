<p align="center"><img src="docs/brand/vice-link-banner.png" alt="Vice Link" width="100%"></p>

<h1 align="center">Vice Link</h1>

<p align="center">
  <img alt="version" src="https://img.shields.io/badge/version-0.25.1-ff78aa">
  <img alt="loaders" src="https://img.shields.io/badge/runs%20on-LarpCity%20%7C%20VODKA-8a5cff">
  <img alt="status" src="https://img.shields.io/badge/status-official%20release-5bd68a">
  <img alt="license" src="https://img.shields.io/badge/license-GPL--3.0--or--later-lightgrey">
</p>

**Vice Link is an open-source multiplayer mod that runs on LarpCity and VODKA.**
Play together with friends: shared world, cars, chat, voice, PvP, **1v1 duels and races** (experimental), the story in **Co-op** (experimental), and mods made for your server, on your own server or through a private link.

> **Works with:** **LarpCity** and **VODKA** (both used in real sessions).
> **Status:** **0.25.1 is the current official release**: many fixes and an attempt at smoother movement between players. **Please send your logs** after you play with others (`/sendlogs` in the game). Since 0.25.0 ([what changed](CHANGELOG.md)): the **Vice Link phone** on the game's own phone button, **Team Deathmatch**, the server's **money in the game's own wallet**, **Player IDs** and **Fluxer pictures** on players. **Team Deathmatch, 1v1 duels, races and Co-op are experimental**; some features are still being tested (see [Status](#status)). **Want to help?** See [TESTING.md](TESTING.md).

> **Disclaimer**
> - Unofficial fan project. **Not** affiliated with, endorsed by or associated with Rockstar Games or Take-Two Interactive.
> - This repository **contains no game files, game assets or copyrighted game disassembly**. You **must own the game**.
> - Don't use it to harm, harass or grief other players.

---

## Contents

| | |
|---|---|
| [New in 0.25.0](#new-in-0250) | The highlights of this release |
| [Install](#install) | First install and updates |
| [Controls](#controls) | Keys and controller |
| [Features](#features) | What the mod does |
| [Co-op (Experimental)](#-co-op-story-mode-experimental) | Play the story together |
| [Status](#status) | What works, what is in testing, known issues |
| [Roadmap](#roadmap) | Where Vice Link is going, on the way to 1.0 |
| [Hosting](#hosting) | In game, your own PC, a VPS |
| [For server makers](#for-server-makers) | Rules, staff, scripts |
| [Make mods for your server](#make-mods-for-your-server) | Add mods to your server, SixM resources included |
| [Reporting bugs](#reporting-bugs) | How to help us test, and which logs to send |
| [Building from source](#building-from-source) | Rust toolchain, tests |
| [Credits & license](#credits--license) | |

---

## New in 0.25.0

- **The Vice Link phone:** on a server, **the game's own phone button** opens the Vice Link phone and the game's phone stays shut (`F2` works too). Arrows or the D-pad move, Enter or A chooses, Esc or B goes back.
  - **Players** with their picture and Player ID: add a friend, message, call, pay, challenge to a 1v1, teleport to them.
  - **Friends**, **Messages** (unread count on the icon), **Calls** (hear each other from anywhere; a ringing call opens on **Answer**), **Wallet** (cash and bank on a card, deposit, withdraw, pay), **My Cars** (spawn your saved cars, repair), **Server** (players, ping, rules, leave).
  - In Arabic it reads from the right.
- **Team Deathmatch (Experimental):** **Events → Team Deathmatch**. Even teams, a trip to the map, 3-2-1, GO. Kills to win or a time limit, a score bar, kill feed and callouts, your team in blue and the enemy in red, **VICTORY / DEFEAT / DRAW** with the best player. Safe spawn points away from enemies, 3 seconds of protection after each spawn, your weapon set every time, a map border you can't leave for long, and a **map maker** in the menu.
- **Money in the game's own wallet:** the server's cash shows where the game shows money, and what you spend in the game comes off it. Your story money is kept aside and comes back when you leave the server.
- **Player ID:** one lasting ID for every player on a server (`ID 17`), over heads, in the phone, `/players` and `/whoami`.
- **Fluxer pictures:** sign in with Fluxer and the others see your picture over your head and in their phone (checked, small, PNG only).
- **New player card over heads:** picture, coloured ID (pink for friends, cyan for team-mates), the name in bold, health and armour with their numbers.
- **Teleport Locations:** four worlds outside the map, the game's own arcade worlds.
- **Ammo is kept**, a **new death screen**, **sounds** for countdowns, kills and results, and a **safety valve**: a failing part shows a message and keeps the game running.

> Works with 0.24.0 servers and players (protocol 7), but the phone, Team Deathmatch, Player IDs and pictures need **0.25.0** on both sides. The new parts have been tested by automated tests, not yet by two players in game: please test and send your logs with `/sendlogs`. Earlier highlights: [CHANGELOG.md](CHANGELOG.md).

---

## Install

Download from **[Releases](https://git.gtahub.st/NextMP/ViceLink/releases)**. Pick **one** zip:

| File | For |
|---|---|
| `ViceLink-v0.25.0-FULL.zip` | **First install.** Everything, including the official `cloudflared.exe` for hosting through a link. |
| `ViceLink-v0.25.0-UPDATE.zip` | **Update from an earlier Vice Link.** Keeps your settings, friends and character. |
| `SHA256SUMS.txt` | Checksums to confirm your download is the original, unmodified file. |
| `ViceLink-v0.25.0-source.zip` | The source code of this release. |

### First install (game closed)

1. Unpack the whole FULL zip (right-click, **Extract All**).
2. Double-click **`Install-ViceLink.cmd`** in the unpacked folder. It finds LarpCity or VODKA by itself, puts every file in the right place, and checks what the mod needs (the right game version, the Visual C++ runtime, files blocked by Windows).
3. Start the game and press **F11** (controller: **RB + D-pad Right**).

**Not working?** Play once, close the game, then run `Install-ViceLink.cmd check`: it reads the game's logs and tells you what went wrong.

**By hand** (instead of step 2): copy the `mods` folder from the zip into your launcher folder. For **LarpCity** that's the folder that has `bin\` in it (not `bin\` itself); for **VODKA**, the folder that has `vodka.exe` in it.

### Update (game closed)

1. Unpack the UPDATE zip and double-click **`Install-ViceLink.cmd`** (or copy its `mods` folder over your launcher folder, replacing the files).
2. Start the game. Your settings, friends and character stay as they were.

> **Everyone in a session should run the same version.**

### Check your download

```powershell
Get-FileHash .\ViceLink-v0.25.0-FULL.zip   # compare with SHA256SUMS.txt
```

---

## Controls

| Action | Keyboard | Controller |
|---|---|---|
| Menu (Online, Co-op Story, Me, Settings; in a game: Players, Tools, Leave) | `F11` | `RB + D-pad Right` |
| Vice Link phone (on a server) | the game's phone button, or `F2` | the game's phone button |
| Chat | `]` | — |
| Scoreboard (hold) | `~` | — |
| Voice (hold, or Open Mic in Settings) | `N` | — |
| Aimed player's page (1v1, teleport, friend) | `G` | — |
| Accept / decline a 1v1 | `Y` / `X` | — |
| Pick up a weapon another player dropped | `E` | — |
| Server Browser: join / copy link / star a favourite | `Enter` / `→` / `←` (or click the star) | — |

Every key can be changed in **Settings**.

---

## Features

### 🎨 Menus with a look of their own (new in 0.24.0)
Each menu opens with a scene from your own copy of the game, with a light colour filter and the whole Vice Link logo on top: cars for the car menu, a race for races, and so on. Pictures are made on your PC the first time you start, from your game files; the mod ships none. Fonts are bold and clear (**Cairo** for Arabic, **Exo 2** for titles), and the whole mod can be in **Arabic** (Settings → Screen → Language).

### 🌴 Vice City, together
Drive, fly, sail or just walk the streets with your friends. Everyone sees the same cars, outfits, weather, time of day and even the same radio station. Want quieter streets? One switch clears the traffic: random cars are stopped where the game makes them, while police, ambulances, trains, shop staff and gangs stay.

When you host, join or leave, the camera rises into the sky like the game's own character switch, the world is made ready up there, and it comes back down.

### 🧍 Be anyone
Pick your own character from about 1,400 people in the game and keep your look. Jason and Lucia are always kept safe.

### 🔫 Fight
- **Free-for-all PvP** with every weapon in the game, plus a kill feed. Hits show blood and reactions, and one hit never takes more than 40% of your health, so fights stay fair.
- **1v1 duels (Experimental):** aim at a player and press `G`, or **Events → 1v1 Duels**. A 3-2-1 countdown, a private arena, a live score with **YOU SCORED** and **MATCH POINT**, and a big VICTORY at the end. Both start each round at full health, and you come back facing your opponent. The host picks the kills, the time and the arena size.
- **Team Deathmatch (Experimental):** **Events → Team Deathmatch**: even teams, safe spawns with 3 seconds of protection, your weapon set every spawn, a score bar, kill feed and callouts, a map border, and VICTORY or DEFEAT at the end. Make your own maps from the menu.

### 🏁 Races (Experimental)
**Events → Races**: tracks made by the players of each server, laps or a sprint, open races anyone can join, and quick races to your map waypoint. Invitations come with a card you answer with the same keys as a duel. A race panel, checkpoint pins and map markers show the way; the server checks every checkpoint and keeps the best times.

### 🧰 Tools: weapons, cars, waypoint
When the host allows it (**Free Tools**, on by default), the menu has a **Tools** page:
- **Teleport to your map waypoint** through the sky camera, so the place is loaded when you land. Your waypoint also shows on screen with its distance.
- **Weapons by group**, or a **Weapon Set** (one gun of each kind and four throwables), and **Remove All**. **Save your loadout** and load it again on any server; signed in, it follows your account to any PC.
- **Spawn any of 290 cars**, bikes, boats and aircraft; it stands on the ground under you and you sit in it at once. **Repair** it, **tune** it slot by slot (slot names, Stock, Factory Look), and **save it** with its paint and every part to bring it back later (with your account too).

### 📱 The Vice Link phone (new in 0.25.0)
On a server, the game's own phone button opens the **Vice Link phone**: everyone here with their picture and Player ID, friends, messages, calls you hear from anywhere, your wallet, your saved cars and the server. Every button does what it says.

### 💰 Your money and weapons, saved
Every server keeps your **cash, bank and weapons**, and its cash shows in the game's own wallet. They come back each time you join, and you keep them when you die. Pay friends with `/pay`, and server admins can give or take money and weapons. Drop a weapon and the others see its name above it on the ground: the first to press `E` next to it gets it, and it can never be duplicated.

### 🎙️ Talk
Chat, private messages, and **voice chat in stereo**: you hear your friends from where they stand.

The chat key opens a **console** that looks and works like a terminal: command history (Up/Down), **Tab** to complete a command, **PgUp/PgDn** to scroll. Its tabs (Left/Right on an empty line): Players (search, ping, time here), Server, Report, and for staff Moderation, Bans, Staff, Rules and Logs. `/connect`, `/disconnect`, `/reconnect`, `/report` and `/rules` work there.

### 🌐 Play your way
- Find games in the in-game **Server Browser**: description, tags, real ping, who is playing, peak players today, quick filters, favourites, Quick Join, servers on your own network, and a badge that says if you can join and why not. It works while you play too: your server says **You are here**, and switching asks first. Or host your own and share a link. Your IP stays private.
- Add friends with a code like `Name#1234`, and jump to them with `/tp`, car and passengers included.
- See the same people **and street cars** as the friends near you: how people walk, their clothes, weapons, aim, shots and deaths, and the cars around you with the people inside. Your shots on a shared person count, and their shots hurt you.
- Smooth movement: other players are shown about 100–150 ms behind. **Zones:** the players near you get almost all of the network; players more than 1 km away are sent only for the map, and a player farther than 600 m gets no body in your game until they come closer.
- Your bullets on another player's car damage the real car, and everyone sees it.
- The sky camera plays when you join or leave any server, and on every far teleport, so you never land in an unloaded world.
- A clean, modern look: rounded glass menus, a smooth mouse, a status panel at the top (ping, players, host, session clock), and your money in a Vice-style display under the game's own HUD.
- Server updates are announced: a banner with the reason counts down for everyone, and you rejoin by yourself after the restart.
- Real game icons for weapons, the menu and the kill feed, built by the mod from your own game files the first time it starts.

### 🤝 Co-op story mode (Experimental)
Play the GTA VI story together: one player is **Jason**, one is **Lucia**, and up to 4 friends join them (6 players at most). Early in the story (chapter 1) there is only Jason: two players can both be Jason (new in 0.19.1), or play their own characters and help. Tick **Co-op** on the Host page; the server list shows **Co-op** next to the server.
- The story world stays: random events, trains and traffic work like in the story. Police follow `police` in `mp.ini` (off by default), and are on during a story mission.
- Missions are shared: the people of a mission (enemies and crew) are shown in full to every player near it, the helpers too, and everyone's shots count.
- **Together, not one after the other:** cutscenes and mission buttons (doors, windows, knocking) wait on their first frame until the other story player gets there too, then play for both.
- **Votes:** skip a cutscene when everyone presses skip; dialogue choices (talk, insult, accept, decline...) go to the most chosen option.
- Players who are not Jason or Lucia wait during story cutscenes and are brought to the story players afterwards.

**This mode is experimental**: it was built from two test sessions and keeps changing. Read what works, what you need and what can go wrong: **[docs/COOP.md](docs/COOP.md)** · [العربية](docs/COOP.ar.md).

### 🛡️ Safe by design (new in 0.20.0)
- **Encrypted connection:** nobody between you and the server can read or change your password, chat or game traffic.
- **Fake servers are refused:** your game remembers each server's key, and servers in the list publish theirs, so a server pretending to be another is caught even on your first visit.
- Your saved sign-in is protected by Windows, and the logs never hold IP addresses or your Windows user name.
- Crash and hang fixes from testers' logs; anything that retries now gives up with a reason instead of freezing the game.

### 🏠 Run your own server (new in 0.20.0)
- **Staff roles** (Owner, Admin, Moderator, Helper) with permissions you choose; bans with a length and a reason, undo, `/report`, mute, invisible staff, and an audit log.
- **Owner controls** from the console or in game: `restart`, `shutdown`, `status`, mods on and off. The in-game host is known by a secret key, never by name.
- **Private servers:** a password, or the server's own accounts with a whitelist or join requests. **Server rules** players agree to on their first join.
- **Server scripts** for your own game modes, **`update`** to a newer version (signed by us), up to **200 players** on a strong machine (measure yours with the load test), and one-command setup on Linux and Windows.
- **Private log reports** (`/sendlogs`): an encrypted file only the Vice Link team can open.

### ✅ Sign in with Fluxer (optional)
Get a **verified** name on servers and keep your **character, look and stats** (kills, deaths, duel wins) online: sign in on any PC and they come back. Your password stays with Fluxer, and everything works without an account too.

Full history: [CHANGELOG.md](CHANGELOG.md).

---

## Status

| Area | State |
|---|---|
| Player and vehicle sync, chat, Server Browser, hosting by link | ✅ Used in real sessions (LarpCity and VODKA) |
| PvP (shots, damage, weapons on copies, kill feed) | 🧪 In testing (fixed from test logs in 0.2.0–0.4.0) |
| MP character, respawn at spawn points, death screen, notifications, scoreboard key | 🧪 In testing (0.5.0–0.6.0) |
| Chat commands, admins, Light World | 🧪 In testing (0.6.0) |
| Proximity voice chat | 🧪 In testing (0.6.0) |
| Teleport in a vehicle, 1v1 duels and their settings, stereo voice, stats, new name and look | 🧪 In testing (0.7.0, built and unit-tested, not yet played) |
| Weapons and shots on copies, fist fights, getting out of cars, hair and face | 🧪 Rebuilt from test logs in 0.10.0, not yet played |
| Leaning out of the car window when shooting from a car | 🧪 New in 0.11.0, not yet played |
| Traffic clearing out of sight only, trains left alone, `trains` setting | 🧪 New in 0.12.0, in testing |
| Real hit damage, fair hit cap, fist fights, no slow motion, cars that only their owner can wreck, getting in and out of cars | 🧪 Fixed from the 0.12.0 test session in 0.13.0, not yet played |
| Aim at what the crosshair hits, drive-by shot sound, `G` only when you look at a player | 🧪 New in 0.13.0, not yet played |
| Shared NPCs and zones (`shared_people`, on by default since 0.13.0) | 🧪 In testing (safer limits since 0.9.0) |
| Shared people in full (clothes, weapons, aim, shots, deaths, car seats) and shared street cars; hits on shared people both ways; mission people for Co-op helpers | 🧪 New in 0.18.0, not yet played |
| Fluxer sign-in, server list on Cloudflare | ✅ Live |
| Character, look and stats saved with your account | 🧪 New in 0.13.0, in testing |
| Sky camera at Host, Join and Leave | 🧪 New in 0.14.0, in testing |
| Empty World: random street cars stopped at the source, police and ambulances kept; Light World clears street walkers only | 🧪 New in 0.14.0, in testing (a few street cars still appear; the log now shows where from) |
| Money, saved weapons, admin give/take, shared dropped weapons | 🧪 New in 0.14.0, not yet played |
| Game icons built from your own game files | 🧪 New in 0.14.0, in testing |
| Weapons: only real drops, name above the weapon, no duplicates, weapons kept after death | 🧪 Rebuilt in 0.15.0, first tests played |
| Weapons stay in your hand (no more falling out, aiming or not) | ✅ Fixed in 0.16.0, tested in game |
| Smoother players and cars (lower delay, newest-only sending, distance tiers, driver swaps) | 🧪 New in 0.15.0, not yet played |
| Always-on server: update countdown banner, automatic rejoin, logs, console, Linux deploy | 🧪 New in 0.15.0, not yet run on a live server |
| New look for every menu and overlay | 🧪 New in 0.15.0, seen in game, in testing |
| **Co-op story mode**: Jason and Lucia one player each, shared missions, Co-op in the server list, 6 players at most | ⚗️ **Experimental**, new in 0.17.0, two test sessions played |
| Co-op: cutscenes start together, skip vote, waiting players brought over | ⚗️ **Experimental**, cutscene waiting seen working in game (0.17.0) |
| Co-op: mission buttons together, dialogue choice vote, story character in a player's seat | ⚗️ **Experimental**, new in 0.17.0, not yet played |
| Co-op: one mission car (car, boat, plane, helicopter) for everyone on the same mission | ⚗️ **Experimental**, new in 0.19.1 from a tester's report, not yet played |
| Co-op: two players may share Jason (or Lucia), as chapter 1 needs; nobody is kicked; a save that can switch is pointed to the free one | ⚗️ **Experimental**, changed in 0.19.1 from a tester's logs |
| Paused players (ESC) stay visible with "(paused)" | 🧪 New in 0.17.0, in testing |
| Weapon drop fixes (refused drops, weapon left on the ground, removed weapons), car entry, wrecked car copies | 🧪 Fixed from the 0.16.0 test session in 0.17.0, not yet played |
| Tools page: waypoint teleport, every weapon, saved loadout, car spawner (up to 3 cars each, Delete This Car) with repair, tuning and saved cars; waypoint marker on screen | 🧪 New in 0.19.0, not yet played |
| Sky camera on every join, leave and far teleport; zones (far players map only); bullets on car copies hurt the real car; smoother duels; Host Rules hidden when joined | 🧪 New in 0.19.0, not yet played |
| Crash fixes (refused models, people and cars being removed), limits on every retry, real-crash-only crash log | 🧪 Fixed from testers' logs in 0.20.0 |
| Encrypted connection, server keys in the list, in-game host key, protected sign-in | 🧪 New in 0.20.0, tested with real server and client on one PC, not yet played |
| Server owners: roles, bans, reports, owner controls, rules, server accounts, scripts, signed `update`, up to 200 players on a strong machine (our small VPS: 50 spread players per core measured) | 🧪 New in 0.20.0, not yet run on a live server |
| Server Browser (filters, favourites, Quick Join, ping also for older servers, use while connected, own server once on the LAN) | ✅ New in 0.20.0, tested in game |
| New menus, console tabs as one terminal, smooth menu mouse, money display, Tools cars on the ground | ✅ New in 0.20.0, tested in game |
| Co-op: Jason / Lucia / own character picker, Story Saves, Sessions | ⚗️ **Experimental**, new in 0.20.0, tested in game |
| Tune: every slot (more than 64 parts), slot names, Stock, Factory Look, saved cars keep every part | 🧪 New in 0.20.0: the slot list was tested in game; the newest additions are covered by automated tests |
| 0.20.1 smoother play and sync: hit body parts and instant flinch, no snapping after lag, seats and doors when getting in together, parked cars, pause in cars, no false weapon drops | ⚗️ **Experimental**, new in 0.20.1 and 0.20.2, covered by automated tests, not yet played with two players |
| 0.20.3: copies wait while the game's Pool memory is nearly full (crash fix), crowd limit for body updates, new log lines | ⚗️ **Experimental**, new in 0.20.3, covered by automated tests, not yet played |
| **Races** in the Events menu: tracks, invitations, open and quick races, lobby, 3-2-1, checkpoints, standings, results, track maker | ⚗️ **Experimental**, new in 0.24.0, covered by automated tests, not yet played with two players |
| **1v1 duels** in the Events menu, correct score, YOU SCORED / MATCH POINT | ⚗️ **Experimental**, fixed from two-player logs in 0.24.0, not yet played again |
| **Mods for servers** (SixM resources: Luau server and client scripts, store, database) | 🧪 New in 0.24.0: five SixM examples run unchanged in the automated tests; client scripts not yet run in game |
| 0.24.0: car spawn replaces the car you drive, menu after connect, no movement while typing, pause-map markers, smoother animations | 🧪 New in 0.24.0, covered by automated tests, not yet played |
| Server mods' time and weather, areas and dimensions | ✅ Tested with 40 bots on the official server (every player got the same clock and weather; areas and dimensions counted right); not yet played in game |
| New menus (game pictures, Cairo and Exo 2 fonts), Arabic, server logos in the Server Browser, player tags | 🧪 New in 0.24.0: checked in rendered previews and tests; the official server's animated logo uploads and downloads byte for byte; not yet seen in game by testers |
| 0.21.0: other players posed by the game itself (also in cars), weapon kept in the hand, shared car damage (body, windows, doors, repair), new log lines | ⚗️ **Experimental**, new in 0.21.0, covered by automated tests, not yet played with two players |
| 0.22.0: poses next to other mods, car copies no longer stuck, no frozen body after death, same look after death, fair fist fights, shared rockets, steady doors, quicker car entry, wider logs | ⚗️ **Experimental**, new in 0.22.0, covered by automated tests, not yet played with two players |
| Grenades and other thrown weapons | 🚧 Not shared with other players yet (the log says when a player holds one) |
| **Team Deathmatch** in the Events menu: teams, safe spawns, protection, score bar, kill feed, border, map maker | ⚗️ **Experimental**, new in 0.25.0, covered by automated tests, not yet played with two players |
| **Vice Link phone** on the game's phone button: players, friends, messages, calls, wallet, cars, server | 🧪 New in 0.25.0, covered by automated tests and rendered previews, not yet seen in game |
| Money in the game's own wallet, story money kept aside, ammo kept | 🧪 New in 0.25.0, covered by automated tests, not yet played |
| Player IDs, Fluxer pictures, new player card over heads | 🧪 New in 0.25.0, covered by automated tests; pictures not yet seen with two players |
| Staff tools, private log reports, cutscene study | 🧪 New in 0.20.0, in testing |

**Known limits**
- Only the game version that LarpCity and VODKA run (the game addresses are version-specific).
- Duels need an MP character. Jason and Lucia respawn at the hospital, which would end a duel.
- With the **Duel Set** option, the weapons the duel gave you are taken back when it ends (new in 0.19.0, not yet played); the weapons you already had stay.
- Icons are built from your own game files (`mods\ViceLink\icons.rgba`) the first time the mod starts. If the mod can't find the game files, weapons show as text.
- On a server the game's wallet shows the server's money; your story money is kept aside and put back when you leave. Other items (not weapons) are not saved yet.
- A dropped weapon is a real object only for the one who dropped it; the others see its name on the ground. The weapon's own ammo is not carried over (the game keeps ammo per type, not per weapon).
- Weapon attachments are not shared with other players and not put back on returned weapons: the only call that reads them makes the game drop the weapon.
- After a server update that changes the Vice Link version, players must update the mod before they can rejoin.
- 0.25.0 plays with 0.24.0 and 0.22.0 (protocol 7), but the phone, Team Deathmatch, Player IDs and pictures need 0.25.0. 0.21.0 and older are told to update.
- If the game's phone button does not open the Vice Link phone on your setup, `F2` does (the log says why).
- Server mods: only the parts of SixM's API listed in [docs/MODDING.md](docs/MODDING.md) work; the rest answers "not available" (no car spawning, weather or time, F3 pages or NUI yet). FiveM resources are refused.
- Standing on a moving NPC vehicle is not shared, and changing seats jumps without the shuffle animation.
- The spectate tool puts you next to the player, hidden, but the camera stays on you.
- Shared people and cars: damage to a shared car is not sent back to the area owner, and objects and pickups are not shared. Each area shares up to 24 people and 16 cars.
- **Co-op is experimental.** Each player's game runs its own copy of the story; Vice Link keeps them in step but can't share everything yet (phone calls, objects, every mission). Full list: [docs/COOP.md](docs/COOP.md).

---

## Roadmap

**Where we are:** `0.25.0`, the current official release. Playing together already works: players, cars, chat, voice, PvP, hosting by link, the server list, the Vice Link phone, experimental duels, races, Team Deathmatch and story Co-op, and mods for servers. Every `0.x` release is a test build that fixes what the last test session showed.

**Version 1.0** comes when every step below works in real sessions, not only in tests.

| Step | What it brings | State |
|---|---|---|
| **0. A calm, stable world** | Nothing vanishes in front of you, trains run normally, no slow motion, no story calls or companions in the way | 🧪 In `0.19.0`, in testing |
| **1. Your account** | Sign in once (Fluxer) and keep your character, look and stats on every server and every PC | 🧪 In `0.19.0`, in testing |
| **2. One shared world** | The server splits the map into areas. Everyone near you sees the same people, loaded bit by bit with safe limits, so nothing freezes or crashes | 🧪 Distance tiers in `0.15.0`; shared people in full by area in `0.18.0`; zones (far players map only) in `0.19.0`, in testing |
| **3. Shared traffic and police** | The same cars, drivers and police for everyone, with their real looks | 🧪 Street cars and their drivers in `0.18.0`, in testing; police 📐 designed |
| **4. Your things, saved online** | Money, weapons and your own cars in a garage, kept on the server so they can't be faked | 🧪 Money and weapons in `0.18.0`; saved loadout and saved cars with your account in `0.19.0`, in testing; server garage and items 📐 designed |
| **5. Homes** | Buy a house or an apartment, see it on the map, store what you own, and come back to it every session | 📐 Designed |
| **6. Shared trains** | The same trains for everyone, on time and in the same place | 📐 Designed |
| **7. A home for your server's ideas** | Server owners and mod makers build their own modes on Vice Link: role play, races, homes and anything else, with stable APIs that never force an update | 🧪 Scripting API 1 in `0.20.0`, API 2 (races) in `0.20.3`, SixM resources in `0.24.0`; the rest 📐 being designed |
| **8. Team modes** | Team Deathmatch, then more modes in the Events menu | 🧪 Team Deathmatch in `0.25.0`, in testing; more modes 📐 next |

**What we aim for:** a living Vice City online, where you and your friends share the same streets, keep what you earn and have a place to call home. Free, open-source and safe: when you host by link, your IP stays hidden.

---

## Hosting

Three ways, from one click to a server that never sleeps. Step by step: **[docs/HOSTING.md](docs/HOSTING.md)** · [العربية](docs/HOSTING.ar.md).

- **From the game:** **Online → Host a Free Roam Game** (or **Co-op Story → Host a Co-op Game**), then **Start Hosting** and **Copy Link**. With Cloudflare Tunnel on (the default), friends join with the link and your IP stays hidden. Turn on **Public** in **Host Rules** to show up in the Server Browser.
- **On your own Windows PC:** the `server` folder from the FULL zip and `Setup-ViceLink-Server.cmd`: it writes `server.ini`, opens UDP 27460 and starts the server with Windows. Or run `vicelink-server.exe --config server.ini` by hand (the first start writes `server.ini` with the defaults; type `help` in its window).
- **On any Linux VPS:** one setup script, then `deploy.sh <tag>` (Docker) or `install.sh` (systemd, a signed ready-made program). Updates announce a countdown in game, back up first and roll back on failure.
- **Co-op (Experimental):** tick **Co-op** on the Host page, or `coop = true` in `server.ini`. A Co-op server holds 6 players at most. See [docs/COOP.md](docs/COOP.md).
- **Your own server list:** `vicelink-master` (`master/`) or the Cloudflare Worker in [`cloud/`](cloud/README.md).

---

## For server makers

- **Staff and rules:** roles (Owner, Admin, Moderator, Helper), bans with a length and a reason, `/report`, an audit log, server rules (`rules.txt`), private servers and the server's own accounts: [docs/HOSTING.md](docs/HOSTING.md). What players see with server accounts: [docs/SERVER-ACCOUNTS.md](docs/SERVER-ACCOUNTS.md).
- **Scripts:** your own game modes in a WebAssembly sandbox (Scripting API 2): [docs/SCRIPTING.md](docs/SCRIPTING.md). An example script is in `mp-server/scripts-example`. Nothing is forced: a script for API 1 keeps running on every later server.
- **Mods (SixM resources):** see [Make mods for your server](#make-mods-for-your-server) below.
- **Your logo in the Server Browser (new in 0.24.0):** `icon = logo.gif` in `server.ini` (PNG or animated GIF, at most 64 KB and 256x256): [docs/HOSTING.md](docs/HOSTING.md).
- **How many players:** measure your machine with the load test: [docs/LOADTEST.md](docs/LOADTEST.md).
- **Log codes:** [docs/LOG_CODES.md](docs/LOG_CODES.md).

---

## Make mods for your server

A Vice Link server runs **SixM resources**: folders of [Luau](https://luau.org) scripts. A resource made for a [SixM](https://github.com/traidy2222/sixm) server runs on Vice Link **with no changes**, as long as it uses the parts Vice Link has (listed in [docs/MODDING.md](docs/MODDING.md)). Five of SixM's own examples run unchanged in our tests.

**Add a mod to your server (dedicated server, `vicelink-server`):**
1. Make a folder `resources` next to `server.ini`.
2. Copy the mod's folder into it: `resources/<name>/resource.toml` and its scripts.
3. Start the server, or type `start <name>` in its console. `resources` lists them; `restart <name>` reloads one while everyone plays.

**The full guide for mod makers:** [docs/MODDING.md](docs/MODDING.md) · [العربية](docs/MODDING.ar.md): what you need, a first mod in five minutes, every function, areas, dimensions, time and weather, the database, limits, testing (with bots: `loadtest --resources`) and troubleshooting.

**Make your own:** write a `resource.toml` and a `server.luau` (and a `client.luau` for what runs in the players' games). Start from the examples in [`mp-server/examples/resources`](mp-server/examples/resources) (`hello`, `notes` with a database, `lap`, `delivery`, `shop`) and [SixM's modding guide](https://github.com/traidy2222/sixm/tree/main/docs/modding).

**For players:** nothing to install. A server's client scripts come to your game when you join and stop when you leave. They run in a closed box: no files, no internet, no other programs, limited memory and time. They can show notices, add `/commands`, move you like `/tp` and talk to their server, nothing more.

For deeper game modes, Vice Link's own WebAssembly scripts are in [docs/SCRIPTING.md](docs/SCRIPTING.md).

---

## Reporting bugs

**The full guide for testers:** [TESTING.md](TESTING.md) · [العربية](TESTING.ar.md).

1. When something goes wrong, write down **the time on your PC clock**, what you did and what you expected.
2. **Close the game**, then zip these files from `mods\ViceLink\` on **every** player's PC:
   ```
   ViceLink.log
   ViceLink.1.log     (the run before, if it is there)
   profile.log        (the host's is enough)
   ```
3. Open a **[Bug report](https://git.gtahub.st/NextMP/ViceLink/issues/new)** and drag the zip into it (or send it to the person who gave you the mod).

The log holds no passwords, friend key or IP address. Never send `mp.ini`, `account.dat`, `server.ini` or `economy.txt`.

**Private log report (instead of the zip):** Menu → **About** → **Send Logs to the Vice Link Team**, or `/sendlogs <what happened>` in chat. Server owners type `sendlogs <what happened>` in the server console. You get one `.vlr` file (in `mods\ViceLink\reports\`, or `reports/` next to `server.ini`), **encrypted so only the Vice Link team can open it**, with IPs, e-mails, passwords and tokens removed first (player names stay). Attach it anywhere; nothing is uploaded. What is inside: [docs/REPORTS.md](docs/REPORTS.md) · [العربية](docs/REPORTS.ar.md).

Tags in the log: `[sky]`, `[empty_world]`, `[economy]`, `[weapons]`, `[smooth]`, `[server]`, `[duel]`, `[combat]`, `[character]`, `[teleport]`, `[voice]`, `[world]`.

---

## Building from source

Requires the Rust MSVC toolchain on Windows. The server and the master service also build on Linux.

```powershell
# Mod (target\release\ViceLink.dll), server and server list
cargo build --release -p vicelink-mp -p vicelink-mp-server -p vicelink-master

# All tests (single-threaded: tests share global state)
cargo test --release --workspace -- --test-threads=1
```

| Path | Contents |
|---|---|
| `mp/` | The mod (`ViceLink.dll`): network, sync, HUD, menu, duels, voice |
| `mp-server/` | Dedicated server (`vicelink-server`), tunnel bridge, Docker deploy |
| `master/` | Server-list service (`vicelink-master`) |
| `cloud/` | Cloudflare Worker + D1: server list, Fluxer sign-in, profiles |
| `crates/vicelink-mp-proto` | Wire protocol v5 (encrypted) |
| `crates/vicelink-game` | Game memory, entities, vehicles, peds, pose |
| `crates/vicelink-hookhub` | Shared tick, Present and skinning hooks |
| `crates/vicelink-mp-ui` | Menu and HUD drawing |
| `config/rvas.json` | Game addresses for the game version LarpCity and VODKA run |

---

## Credits & license

- **[GotTwoApples](https://github.com/TideOPL/GotTwoApples)** by **TideOPL** and **Andy** ([AUTHORS.md](AUTHORS.md)): Vice Link is built from their development version. Thank you!
- **[menyoo-dx12](https://github.com/joeplenty/menyoo-dx12)** by **joeplenty**: parts of the game layer (MIT).
- **[VISE](https://github.com/letilav0/VISE)** by **letilav0**: natives research and the vehicle list of the car spawner (MIT).
- **[Kerosene](https://github.com/ACDevkit/Kerosene)** by ACDevkit and contributors: the character list and the body-switch technique (MIT).
- **SparkIV** by **reditec** and contributors: the readers for the game's archives and textures that build the icons are ports of its code (GPL-3.0).
- **[SixM](https://github.com/traidy2222/sixm)** by **traidy2222**: the Luau resource sandbox and API that server mods run on, and the way to hold the game's controls while typing (GPL-3.0-or-later, used with permission).
- **[cloudflared](https://github.com/cloudflare/cloudflared)** by **Cloudflare, Inc.**: the tunnel client in the FULL zip (Apache-2.0, unmodified and signed by Cloudflare).

Vice Link is free software under the **GNU General Public License v3.0 or later**. See [LICENSE](LICENSE), [NOTICE.md](NOTICE.md) and [LICENSES/](LICENSES/).

**Credit required** ([LICENSE-ATTRIBUTION.md](LICENSE-ATTRIBUTION.md), GPL-3.0 §7(b)/(c)): anyone who shares this project or a work based on it must keep the line *"Based on GotTwoApples by TideOPL and contributors: https://github.com/TideOPL/GotTwoApples"* and mark modified versions as modified.
