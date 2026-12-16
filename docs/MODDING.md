# Making mods for Vice Link servers

[العربية](MODDING.ar.md)

A Vice Link server can run **mods**: folders of [Luau](https://luau.org) scripts called
**resources**. They are the same resources a [SixM](https://github.com/traidy2222/sixm) server runs.
A SixM resource runs on Vice Link **with no changes**, as long as it only uses the parts Vice Link
has (the tables below). SixM's own guide is
[docs/modding](https://github.com/traidy2222/sixm/tree/main/docs/modding); this page says how
resources run on Vice Link and what is different.

The Luau sandbox, events, timers and commands are SixM's own code (GPL-3.0-or-later, used with
permission; see [NOTICE.md](../NOTICE.md)), so a script behaves the same on both.

## Contents

1. [Who this is for](#1-who-this-is-for)
2. [What you need](#2-what-you-need)
3. [Quick start: your first resource](#3-quick-start-your-first-resource)
4. [The folder: resource.toml and package.toml](#4-the-folder-resourcetoml-and-packagetoml)
5. [The API](#5-the-api)
6. [Areas](#6-areas)
7. [Dimensions](#7-dimensions)
8. [Time and weather](#8-time-and-weather)
9. [Saving data: store and database](#9-saving-data-store-and-database)
10. [Commands](#10-commands)
11. [Limits and safety](#11-limits-and-safety)
12. [What is not on Vice Link yet](#12-what-is-not-on-vice-link-yet)
13. [Testing your mod](#13-testing-your-mod)
14. [Publishing to players](#14-publishing-to-players)
15. [Troubleshooting](#15-troubleshooting)

## 1. Who this is for

- **Server owners** who want to add a mod someone else made.
- **Mod makers** who want to write their own game mode, shop, race or tool for a server.

You only write text files. Nothing is compiled, and players install nothing.

For deeper game modes Vice Link also has its own WebAssembly scripts: [SCRIPTING.md](SCRIPTING.md).

## 2. What you need

- **A text editor.** Any editor works.
- **A Vice Link dedicated server** (`vicelink-server`, version 0.24.0). See [HOSTING.md](HOSTING.md).
  Resources run only on the dedicated server: a game hosted from the in-game menu runs none.
- **No game to start.** The server checks and runs your server scripts on its own. You need the
  game (and a second player) only to see what your client scripts do.

## 3. Quick start: your first resource

1. Next to `server.ini` make a folder `resources` (the server makes none by itself).
2. In it make a folder for your resource, for example `resources/hello`. The name is 1 to 48
   letters, digits, `-` or `_`.
3. Write `resources/hello/resource.toml`:

   ```toml
   description = "Says hello"
   version = "1.0"
   server_scripts = ["server.luau"]
   client_scripts = ["client.luau"]
   ```

4. Write `resources/hello/server.luau` (runs on the server):

   ```lua
   register_command("hello", function(source, args)
       if source == 0 then return print("Hello, console") end
       net.emit(source, "hello:say", "Hello from the server")
   end, { help = "Get a greeting" })
   ```

5. Write `resources/hello/client.luau` (runs in each player's game):

   ```lua
   net.on("hello:say", function(text)
       ui.notify(text)
   end)
   ```

6. Start the server, or type `start hello` in its console. The log says
   `[res] hello started: ...` or `[res] hello refused: <why>`.
7. Changed a file? Type `restart hello`. Nobody has to rejoin: players get the new scripts at once.

In the game, type `/hello` in chat: a notice says "Hello from the server".

You can also let the server make a starter folder for you:

```bash
vicelink-server pkg new resources/myshop     # package.toml, server/main.luau, client/main.luau
vicelink-server pkg check resources/myshop   # reads it the way the server will and says what is wrong
```

More examples, all of them SixM's own and run unchanged in Vice Link's tests:
[`mp-server/examples/resources`](../mp-server/examples/resources): `hello`, `notes` (a database),
`lap`, `delivery` and `shop`.

## 4. The folder: resource.toml and package.toml

A resource folder has **one** of two files. Unknown keys in either refuse the resource.

### resource.toml (SixM's manifest)

```toml
description = "Says hello"
version = "1.0"
server_scripts = ["server.luau"]
client_scripts = ["client.luau"]
files = ["data.json"]      # text files client scripts read with files.read
autostart = true           # false: it starts only when you type start <name>
```

- Paths are relative, inside the folder, with `/`. No `..`, no drive letters.
- Scripts load in list order.
- Everything players get (client scripts and `files`) is text, **256 KiB** at most in total.
- `ui_page` and `voice` are read (so SixM manifests load) but do nothing yet.
- A folder with `fxmanifest.lua` or `__resource.lua` (a FiveM resource) is refused with that reason.

### package.toml (new in 0.24.0)

A folder with `package.toml` is a **package**: up to **32 MiB** and **4,096 files** for players,
with pictures, sounds and fonts allowed, file lists by pattern, and what it needs shown to the
player before they agree.

```toml
name        = "shop"                  # must be the folder's name
version     = "1.2.0"
title       = "Corner Shop"           # shown to players
description = "Buy food and tools"
authors     = ["Someone"]
server_scripts = ["server/main.luau"]
client_scripts = ["client/main.luau"]
files          = ["assets/*", "data/*.json", "**/*.ogg"]   # * and ? in a name, ** for folders
ui_page        = "ui/index.html"      # sent; pages are not shown in the game yet
autostart      = true

[client]                              # shown on the player's Server Content page
ui    = ["hud"]                       # "hud", "web"
audio = true
input = []                            # "capture": takes the mouse and keys while its page is open
natives = "none"                      # "none", "standard" or "extended": read, not used yet
```

- File types players may get: `.luau .lua .wasm .json .toml .txt .csv .html .css .js .png .jpg
  .webp .ogg .wav .ttf .otf`. Anything else (an `.exe`, a `.dll`) refuses the package.
- A pattern that matches no file refuses the package.
- Client scripts must be UTF-8 text.
- `api`, `license`, `game_builds`, `depends`, `exports`, `[permissions]`, `[settings]` and the
  `[client]` keys `fallback` and `storage` are read but do nothing yet. `stream` (game assets) is
  refused.

## 5. The API

Everything below was checked in the code. A function that is not here either does not exist or is
one of the "not yet" functions in [section 12](#12-what-is-not-on-vice-link-yet).

### Shared (server and client)

| Name | What it does |
|:--|:--|
| `resource` | This resource's name. |
| `SERVER` / `CLIENT` | `true` on that side. |
| `print(...)` | A line in the log: `[<name>] ...`. |
| `now()` | Seconds since the resource started. |
| `on(event, fn)` | A local event (see Events below). |
| `emit(event, ...)` | Fires a local event in this resource. |
| `net.on(event, fn)` | An event from the other side. On the server `fn` gets the sending player's id first. Only events a resource listens for are taken. |
| `register_command(name, fn, opts)` | `/name` runs `fn(source, args, raw)`. `opts`: `help`, `restricted`, `usage`, `details`, `complete`. See [section 10](#10-commands). |
| `set_timeout(ms, fn)`, `set_interval(ms, fn)` | A timer; returns its id. |
| `clear_timer(id)` | Stops a timer. |
| `json.encode(v)`, `json.decode(s)` | JSON text. JSON's `null` is Luau's `nil`. |

### Server

| Name | What it does |
|:--|:--|
| `players()` | Every player: `{id, name, key, dimension, zone, pos, car}`. |
| `player(id)` | One player, or `nil`. `pos` is `{x, y, z}` once the server has a position. `zone` is an older name for `dimension`. `car` is always `false` for now. |
| `net.emit(target, event, ...)` | An event to one player, or to everyone with `-1`. |
| `notice(id, text)` | A server line to one player (500 characters at most). |
| `kick(id, reason)` | Kicks a player. `true` if they were there. |
| `is_admin(id)` | `true` for Admins, Owners and the console (`0`). |
| `commands()` | Every running resource's commands. |
| `execute(line)` | Runs a console line, with every right the console has. |
| `store.get(key)`, `store.set(key, value)` | Small saved data ([section 9](#9-saving-data-store-and-database)). |
| `db.run`, `db.all`, `db.one`, `db.scalar`, `db.insert`, `db.transaction`, `db.NULL` | A SQLite database ([section 9](#9-saving-data-store-and-database)). |
| `world.get()` | `{hour, minute, minute_ms, weather, cycle, traffic, people}`. |
| `world.set_time(hour, minute)`, `world.set_weather(id)`, `world.freeze(on)` | The server's clock and weather ([section 8](#8-time-and-weather)). |
| `set_zone(id, dimension)` | Moves a player to a dimension ([section 7](#7-dimensions)). |
| `world.area`, `world.inside`, `world.inspect`, `world.move`, `world.remove`, `world.watch` | Areas ([section 6](#6-areas)). |

### Client (in each player's game)

| Name | What it does |
|:--|:--|
| `me()` | `{id, name}` of this player, or `nil`. |
| `players()` | Everyone on the server: `{id, name}`, this player included. |
| `player(id)` | `{id, name, pos}`; this player also gets `heading`. `pos` is missing until a position came. |
| `roster_session()` | `{mode, latency}`: `mode` is `"story"` or `"free"`, `latency` the ping in ms. |
| `net.emit(event, ...)` | An event to the server. |
| `commands()` | The resources' commands this player can use. |
| `files.read(path)` | The text of one of the resource's text files, or `nil`. |
| `ui.notify(text)` | A Vice Link notice on screen (300 characters at most). |
| `teleport.to(x, y, z, ground)` | Moves this player there through the sky camera, like `/tp`. `ground = true` finds the ground from above. |
| `teleport.busy()` | `true` while a teleport runs. |
| `waypoint()` | The map waypoint as `x, y, z`, or nothing. |

### Events

| Event | Side | Arguments |
|:--|:--|:--|
| `resource_started` | both | the resource name |
| `resource_stopping` | both | none |
| `player_joined` | both | server: `{id, name, key, dimension, zone}`; client: `{id, name}` |
| `player_left` | both | the same as `player_joined` |
| `player_died` | server | the player, then `{weapon, killer}` (`killer` only when the server knows another player did it) |
| `tick` | client | none; every frame |
| `server_notice` | client | the text of a server notice |

Messages between the two sides use `net.emit` and `net.on`. Start your event names with your
resource name (`shop:buy`), so two resources never mix up.

## 6. Areas

An area is a sphere the server watches. It tells your script when a player goes in or out.

```lua
local h, why = world.area({ all = true }, { x = 10, y = 20, z = 5 }, 8, "walk")
world.watch("enter", function(handle, id) notice(id, "Welcome to the shop") end)
world.watch("exit",  function(handle, id, why) print("left", id, why) end)
```

- `world.area(scope, pos, radius, mode)` returns a handle, or `nil` and why (`invalid`, `limit`).
  - `scope`: `{all = true}`, `{zone = n}` (one dimension) or `{player = id}` (only that player).
  - `radius`: 0.5 to 100 m.
  - `mode`: `"walk"` (on foot), `"drive"` (in the driver's seat) or `"any"`.
- `world.inside(handle, id)`, `world.inspect(handle)`, `world.move(handle, pos)`,
  `world.remove(handle)`.
- `world.watch("enter" | "exit", fn)` returns a function that stops watching.
- Checked five times a second from the positions players' games send. Leaving needs 0.5 m past the
  edge. A position older than 2 s, a dead player or the wrong mode counts as outside.
- 32 areas per resource. Nothing is drawn in the game.
- **A position is not proof.** A player can change their game. Don't pay out from an area alone.

## 7. Dimensions

A dimension is a separate copy of the world on the same server. Players in different dimensions do
not see or hit each other. Chat and the player list still reach everyone.

- Everyone starts in dimension `0`.
- `set_zone(id, dimension)` moves a player (0 to 65535). It returns `true` when done (or already
  there) and `false` for an unknown player or a wrong number.
- Only dimension 0 shares the game's own street people and traffic.
- A player in a race stays in the race's dimension: `set_zone` is ignored for them, and the log
  says so.
- `player(id).dimension` tells where a player is.

## 8. Time and weather

`world.set_time(hour, minute)`, `world.set_weather(id)` and `world.freeze(true or false)` make the
server own the clock and weather.

- Every 0.24.0 game follows it from then on, the first player's too. A player who joins later gets
  the time as it is then.
- The clock moves one game minute every 2 seconds, unless frozen. It is sent again every 30 s, so
  all games agree.
- Weather ids are 17 to 167 (the game's weathers).
- Each call returns `true`, or `false` and why (for example `hour 0-23, minute 0-59`).
- `world.get()` gives the server's clock. Until a script sets it: `12:00`, weather `"none"`, and the
  first player's game keeps the clock, as before.
- A 0.22.0 mod does not follow it: that player keeps their own clock and weather.
- If a game cannot set the clock or the weather, its log has a `[world_env] WARN could not ...`
  line, and it tries again.

## 9. Saving data: store and database

### store

`store.get(key)` and `store.set(key, value)` keep small data in `store.json` in the resource's
folder. `store.set(key, nil)` removes a key. The whole file is written at once, at most 4 MiB. It
is never sent to players.

### Database (SQLite)

Each resource can have its own database: `data/db/<name>.db` next to `server.ini`. The resource
name must be lowercase.

```lua
db.run("CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, text TEXT)")
db.insert("INSERT INTO notes (text) VALUES (?)", { "hi" }, function(id, err) print(id, err) end)
db.all("SELECT * FROM notes WHERE id > @min", { min = 0 }, function(rows, err) print(#rows) end)
```

| Function | Answers |
|:--|:--|
| `db.run(sql, values, cb)` | rows changed |
| `db.insert(sql, values, cb)` | the new row's id |
| `db.all(sql, values, cb)` | a list of rows |
| `db.one(sql, values, cb)` | one row or `nil` |
| `db.scalar(sql, values, cb)` | one value |
| `db.transaction(list, cb)` | `true`, or `false` and why. `list` holds SQL texts or `{query = ..., values = ...}` |

- Values: `?` in order, or named (`@name`, `:name`, `$name`). `db.NULL` is SQL's NULL.
- The callback gets the answer, or `nil` and the error. Without a callback a failure becomes the
  call's error.
- Limits: 1,000 rows, 16 KiB of SQL, 250 values, 64 statements in one transaction, 2 s for each
  request, 1 GiB for the file. No `ATTACH`, no extensions; only the resource's own tables.
- `db.thread`, `.await` and `MySQL.*` (oxmysql) are not there: use the callback form.

## 10. Commands

```lua
register_command("give", function(source, args, raw) end, {
    help = "Give a player money",
    restricted = true,                -- only Admins, Owners and the console (on the server)
    usage = "/give <id> <amount>",
    details = { "id: the player's id", "amount: dollars" },
    complete = { {}, { "100", "1000" } },   -- words Tab offers, one list per value
})
```

- `source` is the player's id, or `0` for the server console.
- A player types `/give 3 100` in chat. A client resource with that command runs it first;
  otherwise it goes to the server.
- In the server console, type the command without `/`. It runs as source `0`.
- A `restricted` command from a player who is not an Admin is refused, with a notice and a log line.

### Server console commands for resources

| Command | What it does |
|:--|:--|
| `resources` (or `refresh`) | Every folder: running, stopped, or why it can't start. |
| `start <name>` (or `ensure <name>`) | Starts it (again, if it ran: players get the new scripts at once). |
| `stop <name>` | Stops it. `stop` alone still stops the server. |
| `restart <name>` | Reads it again and starts it; nobody has to rejoin. `restart` alone or with a number is still the server's countdown. |
| `packages [list \| start \| stop \| restart <name>]` | The same commands under one name. |

## 11. Limits and safety

| | |
|:--|:--|
| One server call | 256 MiB of memory, 500 ms |
| One client call | 64 MiB of memory, 100 ms |
| Timers | 1,024 at once per resource |
| One server script | 8 MiB |
| A resource's client part | `resource.toml`: 256 KiB of text. `package.toml`: 32 MiB, 4,096 files |
| Downloads | 1 MiB/s for each player, never more than 48 pieces waiting, so the game's own messages always get through. No new byte for 30 s: the player's game gives that package up and says why. |
| Events from a player | 60 at once, then 20 a second; each up to 16 KiB. More are dropped and logged. |
| `notice` | 500 characters |
| `execute` | 16 console lines a tick; the rest wait for the next tick |
| `store.json` | 4 MiB |
| Errors in the log | the first 50 for each resource on the server (20 in a game); then they are only counted |

- A script that runs too long is stopped with an error. The resource keeps running.
- A resource whose loading fails is refused, with the file, the line and the reason.
- Scripts have no files, no network and no other programs. Built-in libraries are read-only.

**Safety rules for mod makers**

- **Check everything on the server.** A player can change their game and send any event. Use the
  `source` the server gives you, never an id inside the event.
- **Never put secrets in client scripts or `files`.** Every player gets a copy.
- `key` (a player's account) is private: never send it to players.
- `execute` runs a console line with every right the console has. Never pass it text a player wrote.

## 12. What is not on Vice Link yet

Everything else in SixM's reference **exists**, so a script that checks `if x then` or handles
`false` goes on. It answers the way SixM does where a game or server can't do it (`false`, `nil`,
`false` and `"not supported on Vice Link yet"`, or `nil, "unavailable"`). Note: `if spawn_car then`
is not enough, because it exists; check what it returns. The log names what a resource used, once:
`[res] <name> uses what Vice Link doesn't have yet: spawn_car, ui.page`.

| Not on Vice Link yet | Why |
|:--|:--|
| `spawn_car`, `remove_held_car`, `remove_object` | Vice Link's shared cars are made by a player's game; the server can't make one yet. |
| `set_zone_ambient` | Only dimension 0 shares the game's own people and traffic; other dimensions never do. |
| `world.set_traffic`, `world.set_people`, `world.set_minute_ms` | Each game keeps its own traffic and people; the clock speed is fixed (one game minute every 2 s). |
| `give_weapon`, `moderate`, `voice.*`, `chat.admin_tag` | Vice Link has its own commands for these (`/give`, `/kick`, `/ban`, voice chat). |
| `step_move_group`, `move_refused`, `world.supports`, `world.marker`, `world.route`, `world.place` | Not connected to Vice Link's map and checks yet. |
| Client: `skin.*`, `anim.*`, `car.*`, `god`, `health.*`, `map.marks`, `phone.*`, `text.*`, `input.*`, `voice.*`, `chat.*`, `playerblips.enable`, `race.*`, `execute`, `weapon_step`, `car_tool` | Each needs its own link into the game and a test in the game. |
| `ui.page`, `ui.show`, `ui.hide`, `ui.game_notice`, NUI (`SendNUIMessage`, `SetNuiFocus`, ...) | Needs pages drawn inside the game. A package's `ui_page` is sent but not shown. |
| `db.thread`, `.await`, `MySQL.*` (oxmysql) | Use the callback form. |
| FiveM resources (`fxmanifest.lua`) | Not read yet: refused with that reason. |

Nothing old is ever taken away: a resource that runs on Vice Link now runs on every later version.

## 13. Testing your mod

1. **Check the folder:** `vicelink-server pkg check <folder>` reads it the way the server will. It
   says `OK: ...` or `Not loadable: <why>`.
2. **Run it on a server:** start a server on your own PC (`vicelink-server --config server.ini`)
   and watch its console. `resources` shows each folder's state and its error count.
3. **Read the log:** `logs/server-<date>.log` next to `server.ini`. Every `print` is there as
   `[<name>] ...`, and every start, stop, refusal and error as `[res] ...`.
4. **Try it under load:** the load test starts its own server with your resources and many bots,
   and prints the server's `[res]`, `[zone]`, `[content]` and `[refused]` lines
   ([LOADTEST.md](LOADTEST.md)):

   ```bash
   cargo build --release -p vicelink-mp-server --bin vicelink-server --example loadtest
   target/release/examples/loadtest --bots 20 --secs 60 --server-exe target/release/vicelink-server --resources resources
   ```

   Its report also says how many bots got the clock and weather, and how many server notices came.
5. **Try it in the game** with at least two players for anything players see. Client scripts write
   to the player's `ViceLink.log` (`[res] ...` lines).

## 14. Publishing to players

Players install nothing. When they join, their game gets the client part of every running resource.

- **resource.toml** resources come as small text messages; no question is asked.
- **package.toml** resources: the first time a server sends packages, a **Server Content** page
  shows how many packages, their size and what they will do (run scripts, show menus, play
  sounds, ...). **Allow and Join** downloads them; **Leave Server** takes nothing. The player is
  asked again only when the same server wants to do more than before.
- Files are kept in `cache\objects` in the Vice Link data folder (normally `mods\ViceLink\`),
  shared by every server, and checked (SHA-256) when they arrive and again before they run. The
  cache keeps at most 2 GB; the oldest files go first.
- `restart <name>` sends the new version at once; players fetch only the files that changed.
- **Older mods:** a 0.22.0 mod still gets resources whose client part is small text (256 KiB at
  most). It does not get bigger packages or packages with pictures or sounds; the server log says
  so. A mod without client scripts gets nothing, and the player can still play.

## 15. Troubleshooting

Server log lines (console and `logs/`):

| Line | Meaning |
|:--|:--|
| `[res] N resource folders in ...` | The server found your `resources` folder. |
| `[res] <name> started: ...` | It runs. |
| `[res] <name> refused: <why>` | It did not start: wrong manifest, missing file, a script error with file and line, an unknown key, a FiveM folder... |
| `[res] <name>: autostart = false; type 'start <name>' to run it` | It waits for you. |
| `[res] <name> error: ...` | A script error while running. The resource keeps running. |
| `[res] <name> uses what Vice Link doesn't have yet: ...` | See [section 12](#12-what-is-not-on-vice-link-yet). |
| `[res] /<cmd> (<name>) refused for id=N: admins only` | A `restricted` command from a non-admin. |
| `[res] dropped from id=N: <why>` | A player sent too many events, or broken ones. |
| `[res] set_zone for <player> (id=N) ignored: they are in a race` | See [section 7](#7-dimensions). |
| `[res] the server's clock and weather now: ...` | A script set the time or weather. |
| `[res] <name>: <player> (id=N) has an older mod (no file fetching): ...` | That player gets no copy of a big package. |
| `[content] <player> (#N) wants N file(s), N queued` | A player's game asks for package files. |
| `[content] <player> (#N) asked for a file this server does not have (...)` | Usually a resource restarted while they downloaded. |
| `[content] <player> (#N) has every file asked for (...)` | The download is done. |
| `[zone] <player> (#N) moved from zone 0x0 to zone 0x...` | A player changed dimension. |
| `[refused] <player> (#N): <text>` | A race or duel command was refused, with the reason the player saw. |

Player log lines (`mods\ViceLink\ViceLink.log`):

| Line | Meaning |
|:--|:--|
| `[res] <name> started (N scripts, N files)` | The client part runs. |
| `[res] <name>: N files, N KiB to check against the cache` | A package asked for its files. |
| `[content] the player allowed this server's content` | The player pressed Allow and Join. |
| `[content] <name> ready: N files` | All files are here and checked. |
| `[res] <name> not started: <why>` | Refused by the player, a file was wrong, or nothing came for 30 s. |
| `[res] <name> refused: <why>` | A client script did not load (file, line, reason). |
| `[content] cache trimmed: ...` | Old files left the cache. |

**Common problems**

- *"no resource.toml in the folder"*: the file must be directly in `resources/<name>/`.
- *"package.toml names it 'x', but its folder is 'y'"*: `name` must match the folder name.
- *"a resource with a database needs a lowercase name"*: rename the folder.
- *Nothing happens in the game:* check that the player runs 0.24.0, and look for `[res]` lines in
  their `ViceLink.log`.
- *Backups:* the console `backup` does not copy `resources` or `data/db`. `vicelink-server update`
  and `deploy.sh` copy the whole data folder before an update. Copy `data/db` yourself with the
  server stopped.
