# Mods on Vice Link servers (SixM resources)

A Vice Link server runs **SixM resources**: folders of Luau scripts made for
[SixM](https://github.com/traidy2222/sixm) servers. Copy a SixM resource folder into your
server's `resources` folder and it runs as it is, with no changes, as long as it only uses the
parts Vice Link has (the tables below). SixM's own guide to writing them is
[docs/modding](https://github.com/traidy2222/sixm/tree/main/docs/modding); this page says how they
run on Vice Link and what is different.

The Luau sandbox, events, timers and commands are SixM's own code (see [NOTICE.md](../NOTICE.md)),
so a script behaves the same on both.

## For players

- You don't install anything. When you join a server with resources, your game gets their
  **client scripts** and runs them. They stop when you leave.
- Since 0.24.0 the first time a server sends packages, a **Server Content** page asks first:
  how many packages, their size, and what they will do (run scripts, show menus or web pages,
  play sounds, ...). **Allow and Join** downloads them; **Leave Server** takes nothing. You are
  asked again only when the same server wants to do more than before.
- Files are kept in `cache\objects` in your Vice Link data folder, shared by every server, and
  checked (SHA-256) when they arrive and again before they run. The cache keeps at most 2 GB;
  the oldest files go first.
- They run in a closed box: no files, no internet, no other programs, 64 MiB of memory and 100 ms
  for each call. A script can show you notices, run its own `/commands`, ask to move you (a
  teleport, like `/tp`) and talk to its server. It cannot read or change anything on your PC.
- Your log (`ViceLink.log`) has a `[res]` line for every resource that starts, stops, is
  refused, or has an error, and names what a script used that Vice Link doesn't have yet.
- An older Vice Link mod gets no client scripts (the server sees it can't run them). You can still
  play; what the resource does in your game is missing. A 0.22 mod still gets small text-only
  resources the old way (chat lines); packages over 256 KiB or with pictures or sounds need 0.24.

## For server makers

### Add a resource

1. Next to `server.ini` make a folder `resources` (the server makes none by itself).
2. Copy the resource folder in: `resources/<name>/resource.toml` and its scripts. The name is
   1-48 letters, digits, `-` or `_`.
3. Start the server, or type `start <name>` in its console. The log says
   `[res] <name> started: ...` or `[res] <name> refused: <why>`.

Every folder starts with the server unless its manifest says `autostart = false`.
Resources run on the dedicated server (`vicelink-server`); a game hosted from the in-game menu has none.

Five of SixM's own examples are in [`mp-server/examples/resources`](../mp-server/examples/resources):
`hello`, `notes` (a database), `lap`, `delivery` and `shop`. Vice Link's tests run them unchanged.

### Console

| Command | What it does |
|:--|:--|
| `resources` (or `refresh`) | Every folder: running, stopped, or why it can't start. |
| `start <name>` (or `ensure <name>`) | Starts it (again, if it ran: players get the new scripts at once). |
| `stop <name>` | Stops it. `stop` alone still stops the server. |
| `restart <name>` | Reads it again and starts it; nobody has to rejoin. Players fetch only the files that changed. `restart` alone or with a number is still the server's countdown. |
| `packages [list \| start \| stop \| restart <name>]` | The same commands under one name. |
| `<command>` | A resource's own command (`register_command`), run as the console (source 0). |

### The manifest

`resource.toml` takes SixM's keys and no others (an unknown key refuses the resource):

```toml
description = "Says hello"
version = "1.0"
server_scripts = ["server.luau"]
client_scripts = ["client.luau"]
files = ["data.json"]      # text files client scripts read with files.read
autostart = true
```

Paths are relative, inside the folder, with `/`. Scripts load in list order.
`fxmanifest.lua` (FiveM resources) is not read yet: such a folder is refused with that reason.

### package.toml (0.24.0)

A folder with `package.toml` instead of `resource.toml` is a **package**: up to 32 MiB and 4,096
files for players, pictures, sounds and fonts allowed, file lists by pattern, and what it needs
shown to the player before they agree. Unknown keys refuse it.

```toml
name        = "shop"                  # the folder's name
version     = "1.2.0"
title       = "Corner Shop"           # shown to players
description = "Buy food and tools"
authors     = ["Someone"]
server_scripts = ["server/main.luau"]
client_scripts = ["client/main.luau"]
files          = ["assets/*", "data/*.json", "**/*.ogg"]   # * and ? in a name, ** for folders
ui_page        = "ui/index.html"      # sent; pages are not shown in the game yet

[client]                              # shown on the player's Server Content page
ui    = ["hud"]                       # "hud", "web"
audio = true
input = []                            # "capture": takes the mouse and keys while its page is open
natives = "none"                      # "standard" / "extended": read, not used yet
```

Files players may get: `.luau .lua .wasm .json .toml .txt .csv .html .css .js .png .jpg .webp
.ogg .wav .ttf .otf`. Anything else (an `.exe`, a `.dll`) refuses the package. `depends`, `exports`,
`[permissions]` and `[settings]` are read but do nothing yet; `stream` (game assets) is refused.

### What runs, and where

| | Vice Link |
|:--|:--|
| Shared | `resource`, `SERVER`, `CLIENT`, `print`, `now`, `on`, `emit`, `net.on`, `register_command`, `set_timeout`, `set_interval`, `clear_timer`, `json.encode`, `json.decode` |
| Server | `players`, `player` (`id`, `name`, `key`, `dimension` (`zone` is an older name for it), `pos`, `car` is always `false`), `net.emit` (`-1` for everyone), `notice`, `kick`, `is_admin` (Admin and Owner, and the console), `commands`, `execute`, `store.get`, `store.set`, `db.run`, `db.all`, `db.one`, `db.scalar`, `db.insert`, `db.transaction`, `db.NULL`, `world.get`, `world.watch`, `world.set_time(hour, minute)`, `world.set_weather(id)`, `world.freeze(bool)`, `set_zone(id, zone)` (0 to 65535), the areas below |
| Client | `me`, `players`, `player`, `roster_session`, `net.emit`, `commands`, `files.read`, `ui.notify` (a Vice Link notice), `teleport.to` (through the sky camera), `waypoint` |
| Events | `resource_started`, `resource_stopping`, `player_joined`, `player_left`, `player_died` (server), `tick` (client, every frame), `server_notice` (client) |

Everything else in SixM's reference **exists** and answers the way SixM does where a game or
server can't do it (`false`, `nil`, or `nil, "unavailable"`), so a script that checks `if x then`
or handles `false` goes on. The log names them once per resource:
`[res] <name> uses what Vice Link doesn't have yet: spawn_car, ui.page`.

| Not on Vice Link yet | Why |
|:--|:--|
| `spawn_car`, `remove_held_car`, `remove_object` | Vice Link's shared cars are made by a player's game; the server can't make one yet. |
| `set_zone_ambient` | Only dimension 0 shares the game's own people and traffic; other dimensions never do. A player in a race stays in it (`set_zone` is ignored for them, logged). |
| `world.set_traffic`, `set_people`, `set_minute_ms` | Each game keeps its own traffic and people. Until a script sets the time or weather, `world.get()` gives SixM's "none" values. |
| `give_weapon`, `moderate`, `voice.*`, `chat.*` | Vice Link has its own commands for these (`/give`, `/kick`, `/ban`, voice chat). |
| `impact` (hit veto), `player_respawned`, `world.supports`, `world.marker`, `world.route`, `world.place` | Not connected to Vice Link's PvP checks and map yet. |
| Client: `skin`, `anim`, `car`, `god`, `health`, `map.marks`, `phone`, `text`, `input`, `ui.page`, `ui.show`, `ui.game_notice`, `race.*` | Each needs its own link into the game and a test in the game. |
| NUI pages (`ui_page`, `SendNUIMessage`, ...) | Needs a browser inside the game. |
| `db.thread`, `.await`, `MySQL.*` (oxmysql) | Use the callback form: `db.all(sql, args, function(rows, err) ... end)`. |

### Areas (0.24.0)

SixM's logical areas work as SixM describes them (`world.area`, `world.inside`, `world.inspect`,
`world.move`, `world.remove`, `world.watch("enter"/"exit")`): spheres of 0.5 to 100 m, scope
`{all=true}`, `{zone=n}` or `{player=id}`, mode `"walk"`, `"drive"` (the driver's seat) or `"any"`.
Checked five times a second from the positions players' games send; leaving needs 0.5 m past the
edge; a position older than 2 s, dying or the wrong mode is outside. 32 areas per resource.
Nothing is drawn. A position is not proof: don't pay out from an area alone.

### Time and weather (0.24.0)

`world.set_time(hour, minute)`, `world.set_weather(id)` and `world.freeze(true/false)` make the
server own the clock and weather. Every game follows it from then on, the first player's too, and
a player who joins later gets the time as it is then. The clock moves one game minute every 2 s
unless frozen, and goes out again every 30 s so all games agree. Weather ids are 17 to 167 (the
game's weathers). Each call answers `true`, or `false` and why. A 0.22 mod does not follow it: that player keeps their own clock and weather.
Until a script sets them, the first player's game keeps the clock, as before.

### Limits

| | |
|:--|:--|
| Server call | 256 MiB, 500 ms (SixM's) |
| Client call | 64 MiB, 100 ms (SixM's) |
| Timers | 1,024 at once per resource |
| A resource's client part | `resource.toml`: 256 KiB of text. `package.toml`: 32 MiB, 4,096 files, any allowed type |
| Downloads | 1 MiB/s for each player, in order, never more than 48 chunks waiting, so the game's own messages always get through. No new byte for 30 s: the player's game gives that package up and says why. |
| Events from a player | 60 at once, then 20 a second; each up to 16 KiB. More are dropped (logged). |
| `store.json` | 4 MiB, in the resource's folder (never sent to players) |
| Database | `data/db/<name>.db` next to `server.ini`; 1,000 rows, 16 KiB of SQL, 250 values, 2 s a request; no ATTACH, no extensions; the resource name must be lowercase |
| `execute` | 16 console lines a tick |

A script that runs too long is stopped with an error; the resource keeps running. One whose
loading fails is refused with the file, line and reason. The first 50 errors of a resource are
logged, then counted in `resources`.

### Safety

- **Check everything on the server.** A player can change their game and send any event. Use the
  `source` the server gives you, never an id inside the event.
- **Never put secrets in client scripts or `files`.** Every player gets a copy.
- `key` (a player's account) is private: never send it to players.
- `execute` runs a console line with every right the console has. Never pass it text a player wrote.
- Back up `data/db` with the server stopped (the console `backup` does not copy it).

### For script makers

Start one with `vicelink-server pkg new <folder>` (a `package.toml` and two small scripts) and check it with `vicelink-server pkg check <folder>`: it reads the folder the way the server will and says what is wrong.

Write for SixM's [reference](https://github.com/traidy2222/sixm/blob/main/docs/modding/reference.md).
To be sure a resource runs on Vice Link too, use only the parts in "What runs" above, or check what
you call (`if spawn_car then ... end` is not enough: it exists; check its answer). Prefix your
events with your resource name. Nothing old is ever taken away: a resource that runs on Vice Link
now runs on every later version.
