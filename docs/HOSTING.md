# Hosting an always-on Vice Link server

This guide is for anyone who wants a Vice Link server that runs day and night, on their own computer or on a rented server (VPS).

The server is one small program, `vicelink-server`. It does not need the game or a graphics card.

## Pick your way

| | Best for | Runs while |
| --- | --- | --- |
| **A. Host from the game** | Playing with friends tonight | Your game is open |
| **B. Your own Windows PC** | A server that stays on at home, or a Windows VPS | The PC is on |
| **C. A Linux VPS** | A public server, day and night | Always |

This guide is for Vice Link **0.24.0**. Players with 0.24.0 or 0.22.0 can join a 0.24.0 server (both use protocol 7), but races, server mods and the server's own clock and weather need 0.24.0. Players with 0.21.0 or older are told to update. Install: see the [README](../README.md#install). [العربية](HOSTING.ar.md)

### A. Host from the game (one click)

1. Press **F11** and open **Online**, then **Host a Free Roam Game** (or **Co-op Story**, then **Host a Co-op Game**; Co-op is Experimental).
2. Optional: **Host Rules** sets PvP, duels, the world, a password, **Public** (show it in the Server Browser) and **Cloudflare Tunnel**.
3. Press **Start Hosting**. With the tunnel on (the default) you get a `https://…trycloudflare.com` link; your IP stays hidden and you need no router change.
4. Press **Copy Link** and send it to your friends. They paste it on **Online → Join by Link**. If you turned on **Public**, they also find you in the **Server Browser**.
5. While you host, **Your Server** on the home page shows the link and the status, and **Stop Hosting** ends it. The server stops when you close the game.

The tunnel needs `cloudflared.exe`, which comes in the FULL zip. Server mods ([MODDING.md](MODDING.md)) do not run in a game hosted this way: they need a dedicated server (B or C).

### B. An always-on server on your own Windows PC

1. Take the `server` folder from the Vice Link FULL zip and put it somewhere fixed, for example `C:\ViceLink\server`. It already holds `Setup-ViceLink-Server.cmd` and `Setup-ViceLink-Server.ps1`.
2. Double-click `Setup-ViceLink-Server.cmd` and allow administrator rights. Answer the questions: server name, most players, owner, listed or not.
3. It writes `server.ini` (with a strong admin password, shown once), opens **UDP 27460** in Windows Firewall, and adds the task **Vice Link Server**, which starts the server with Windows.
4. For a listed server, give your internet address (`IP:27460`) and forward **UDP 27460** in your router to this PC. A dedicated server is plain UDP only, so a listed server needs its address: the setup stops if you leave it blank. Can't forward a port? Host from the game instead (A).
5. Send commands by writing them into `console.cmd` beside `server.ini`. Players find you in the Server Browser, or join with the line the `invite` command prints.

Details: [section 4](#4-windows-spare-computer-or-windows-vps). To start it by hand instead: `vicelink-server.exe --config server.ini` (the first start writes `server.ini` with the defaults; type `help` in the window).

### C. Any Linux VPS (Debian or Ubuntu)

1. Rent a VPS with Debian 12 or Ubuntu 24.04 and add your SSH key when you create it.
2. Log in and run the setup once (SSH keys only, firewall with only SSH and UDP 27460, security updates, Docker):

   ```bash
   sudo apt-get update && sudo apt-get install -y git
   sudo git clone https://git.gtahub.st/NextMP/ViceLink.git /opt/vicelink/src
   sudo bash /opt/vicelink/src/mp-server/deploy/setup-vps.sh
   ```

3. Put your VPS address and a name in `/opt/vicelink/src/mp-server/deploy/.env`: `PUBLIC_ADDRESS=<your VPS IP>:27460` and `SERVER_NAME=...`.
4. Start a release: `sudo /opt/vicelink/src/mp-server/deploy/deploy.sh v0.24.0`. When it says `Deployed`, the server runs, is listed, and comes back by itself after a crash or a reboot.
5. Later updates are the same command with the new tag: players get a countdown, and a failed update rolls back.

No Docker? `setup-vps.sh --no-docker` and then `install.sh` install a ready, signed program as a systemd service ([section 3.3](#33-without-docker-systemd-one-script)). Full steps: [section 3](#3-linux-vps-recommended).

## 1. What you need

| | |
| --- | --- |
| **A machine that stays on** | A spare computer or a VPS. Linux (Debian or Ubuntu) or Windows. |
| **A public IPv4 address** | Players connect to `IP:port`. A VPS has one. At home, your router must give you a real public IP (not shared with other homes, called CGNAT). |
| **One open UDP port** | `27460` by default, open in the firewall (and forwarded in the router at home). |
| **Optional: a domain name** | A name like `play.example.com` pointing at your IP is easier to share than numbers. |

**Size.** The server keeps the game logic on one thread and sends packets from up to 4 more. Most of its work is *sending*: every player's moves go to every other player close by, so the traffic grows with the square of a crowd. The figures below are **estimates**, from a load test on one desktop PC (loopback network, bots on the same PC; [LOADTEST.md](LOADTEST.md)), not from real players on a VPS yet. Measure your own machine with the load test before you promise 200 players.

| Players | CPU (estimate) | RAM | Upload when everyone plays together (worst case) | Upload when spread over the map |
| --- | --- | --- | --- | --- |
| up to 32 | 1 vCPU | 512 MB | about 100 Mbit/s | 5 to 20 Mbit/s |
| up to 64 | 2 vCPU | 1 GB | about 400 Mbit/s | 20 to 60 Mbit/s |
| up to 200 | 4 dedicated vCPU or more | 2 GB | more than 1 Gbit/s | 100 to 300 Mbit/s |

- Measured on the test PC: 50 bots in one crowd used 0.6 to 1.3 cores and sent 252 Mbit/s; 200 bots in 4 crowds of 50 used about 3.7 cores and sent about 1 Gbit/s, more than the PC's loopback could carry without dropping some packets. A real network adds about 28 bytes per packet on top.
- A crowd is what costs: 200 players spread over the map need far less than 200 players in one street.
- Building the server on the VPS (`deploy.sh`) needs about 2 GB of RAM (or swap). `install.sh` downloads a ready program instead.
- Disk: about 10 GB free for the system, logs (14 days) and backups. Monthly traffic depends on play time: check your VPS's traffic allowance.
- The public server list accepts servers with up to 200 players, the same limit as the server.

## 2. How players connect

- **Server Browser** (in the Vice Link menu): if the server is public and listed, it shows up there by itself.
- **Join by Link**: players type `IP:27460` (or `play.example.com:27460`). The console command `invite` prints the exact line to send a friend.

### Your page in the server list

With `public = true` and a server list address, the browser shows more than the name. Everything below goes in `server.ini` and is optional. A wrong line is reported when the server starts and left out.

| Setting | What it does |
| --- | --- |
| `description = ...` | One line, up to 200 characters. Do not use `;` in it: everything after `;` is a comment. |
| `tags = roleplay, events` | Up to 5 of: `roleplay`, `coop`, `pvp`, `freeroam`, `racing`, `drift`, `duel`, `chill`, `hardcore`, `events`. |
| `website = https://...` | Your rules page or Discord invite. Only `https://` addresses with a domain name. |
| `icon = icon.png` | Your server's logo: PNG (a transparent background is fine) or GIF (animated GIFs play), at most 64 KB and 256x256 pixels. Put it next to `server.ini` or give a full path. It is uploaded when the server starts, and again a few seconds after you replace the file (at most once a minute). Since 0.24.0 the Server Browser shows it: a small logo next to your server's name, and a bigger one in the server's details. The game decodes it itself, keeps up to 36 frames of a GIF, and shows the server's first letter until the logo has arrived. A square picture looks best. |
| `show_address` | A dedicated server is plain UDP (section 9), so its `IP:port` is how players join and is always listed. `show_address = false` stops the server with a message. |
| `mod = name \| version \| page \| sha256` | A mod players need, one line each, up to 20. The page must be on `github.com` or `git.gtahub.st`; players download the mod from there, never from your server, and check its SHA-256. Get the SHA-256 of the file you tested with: `Get-FileHash file.asi` on Windows, `sha256sum file.asi` on Linux. |

The list also shows by itself: how long the server has been up, whether it has a join password (only yes or no, never the password), and which game features it offers, so a player's mod can tell whether everything works with their version.

### server.ini at a glance

The first start writes `server.ini` with every setting and a comment for each. The server reads it each time it starts. The main settings:

| Setting | Default | What it does |
| --- | --- | --- |
| `name` | `Vice Link Server` | The name in the Server Browser (up to 64 bytes). |
| `port` | `27460` | The UDP port. |
| `max_players` | `8` | 1 to 200. More than 64 needs a strong machine (section 1). |
| `public` | `false` | `true` lists the server in the Server Browser (with a server list address). |
| `admin_password` | empty | `/login <password>` makes a player Admin until they leave. Must be strong. |
| `password` | empty | Join password. Change it live with `password <new>`. |
| `private` | `false` | Nobody joins without `password`; the server does not start without one. |
| `server_accounts`, `account_approval` | `false`, `open` | The server's own accounts (see Server accounts). |
| `owners` | empty | Owner account ids, for example `fluxer:123`. |
| `free_tools` | `true` | Players may give themselves weapons, spawn cars and teleport to their waypoint. |
| `duel`, `duel_first_to`, `duel_arena_m`, `duel_minutes`, `duel_weapons`, `duel_loadout` | `true`, `10`, `60`, `30`, `own` | 1v1 duels (Experimental). |
| `races`, `race_makers` | `true`, `all` | Races (Experimental); who may save tracks: `all`, `signed_in` or `staff`. |
| `tdm`, `tdm_kills`, `tdm_minutes`, `tdm_team_max`, `tdm_respawn_s`, `tdm_enemy_blips`, `tdm_loadouts` | `true`, `50`, `10`, `8`, `5`, `shooting` | Team Deathmatch (Experimental, 0.25.0): kills to win (5-500), minutes (2-60), players per team (1-16), seconds before a respawn (2-20), when enemies show on the map (`never`, `shooting` or `always`), and the weapon sets players pick from (`Rifle:298d4e30+362c337e, SMG:241c85a2`, at most 6 sets). Maps are kept in `tdm_maps.txt`; players make them in the menu. |
| `coop` | `false` | Co-op story mode (Experimental), 6 players at most. |
| `teleport` | `ask` | `/tp` to a player: `off`, `ask` or `on`. |
| `voice_range_m` | `60` | Voice range in metres (0 turns voice off). |
| `scripts` | none | Owner WebAssembly scripts ([SCRIPTING.md](SCRIPTING.md)). |
| `log_days` | `14` | Days of log files kept in `logs/` (0 = console only). |
| `description`, `tags`, `website`, `icon`, `mod` | none | Your page in the server list (above). |
| `tunnel` (in `[network]`) | `false` | Ignored on a dedicated server, with a warning (section 9). |

Files next to `server.ini` that you write yourself:

| File or folder | What it is |
| --- | --- |
| `rules.txt` | Server rules every player agrees to (see Server rules). |
| `resources/` | Server mods: one folder per mod ([MODDING.md](MODDING.md)). The server makes none by itself. |
| `scripts/` | Owner WebAssembly scripts ([SCRIPTING.md](SCRIPTING.md)). |
| `icon.png` or `icon.gif` | Your logo, if `icon =` names it. |

### Server mods (resources)

A dedicated server runs SixM-style mods from the `resources` folder next to `server.ini`. Every folder there starts with the server. Players install nothing: their game gets each mod's client part when they join, and asks them first for bigger packages. Console: `resources`, `start <name>`, `stop <name>`, `restart <name>`. Each mod with a database keeps it in `data/db/<name>.db`. The full guide is [MODDING.md](MODDING.md).

## 3. Linux VPS (recommended)

A VPS gives a fixed address and plain UDP straight to the server, which is the smoothest way to play.

### 3.1 First time (about 15 minutes)

1. Create the VPS with Debian 12 or Ubuntu 24.04 and **add your SSH public key** when you create it.
2. Log in as root, or as the image's own user if root login is turned off (often `debian` on Debian images and `ubuntu` on Ubuntu cloud images), and run the setup script once:

   ```bash
   sudo apt-get update && sudo apt-get install -y git
   sudo git clone https://git.gtahub.st/NextMP/ViceLink.git /opt/vicelink/src
   sudo bash /opt/vicelink/src/mp-server/deploy/setup-vps.sh
   ```

   Run from `debian` or `ubuntu` it makes that user the admin user (`--user NAME` chooses another; as root the default is `deploy`). A copy from Windows with CRLF line ends fixes itself. It creates the user if needed, turns on key-only SSH and turns off root login (only after it confirmed `deploy` has a working key, so you are never locked out), opens only SSH and UDP 27460 in the firewall, turns on automatic security updates, installs Docker and creates `/opt/vicelink/data`. You can run it again at any time; it skips what is already done.
3. **Test the new login in a second window before closing the first:** `ssh <admin user>@<your VPS IP>`.
4. Set your server's address and name:

   ```bash
   sudo nano /opt/vicelink/src/mp-server/deploy/.env
   ```

   Set `PUBLIC_ADDRESS=<your VPS IP>:27460` and `SERVER_NAME`. Find the IP with `curl -4 https://ifconfig.me`.
5. Build and start a release tag:

   ```bash
   sudo /opt/vicelink/src/mp-server/deploy/deploy.sh <tag>
   ```

   When it prints `Deployed <tag>`, the server runs and comes back by itself after a crash or a reboot.

### 3.2 Day to day

| What | Command |
| --- | --- |
| Live log | `sudo docker logs -f vicelink-mp` |
| Log files (one per day, kept 14 days; at most 50 MB per run, then warnings only; codes in [LOG_CODES.md](LOG_CODES.md)) | `/opt/vicelink/data/logs/` |
| Console | `sudo docker attach vicelink-mp`, leave it with **Ctrl+P then Ctrl+Q** (Ctrl+C stops the server) |
| One command without the console | `echo "say Back in 5 minutes" \| sudo tee /opt/vicelink/data/console.cmd` |
| Stop / start | `cd /opt/vicelink/src/mp-server/deploy && sudo docker compose stop` / `sudo docker compose up -d` |

Everything the server keeps is in `/opt/vicelink/data`: `server.ini` (settings), `bans.txt`, `economy.txt` (money and weapons of every player), `players.txt` (player numbers), `staff.txt` (staff roles), `audit.txt` (what the staff did), `reports.txt` (player reports), `races.txt` (race tracks and best times), `rules.txt`, `server_accounts.txt`, `server.id` (the server's identity in the public list), `server.key` (its encryption key), `resources/` (server mods), `data/db/` (the mods' databases), `logs/` and `backups/`. Settings in `.env` (name, players, listed, address) win over the same settings in `server.ini`.

The container is read-only except `/data`. Since 0.24.0 it also has a small `/tmp` in memory (16 MB): the server-list logo is uploaded through a temporary file, and the mods' SQLite databases may need temporary files. Without it the logo upload fails. `deploy.sh` uses the new `docker-compose.yml` by itself; if you run your own compose file, add the same `tmpfs` line.

### 3.3 Without Docker (systemd, one script)

`install.sh` installs the server as a systemd service, with no Docker and no build:

```bash
sudo bash setup-vps.sh --no-docker     # optional: SSH keys only, firewall, security updates
sudo bash install.sh                   # asks: server name, most players, owner, listed or not
```

It downloads the newest release for the machine, checks its signature and SHA-256 (it refuses anything unsigned or changed), creates the user `vicelink`, writes `/opt/vicelink/data/server.ini` with a strong admin password (shown once), writes the server list settings to `/opt/vicelink/server.env`, installs and starts the service `vicelink-server`, and opens the UDP port in ufw or firewalld. `--binary ./vicelink-server` installs a program you built yourself (`cargo build --release -p vicelink-mp-server`); `--yes` takes the defaults without asking (see `--help`). Running it again keeps the settings, the data and the program.

| What | Command |
| --- | --- |
| Live log | `journalctl -u vicelink-server -f` |
| Console | `echo "say hello" \| sudo tee /opt/vicelink/data/console.cmd` |
| Stop / start | `sudo systemctl stop vicelink-server` / `sudo systemctl start vicelink-server` |
| Update | `sudo /opt/vicelink/bin/vicelink-server update --config /opt/vicelink/data/server.ini` (section 6) |

The server uses the system `curl` for https on Linux (`install.sh` installs it).

## 4. Windows (spare computer or Windows VPS)

1. Put the `server` folder from the Vice Link FULL package somewhere fixed, for example `C:\ViceLink\server`. `Setup-ViceLink-Server.cmd` and `Setup-ViceLink-Server.ps1` are already in it.
2. Double-click `Setup-ViceLink-Server.cmd` and say yes when Windows asks for administrator rights. It asks the server name, the most players, the owner's name and whether to be listed, then:
   - writes `server.ini` with a strong admin password (shown once; an existing `server.ini` is kept),
   - opens the UDP port in Windows Firewall,
   - writes `run-server.cmd` and the task **Vice Link Server**, which starts the server with Windows (nobody needs to log in) and starts it again after a crash, an update or `restart` (not after `shutdown` or `stop`, see 5.1). Running the setup again also upgrades a `run-server.cmd` from an older setup, which started the server again after every stop.

   Listed servers give their internet address (forward UDP 27460 in the router to this computer). A dedicated server is plain UDP only (see section 9). `Setup-ViceLink-Server.cmd -DryRun` only shows what it would do. Running it again is safe.
3. A task has no window, so use `console.cmd` for commands: put one command per line in `C:\ViceLink\server\console.cmd` (for example `echo say hello> C:\ViceLink\server\console.cmd`). Results go to the log in `logs\`.
4. Stop it: `shutdown` (with a countdown) or `stop` in `console.cmd`; it stays stopped until Windows starts again or you run `Start-ScheduledTask "Vice Link Server"`. Or `Stop-ScheduledTask "Vice Link Server"` in PowerShell.

## 5. The console

Every line typed in the console (or written to `console.cmd`) runs as the owner, without `/login`:

| Command | Does |
| --- | --- |
| `status`, `players` | Server state (uptime, players, mods on, a pending restart, the last restart and its reason), who is online |
| `who` | Who can join right now, and why |
| `invite` | The line to send a friend |
| `say <text>`, `announce <text>` | Message to everyone as "Server" |
| `kick <player> [reason]` | Kick (they can join again) |
| `ban <player> [30m\|2h\|7d\|2w\|perm] [reason]`, `unban <name\|number\|#ban id>`, `bans` | Bans with an end time and a reason (no time = permanent). `ban` also works for someone offline, by player number or name |
| `player <number>` | Who has that player number, their role and ban |
| `staff`, `staff add <player> <role>`, `staff remove <player>`, `staff perms <player> +ban -kick` | Staff (see below) |
| `audit [n]`, `undo <id>`, `reports [n]` | What the staff did, undo it, player reports |
| `password <new>`, `password off` | Change the join password now (saved to `server.ini`; see Private server) |
| `rules`, `rules add <line>`, `rules remove <n>`, `rules clear`, `rules reload` | The server rules every player agrees to (see Server rules) |
| `accounts`, `accounts approve\|deny\|allow\|remove <name>` | Server accounts and join requests (see Server accounts) |
| `money <player>`, `inv <player>`, `give`/`take <player> cash\|bank <amount>`, `give`/`take <player> weapon <name>` | Economy |
| `save` | Write bans, economy and script data to disk now |
| `perf` | Load since the last `perf`: CPU, packets and bytes per second in and out, tick times, dropped packets |
| `backup` | Copy `server.ini`, `bans.txt`, `economy.txt`, `players.txt`, `staff.txt`, `audit.txt`, `reports.txt`, `races.txt`, `rules.txt`, `server_accounts.txt`, `server.id`, `server.key` and the scripts' `.kv` stores to `backups/<date>_<time>/` (the last 14 are kept). Not `resources/` or `data/db/` |
| `resources`, `start <name>`, `stop <name>`, `restart <name>`, `packages` | Server mods ([MODDING.md](MODDING.md)). `stop` and `restart` with a mod's name act on that mod; alone they still act on the server |
| `sendlogs [note]` | An encrypted log report for the Vice Link team in `reports/` ([REPORTS.md](REPORTS.md)); nothing is uploaded |
| `restart [seconds] [reason]` | Countdown for every player ("Server restarting in 60 s: <reason>"), then save, backup and start again (see 5.1). Default 60 s, at most 3600 |
| `shutdown [seconds] [reason]` | The same, then the server stays stopped |
| `cancel` | Stop a restart, shutdown or update countdown |
| `mods`, `mods on <name>`, `mods off <name>` | Owner scripts and listed mods, on or off (see 5.2) |
| `update-notice <seconds> <reason>` | Countdown for every player ("Server update in 60 s: <reason>" at 60, 30, 10, 5 to 1 s), then a clean restart |
| `update-cancel` | Stop the update countdown |
| `stop` | Clean stop at once, no countdown |

`<player>` is a name, a Player ID (`17` or `ID17`, shown in `/players`) or `#` and the session id.

Staff in game use the same commands with `/` in front (`/ban 17 7d spam`), as far as their role allows. `/help` shows each player only what they may do.

### 5.1 Restart and shut down

`restart`, `shutdown`, `cancel` and `mods` need the `server_control` permission: owners have it, an Admin only if an owner gives it (`staff perms <player> +server_control`). Every use is in `audit.txt`.

1. Every player sees the countdown (banner and chat). If nobody is on the server it ends at once.
2. At the end the server saves everything and makes a backup. **If saving or the backup fails, the restart is cancelled**, everyone is told why, and the server keeps running.
3. Then it stops cleanly. A restart exits with code **75**, a shutdown (and `stop`) with **0**.

| Runs under | `restart` (exit 75) | `shutdown` (exit 0) |
| --- | --- | --- |
| Docker (`deploy/docker-compose.yml`, `restart: unless-stopped`) | Started again | **Refused**: Docker starts it again after any exit. Stop it on the host: `docker compose stop` |
| systemd (`deploy/vicelink-server.service`: `Restart=on-failure`, `RestartForceExitStatus=75`) | Started again (with a new binary if you copied one in) | Stays stopped (`systemctl start vicelink-server` brings it back) |
| Windows `run-server.cmd` (written by `Setup-ViceLink-Server`) | Started again | Stays stopped |
| Nothing (started by hand) | Prints "Restart requested: start the server again" and exits | Exits |

A crash (any other exit code) is started again by all three. The compose file, the unit and `run-server.cmd` set `VICELINK_SUPERVISOR`, which `status` shows; a server started some other way says nothing restarts it. A unit or `run-server.cmd` from before this version started the server again after every exit, so `shutdown` came back after 3 s: run `install.sh` or `Setup-ViceLink-Server.cmd` again (or copy the new unit) to upgrade it. A crash loop is bounded: systemd gives up after 5 failed starts in 2 minutes, `run-server.cmd` after 5 crashes in a row, and both stop at once on wrong settings (exit 2).

In the game (when you host from the Vice Link menu) `restart` stops your server and hosts again with the same settings, and you join it again; `shutdown` ends hosting. With a tunnel the link changes after a restart: send friends the new one.

### 5.2 Mods on and off

`mods` lists the owner scripts (the `.wasm` files in the `scripts` folder; on = listed in `scripts =`) and the listed mods (`mod = name | version | page | sha256` lines), each on or off with its SHA-256.

- `mods on <name>` / `mods off <name>` change `server.ini` (comments and every other line are kept, and the file is replaced in one step so it is never half written) and are written to `audit.txt`.
- **Scripts** start or stop at once: no restart needed. A script that can't start is refused with the reason, and `server.ini` is not changed.
- **Listed mods** are what players download, so the server list shows the change only after a restart (`restart 60 New mods`). Off means the line is kept but commented out (`; mod = ...`); `on` puts it back after checking it.
- A name that is not a script or a listed mod is refused.

### Staff, bans and reports

- **Roles:** Owner > Admin > Moderator > Helper.
  - Owner: everything. Admin: everything except changing the staff and server control (restart, shutdown, mods). Moderator: kick, ban (up to 30 days), unban, tp, bring, spectate, invisible, inventory, announce, logs, mute. Helper: kick, tp, spectate, logs, mute.
  - Change one member: `staff perms <player> +ban_perm -kick`. Permissions: `kick ban ban_perm unban tp bring invisible noclip spectate economy see_inventory announce rules staff logs update server_control mute accounts` (`edit_rules` is another name for `rules`). Admins have `accounts` by default; moderators and helpers do not.
  - Nobody acts on someone of the same or a higher rank. Only the console acts on an owner.
- **Owners** are set in `server.ini`: `owners = fluxer:123, fluxer:456`. A signed-in player sees their id with `/whoami`. Other staff: `staff add <player> admin|moderator|helper` (kept in `staff.txt`).
- Staff are known by their Vice Link account. A server with no account checks knows them by name only: a name alone gives nothing, the saved role counts only after `/login` with the admin password, and anyone who has that password can reach Admin under another name. For real ranks keep account checks on.
- `admin_password` still works: `/login <password>` makes a player Admin until they leave.
- **Bans** hold the account, the name and the address. A banned player sees until when and why. Timed bans end by themselves.
- **`audit.txt`** has one line per staff action. `undo <id>` reverses a ban, an unban or a staff change (a kick can't be undone).
- **`/report <player> <what happened>`** (once a minute per player) goes to `reports.txt` and to staff online with the `logs` permission.

### The in-game console (staff tools)

- The chat key opens the console on its text box. **Up** goes to the tab row; **Left/Right** switch tabs. Everyone has **Console | Players | Server | Report**. Staff also get **Moderation | Bans | Staff | Rules | Logs**, each only with the permission for it. The tabs only show buttons: the server checks every action again.
- **Players:** search, then pick a player: ping and time here (from the server), kills/deaths (said by the players), money (server) and weapons (said by the player) for staff with `see_inventory`. Buttons: go to, bring, spectate, kick, mute, ban with a time and reason.
- **`/mute <player> [10m|1h|1d] [reason]`**, **`/unmute <player>`** (`mute` permission): no chat, whispers, `/me` or `/l`. Up to 7 days. Mutes live in memory: a rejoin keeps one, a server restart ends it.
- **`/invisible [on|off]`** (`invisible`): the server stops sending your position, your car and your actions to everyone. You stay in the player list, and voice still carries if you talk. Your hits do nothing while hidden.
- **`/spectate <player>` / `/spectate off`** (`spectate`): takes you next to them, hidden if you also have `invisible`. The camera stays on your own character (a camera that follows another player is not proven in this game build).
- **Noclip** is not in this version: its game functions are not proven safe (see `docs/research/staff-tools/NOTES.md`).
- A small line under the status panel shows **Invisible** and the number of **new reports** (cleared by `/reports`).
- **Rules tab** and **`/rules`**: the same server rules as the `rules` console command (see Server rules below).

### Private server

Only players who know the password get in:

1. In `server.ini` set `private = true` and `password = <a strong password>`. With `private = true` and no password the server does not start.
2. Give the password only to your players. They type it on the Join page.
3. Change it any time in the console: `password <new>`. Players already in stay. `password off` only works with `private = false`.

5 wrong passwords in 10 minutes from one address or one name wait 15 minutes (the player is told how long). This is not a ban and is forgotten at restart. Wrong `/login` passwords are limited the same way.

### Server rules

Put your rules in `rules.txt` beside `server.ini`, one rule per line, in any language (at most 4000 bytes and 60 lines). A plain text file was chosen over a `server.ini` line because rules are several lines long, may hold `;` and `=`, and are easy to edit in any editor.

- Every player sees the rules on their first visit and again after you change them, and must press **I Agree**. Until then the server holds them: nothing they do (moving, shooting, chat, cars) reaches other players, and only `/rules`, `/account`, `/help` and `/whoami` work. Other players do see their name in the player list.
- No answer in 5 minutes: they are kicked with the reason "rules not accepted".
- Who agreed to which version is kept in `players.txt` with their player number (a short fingerprint of the text). Changing one letter asks everyone again on their next join.
- Edit live: `rules add <line>`, `rules remove <number>`, `rules clear` (no rules: nobody is asked), or edit the file and type `rules reload`. Players online are told the rules changed; anyone still reading gets the new text at once. Staff with the `rules` permission use the same commands in chat with `/`. Every change is in `audit.txt`.
- `rules` (or `/rules` in game, or the console's Rules tab) shows the current text: players see it as written, staff with the `rules` permission see line numbers for `rules remove`. Every line is shown, including lines starting with `;`. The Rules tab also adds, removes and re-reads rules.
- Players need Vice Link 0.20.0 or newer; an older mod is refused at the door with "update Vice Link".

### Server accounts (private server with its own accounts)

Set `server_accounts = true` in `server.ini` to make every player sign in with a name and password that exist only on your server (not their Fluxer account; Fluxer sign-ins are not used while this is on).

- **First join:** the game shows a sign-in form. A new player picks a name (3 to 24 letters, numbers, `_` or `-`) and a password and presses **Make Account**; next time they press **Sign In**. Then they agree to the rules, if you have any.
- **Passwords:** at least 12 characters with 3 of: capitals, small letters, numbers, symbols; not a common password and not containing the name. The game tells every player never to reuse a password from anywhere else. Passwords are stored only as Argon2id hashes with a random salt (19 MiB, 2 passes: the OWASP minimum) in `server_accounts.txt`, never in plain text and never in a log. A player changes theirs with `/account password <old> <new>` in chat.
- **Wrong passwords:** 5 in 10 minutes from one address or for one name wait 15 minutes, and the player is kicked with how long. At most 5 new accounts per address per 10 minutes.
- **Who may join** (`account_approval` in `server.ini`):
  - `open`: anyone can make an account.
  - `request`: a new account waits. The player sees "Join request sent", and staff online with the `accounts` permission are told. `accounts` lists the waiting names; `accounts approve <name>` lets them in, `accounts deny <name>` removes the request.
  - `whitelist`: only names you allowed first with `accounts allow <name>` can make an account.
- `accounts remove <name>` deletes an account and frees the name. Their money, player number and staff role stay saved under `acct:<number>` (shown by `/whoami`); a new account with the same name gets a new number.
- Owners and staff are set by that key: `owners = acct:1` in `server.ini`, or `staff add <player> admin` once they are signed in.
- Only encrypted connections can sign in (every connection is encrypted since 0.20.0), so passwords never cross the internet in the clear. The join `password` and `private = true` still work on top of this.
- Keep `server_accounts.txt` private and in your backups (`backup` copies it). Losing it means every player makes a new account; leaking it lets someone try to guess passwords offline (slowly: that is what Argon2id is for).

A clean stop (`stop`, the end of a countdown, Ctrl+C, `docker stop`, `systemctl stop`) saves, tells the players and removes the server from the public list. It exits with code 0, or 75 after `restart` or an update countdown (see 5.1).

## 6. Updating

### Without Docker (Linux systemd and Windows): `vicelink-server update`

```bash
sudo /opt/vicelink/bin/vicelink-server update --config /opt/vicelink/data/server.ini   # Linux
C:\ViceLink\server\vicelink-server.exe update --config C:\ViceLink\server\server.ini     # Windows
```

1. It checks the current settings, then asks the release page for the newest version (`--pre` includes test versions, `--tag v0.24.0` picks one).
2. It downloads `SHA256SUMS.txt` and its signature and checks the signature against the Vice Link release key built into the program. **Unsigned or changed releases are never installed.**
3. It downloads the server program for this system and checks its SHA-256.
4. It copies `server.ini`, every data file and folder (also `resources/` and `data/db/`, but not `logs/` or `backups/`) and the old program to `backups/update-<date>_<time>/` beside `server.ini`. Nothing is deleted.
5. It puts the new program in place and runs it with `--check-config`. If that fails, the old program is put back at once ("rolled back") and the failed one is kept as `vicelink-server.failed` for a bug report.
6. If the server is running, every player gets a 60-second countdown (`--notice-secs`), then the server stops cleanly and systemd or the Windows task starts the new version.

`--dry-run` does steps 1 to 3 and says what it would do. Docker installs are refused: use `deploy.sh` there.

**Going back by hand:** stop the server, copy the program and files from `backups/update-<time>/` back beside `server.ini`, start it again. Or install an older signed release: `vicelink-server update --tag <older tag>`.

### With Docker: `deploy.sh`

On a Linux VPS with Docker one command does everything, with no one at the keyboard:

```bash
ssh <admin user>@<your VPS IP> sudo /opt/vicelink/src/mp-server/deploy/deploy.sh <new tag> "New weapons and fixes"
```

1. The new version is downloaded and built **while the old server keeps running**. If the build fails, nothing changes.
2. Every player sees a **60-second countdown with the reason** ("Vice Link <version> is out! Update yours to keep playing here" if you give none).
3. The server stops cleanly (saved, players told, removed from the list).
4. The data folder (everything but `logs/` and `backups/`) is backed up to `/opt/vicelink/deploy-backups/` (the last 14 are kept).
5. The new version starts. Within 30 seconds its log must show it listening, and it must stay up.
6. If not, the previous version is started again automatically, and the script says so.

Each step is written to `/opt/vicelink/deploy.log`. Update the mod and the server together: a 0.24.0 server takes 0.24.0 and 0.22.0 players, but only 0.24.0 players get races, server mods and the server's clock.

**Going back with Docker:** run `deploy.sh` with the older tag. To bring back the data too, stop the server (`sudo docker compose stop`), unpack the backup you want from `/opt/vicelink/deploy-backups/` into `/opt/vicelink/data` (`sudo tar -xzf <file> -C /opt/vicelink/data`), then start it again.

## 7. Backups

- `backup` in the console, any time. It copies the files listed in section 5, not `resources/` or `data/db/`: copy those yourself, with the server stopped for the databases.
- `vicelink-server update` (into `backups/update-<time>/`) and `deploy.sh` (into `/opt/vicelink/deploy-backups/`) back up the whole data folder (but not `logs/` or `backups/`) before every update.
- Copy the backups off the machine from time to time, for example: `scp -r <admin user>@<VPS IP>:/opt/vicelink/deploy-backups ./vicelink-backups` (the files belong to root and the server's user; copy them to your home with `sudo cp` first if needed).
- **Keep `server.id`**: it keeps your server the same entry in the public list after restarts and moves. Losing it only means a new entry.

## 8. Security

- Log in to the VPS with an SSH key only; no passwords, no root login (`setup-vps.sh` does this).
- Open only SSH and the game's UDP port.
- Keep automatic security updates on.
- The server refuses to start with a weak `admin_password` or join `password`, and the `password` console command refuses one too: at least 12 characters, at least 3 of lower case, upper case, digits and symbols, and not a common password. `vicelink-server gen-password` makes a strong one (the setup scripts do this for you). Or leave `admin_password` empty and use only the console. A `private = true` server does not start without a join password.
- Updates are signed: `vicelink-server update` and `install.sh` install only releases signed with the Vice Link release key.
- Never share `server.ini`, `server.id`, `server_accounts.txt`, `bans.txt`, `economy.txt`, `players.txt`, `staff.txt`, `audit.txt` or `reports.txt`. `server.id` holds the secret that proves the list entry is yours.
- The server never writes secrets on a command line or in its log.
- Server mods run in a closed box (no files, no network), but a mod can kick players and run console lines (`execute`). Only add mods you trust, and read their scripts.
- Connections are encrypted. `server.key` is the server's encryption key: keep it private, back it up with `server.id`, and keep it when you move the server. Players' games remember it, and with a new key returning players are refused (they see why and can reset it).
- A listed server sends the public half of `server.key` to the server list with every heartbeat. A player who joins from the list checks that the server they reach has exactly that key, so a fake server between them and you is refused **on the first visit too**, with the reason "the server's key does not match the server list: possible fake server". Players who join by a typed address or link are checked from their second visit on.
- What this does not cover: a compromised server list (it could show a wrong key); another list entry made by someone else with your address and their own key (the list does not prove who owns an address, so tell players your server's name); and the server browser's player count and name query, which is not encrypted (it carries nothing secret). Anyone who gets `server.key` can pretend to be your server: treat it like a password.

## 9. Hosting from home without opening ports (fallback)

Since 0.24.0 a dedicated server (`vicelink-server`) is plain UDP only: `tunnel = true` in `server.ini` and `--tunnel` are ignored, with a warning. The tunnel carries the game over TCP, so one lost packet holds up the ones after it, and players see copies jump.

If your router can't forward a port (or your internet provider shares one IP between homes), host from the game instead (**Online → Host a Free Roam Game**): that keeps the Cloudflare Tunnel link, with no router change. Or rent a small VPS.

The server log then says `tunnel = true in server.ini was ignored: a dedicated server uses plain UDP`. Remove the line (or set `tunnel = false`) and forward the UDP port.

## 10. Logs

| Where the server runs | Live log | Log files |
| --- | --- | --- |
| Docker | `sudo docker logs -f vicelink-mp` | `/opt/vicelink/data/logs/` |
| systemd (`install.sh`) | `journalctl -u vicelink-server -f` | `/opt/vicelink/data/logs/` |
| Windows task | none (no window) | `logs\` next to `server.ini` |
| By hand | the console window | `logs/` next to `server.ini` |

- One file per day, `server-YYYY-MM-DD.log` (UTC dates), kept `log_days` days (14 by default). One run writes at most 50 MB, then warnings only.
- Codes like `VL-NET-003` are explained in [LOG_CODES.md](LOG_CODES.md).
- `sendlogs <what happened>` in the console makes an encrypted report for the Vice Link team ([REPORTS.md](REPORTS.md)).

Useful lines since 0.24.0:

| Line | Meaning |
| --- | --- |
| `Player '<name>' (id=N) joined from ... version=... caps=0x...` | A player joined; `caps` is what their mod can do. |
| `Server list: icon <file> (...)` / `Server list: icon: <why>` | Your logo was read, or why not. |
| `[res] ...` | Server mods: started, stopped, refused, errors ([MODDING.md](MODDING.md#15-troubleshooting)). |
| `[content] ...` | Players downloading mod files. |
| `[zone] ...` | A player moved to another dimension (races, mods). |
| `[refused] <player> (#N): <text>` | A race or duel command was refused, with the reason the player saw. |

## 11. Load testing

Before you raise `max_players`, measure your machine with the bot load test: [LOADTEST.md](LOADTEST.md). It starts its own server on a free port; run it before players come, because the bots and the test server share the machine. `--resources <folder>` runs your server mods during the test, and `--password` lets the bots join a server with a join password.
