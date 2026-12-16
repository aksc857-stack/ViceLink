# Server scripts (game modes)

A server owner can add gameplay to a Vice Link dedicated server with **scripts**: small
WebAssembly (`.wasm`) programs that run **only on the server**. Players never download or run
script code.

A script runs in a closed box. It has **no** access to files, the network, the clock, other
programs or players' computers. It can only call the small `vicelink` API below, and only the
parts its manifest asks for. A script that crashes, loops forever, uses too much memory or too
much time is **turned off** with the reason in the server log and in the `scripts` console
command. The server keeps running; it never retries a broken script by itself.

## Files and settings

Next to `server.ini` there is a `scripts` folder. Each script is two files there:

- `<name>.wasm`: the program (at most 8 MiB).
- `<name>.toml`: its manifest.

`<name>` uses only `a-z`, `0-9`, `_` and `-` (up to 32). Scripts are **off by default**; list the
ones to run in `server.ini`, in the order they get events:

```ini
scripts = welcome, races
```

When a script loads, the log shows its name, version, author, **SHA-256** of the `.wasm` file
and its permissions, so the owner can check it is the file they meant.

A script may keep a small store of its own in `scripts/<name>.kv` (see `kv_*` below). The
console `backup` command copies these too.

### Manifest

```toml
# What the server shows the owner, and what this script may do.
name = "Welcome and dice"
version = "1.0.0"
author = "Someone"
api = 1
permissions = ["chat"]
```

`api` is the scripting API the script was written for (optional, `1` when missing). A server with
an older API refuses the script with "update the server to run it" instead of a confusing error.

`permissions` is required (`[]` for none). Known permissions:

| Permission | Allows |
|:--|:--|
| `chat` | `send_chat`, `broadcast` |
| `economy` | `money_get`, `money_give`, `money_take` |
| `teleport` | `teleport` |
| `kick` | `kick` |
| `timers` | `timer_set`, `timer_cancel` |

Reading players (`player_*`), the event text (`event_str`), `log`, `random` and the script's own
store (`kv_*`) need no permission. An unknown key or permission stops the script from loading,
with the reason in the log.

### Console

| Command | What it does |
|:--|:--|
| `scripts` | Lists each script: running or OFF with the reason, name, version, author, permissions, start of the SHA-256, actions refused by the rate limit. |
| `scripts reload` | Saves the stores, reads every listed script again from disk and starts it (timers start again). Use it after replacing a `.wasm`. The list itself is read from `server.ini` at start. |
| `scripts off <name>` | Turns one script off until the next reload. |

## Limits

| Limit | Value | When it is passed |
|:--|:--|:--|
| Instructions per call | 2,000,000 (20,000,000 for loading) | The script is turned off: "ran more than ... instructions in one call (an endless loop?)" |
| Wall time per call (watchdog) | 50 ms | Turned off: "one call took ... ms" |
| Wall time per second, all calls | 200 ms | Turned off: "used ... ms of server time in one second" |
| Memory | 16 MiB | `memory.grow` answers `-1` (the script may go on). A module that starts with more does not load. |
| Call depth | wasmi's stack limit | Turned off: "recursed too deep" |
| Outgoing actions (chat, broadcast, money, teleport, kick) | 20 per second per script | The call answers `-2` (`E_RATE`). |
| `log` lines | 10 per second per script | `-2` |
| Text (chat, kick reason, log) | 512 bytes, UTF-8 | `-3` (`E_ARG`); control characters are removed |
| Timers | 16 at once, 100 ms to 24 h | `-6` / `-3` |
| Store | key 1..64 bytes, value up to 4096 bytes, 64 KiB in all | `-3` / `-6` |

A `(ptr, len)` that points outside the script's memory is a bug in the script: it **traps** and
the script is turned off ("... memory range ... is outside the script's memory").

Any other trap (`unreachable`, division by zero, out-of-bounds memory access, a call to a missing
table entry) turns the script off with "crashed: ...". Actions a call asked for are only applied
if the call finished: a call that crashed changes nothing (except what it already wrote to its
store).

## The safety rule

These hold for every Vice Link version and every future API:

1. **Wasm scripts stay on the server.** The `.wasm` scripts on this page run only inside the server.
2. **Code a player's game runs is sandboxed.** A server may send its players the client scripts of
   its [resources](MODDING.md) (Luau, as SixM does). They run in SixM's sandbox: no files, no network,
   no processes, 64 MiB and 100 ms a call, and only the functions listed in MODDING.md. A bad server
   can show wrong text or ask for a wrong teleport, never read or change the player's PC.
3. **Ownership lives on the server**: money, items, cars and homes a script gives are stored by the
   server, so a player cannot fake them. A server checks every event a player's script sends.
4. A mod listed by a server (name, page, SHA-256) is **information** for players; Vice Link never
   downloads or installs a DLL.

## Updates and compatibility

- **Nothing is forced.** A server owner may stay on an older server version as long as they like;
  `update` is their choice. Their scripts keep working.
- **Nothing is taken away.** A new API only adds calls, events and permissions. A script written
  for API 1 runs on every later server without changes. If something must ever change, the old
  form keeps working next to the new one.
- **Every change is announced** for server owners and script makers: in [CHANGELOG.md](../CHANGELOG.md)
  under "For server owners and script makers", and in the API history below.

### API history

| API | Server version | Added |
|:--|:--|:--|
| 1 | 0.20.0 | Everything on this page except `on_race`. |
| 2 | 0.20.3 | `on_race`: races opening, starting, checkpoints, finishes and ends. |

The Wasm API is unchanged by SixM-style resources: those are Luau scripts in `resources/` with
SixM's own API, described in [MODDING.md](MODDING.md).

## The ABI

All numbers are WebAssembly `i32`, except amounts (`i64`) and positions (`f32`). Player ids are
the server's session ids (`1..65535`); `0` is never a player. A string is passed as a pointer and
a length in bytes into the script's exported `memory`.

### Exports (events the server calls)

Every export is optional. The script must export `memory` if it uses any call with a pointer.

| Export | Signature | When |
|:--|:--|:--|
| `on_load` | `()` | Once after loading (and after each reload). The player list is empty here; what it sends goes out at the next tick. |
| `on_player_join` | `(id, number)` | A player joined. `number` is the player's number on this server, or `0` while their account is still being checked. Name: `event_str(0)`. |
| `on_player_leave` | `(id)` | A player left (they are no longer in the player list). |
| `on_chat` | `(id) -> i32` | A public chat line. Text: `event_str(0)`. Return `1` to block it (nobody sees it, later scripts do not get it), `0` to let it through. |
| `on_command` | `(id) -> i32` | A `/command` the server itself does not know. Command, lowercase, without `/`: `event_str(0)`; the rest: `event_str(1)`. Return `1` if this script handled it (later scripts do not get it), `0` if not (if no script takes it the player gets "Unknown command"). Server commands (`/login`, `/w`, `/pay`, ...) never reach scripts. |
| `on_death` | `(victim, killer, weapon)` | A player died. `killer` is a player the server vouches for (PvP rules and duels checked), else `0`. `weapon` is the game's weapon hash. |
| `on_race` | `(what, race, player, a, b)` | API 2. A race moment. `what`: `0` opened (`player` organizes, `a` = 1 if open to everyone), `1` the count started (`a` = racers), `2` `player` passed checkpoint `a` (from 0) of `b`, `3` `player` finished in place `a` after `b` ms, `4` ended (`a` = how many finished; the reason: `event_str(1)`). Track name: `event_str(0)`. `player` is `0` for `1` and `4`. |
| `on_tick` | `()` | Once a second. |
| `on_timer` | `(tag)` | A timer set with `timer_set` is due. |

A WebAssembly start function runs at load like `on_load`.

### Imports (module `vicelink`)

| Import | Signature | Answer |
|:--|:--|:--|
| `log` | `(ptr, len) -> i32` | Writes `[script <name>] text` to the server log. |
| `event_str` | `(index, ptr, cap) -> i32` | Copies up to `cap` bytes of the current event's text `index` (0 or 1) to `ptr`; answers its full length (call again with a bigger buffer if it is larger than `cap`). |
| `send_chat` | `(to, ptr, len) -> i32` | A server line to player `to`. Needs `chat`. |
| `broadcast` | `(ptr, len) -> i32` | A server line to everyone. Needs `chat`. |
| `money_get` | `(id, bank) -> i64` | Cash (`bank = 0`) or bank (`bank = 1`). Needs `economy`. |
| `money_give` | `(id, amount: i64, bank) -> i32` | Adds `1..=1,000,000,000,000` to cash or bank. Needs `economy`. |
| `money_take` | `(id, amount: i64, bank) -> i32` | Takes it; `-5` (`E_MONEY`) if the player has less. Needs `economy`. |
| `teleport` | `(id, x: f32, y: f32, z: f32) -> i32` | Sends the player to a map position (they travel through the sky camera). `-8` if their mod is too old. Needs `teleport`. |
| `kick` | `(id, ptr, len) -> i32` | Kicks with a reason. Done at the next server tick (20 ms). Needs `kick`. |
| `player_count` | `() -> i32` | Players connected. |
| `player_id_at` | `(index) -> i32` | Id of the player at `index` (`0..player_count`), or `-4`. |
| `player_name` | `(id, ptr, cap) -> i32` | Copies the name; answers its full length. |
| `player_number` | `(id) -> i32` | The player's number on this server (`0` = not known yet). |
| `player_pos` | `(id, ptr) -> i32` | Writes x, y, z as three little-endian `f32` (12 bytes) to `ptr`; `-7` if no position is known yet. |
| `timer_set` | `(delay_ms, tag) -> i32` | Calls `on_timer(tag)` after `delay_ms` (100 ms to 24 h). Needs `timers`. |
| `timer_cancel` | `(tag) -> i32` | Cancels every timer with `tag`; answers how many. Needs `timers`. |
| `kv_get` | `(key_ptr, key_len, ptr, cap) -> i32` | Copies the value; answers its full length, `-7` if there is none. |
| `kv_set` | `(key_ptr, key_len, val_ptr, val_len) -> i32` | Stores a value (saved to disk within a second, crash-safe). |
| `kv_delete` | `(key_ptr, key_len) -> i32` | `0`, or `-7` if there was none. |
| `random` | `(n) -> i32` | A number in `0..n` (not for secrets). |

### Answer codes

| Code | Name | Meaning |
|:--|:--|:--|
| `>= 0` | | Done (or a length / count / value). |
| `-1` | `E_PERMISSION` | The manifest does not ask for this permission (logged once). |
| `-2` | `E_RATE` | Rate limit for this second reached. |
| `-3` | `E_ARG` | Bad argument: text too long or not UTF-8, amount out of range, bad position, bad delay. |
| `-4` | `E_PLAYER` | No such player. |
| `-5` | `E_MONEY` | Not enough money. |
| `-6` | `E_FULL` | Too many timers, or the store is full. |
| `-7` | `E_MISSING` | No such key / no position yet. |
| `-8` | `E_UNSUPPORTED` | The player's mod cannot do it. |

### What a call sees

During one event every script sees the same player list, taken when the event started. Money a
script gives or takes shows in that list at once (a second `money_take` sees the first), and the
server applies it, chat and teleports right after the call. Kicks wait for the next tick, so the
player list never changes under a running event.

## Writing a script in Rust

`mp-server/scripts-example` is a complete script (a welcome line and `/dice [sides]`):

```sh
rustup target add wasm32-unknown-unknown
cd mp-server/scripts-example
cargo build --release --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/welcome.wasm welcome.toml <server folder>/scripts/
```

then `scripts = welcome` in `server.ini` and restart (or `scripts reload` if it was listed).
Imports are declared as:

```rust
#[link(wasm_import_module = "vicelink")]
unsafe extern "C" {
    fn send_chat(to: i32, ptr: *const u8, len: i32) -> i32;
}
```

and events as `#[unsafe(no_mangle)] pub extern "C" fn on_player_join(id: i32, number: i32)`.
Build for `wasm32-unknown-unknown` (not WASI: a WASI import such as `fd_write` stops the script
from loading). Any language that compiles to WebAssembly works the same way.

## Why WebAssembly with wasmi

The server runs scripts in [wasmi](https://github.com/wasmi-labs/wasmi), a WebAssembly
**interpreter** written in Rust:

- **Fuel metering** counts instructions exactly, so an endless loop stops at the same point on
  every machine, with no extra thread or signal.
- **No JIT**: nothing is compiled to machine code at run time, a smaller attack surface, and it
  builds the same for the Linux Docker image and for Windows with no C toolchain.
- **Small**: it adds little to the server binary; scripts are short event handlers, so the
  speed of an interpreter is enough.

Wasmtime would run faster, but it is a much larger dependency with a JIT and platform-specific
code, which this job does not need.

The scripting support is the `scripts` cargo feature of `vicelink-mp-server` (on by default).
