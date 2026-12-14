# Hosting an always-on Vice Link server

This guide is for anyone who wants a Vice Link server that runs day and night, on their own computer or on a rented server (VPS). [Arabic version](HOSTING.ar.md).

The server is one small program, `vicelink-server`. It does not need the game or a graphics card.

## 1. What you need

| | |
| --- | --- |
| **A machine that stays on** | A spare computer or a VPS. Linux (Debian or Ubuntu) or Windows. |
| **A public IPv4 address** | Players connect to `IP:port`. A VPS has one. At home, your router must give you a real public IP (not shared with other homes, called CGNAT). |
| **One open UDP port** | `27460` by default, open in the firewall (and forwarded in the router at home). |
| **Optional: a domain name** | A name like `play.example.com` pointing at your IP is easier to share than numbers. |

**Size (an estimate, not measured yet):**

| | Estimate |
| --- | --- |
| CPU | 1 core is plenty for 2 to 30 players. |
| RAM | The server uses well under 100 MB. Building it from source on the VPS (what `deploy.sh` does) needs about 2 GB of RAM, or add swap. |
| Disk | About 10 GB free: the system, Docker, the build cache, logs (14 days) and backups. |
| Bandwidth | Each player sends about 30 small updates per second, and the server forwards them to the others nearby. Plan on roughly 50 to 100 kbit/s per player per other player close by: 16 players together can reach a few Mbit/s upload. Monthly traffic depends on play time; a VPS with 1 TB per month or more leaves room. |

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
| `icon = icon.png` | PNG (a transparent background is fine) or GIF, at most 64 KB and 256x256 pixels. Put it next to `server.ini` or give a full path. It is uploaded when the server starts, and again a few seconds after you replace the file (at most once a minute). |
| `show_address = true` | Only with `tunnel = true`: also list this machine's `IP:port` (from `--public-address`) so players can join directly. The default with a tunnel is `false`: only the tunnel link is listed and your IP stays private. Without a tunnel the `IP:port` is how players join, so it is always listed and `false` stops the server with a message. |
| `mod = name \| version \| page \| sha256` | A mod players need, one line each, up to 20. The page must be on `github.com` or `git.gtahub.st`; players download the mod from there, never from your server, and check its SHA-256. Get the SHA-256 of the file you tested with: `Get-FileHash file.asi` on Windows, `sha256sum file.asi` on Linux. |

The list also shows by itself: how long the server has been up, whether it has a join password (only yes or no, never the password), and which game features it offers, so a player's mod can tell whether everything works with their version.

## 3. Linux VPS (recommended)

A VPS gives a fixed address and plain UDP straight to the server, which is the smoothest way to play.

### 3.1 First time (about 15 minutes)

1. Create the VPS with Debian 12 or Ubuntu 24.04 and **add your SSH public key** when you create it.
2. Log in as root (or the default user with `sudo`) and run the setup script once:

   ```bash
   apt-get update && apt-get install -y git
   git clone <this repository URL> /opt/vicelink/src
   sudo bash /opt/vicelink/src/mp-server/deploy/setup-vps.sh --user deploy
   ```

   It creates the user `deploy`, turns on key-only SSH and turns off root login (only after it confirmed `deploy` has a working key, so you are never locked out), opens only SSH and UDP 27460 in the firewall, turns on automatic security updates, installs Docker and creates `/opt/vicelink/data`. You can run it again at any time; it skips what is already done.
3. **Test the new login in a second window before closing the first:** `ssh deploy@<your VPS IP>`.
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
| Log files (one per day, kept 14 days) | `/opt/vicelink/data/logs/` |
| Console | `sudo docker attach vicelink-mp`, leave it with **Ctrl+P then Ctrl+Q** (Ctrl+C stops the server) |
| One command without the console | `echo "say Back in 5 minutes" \| sudo tee /opt/vicelink/data/console.cmd` |
| Stop / start | `cd /opt/vicelink/src/mp-server/deploy && sudo docker compose stop` / `sudo docker compose up -d` |

Everything the server keeps is in `/opt/vicelink/data`: `server.ini` (settings), `bans.txt`, `economy.txt` (money and weapons of every player), `players.txt` (player numbers), `staff.txt` (staff roles), `audit.txt` (what the staff did), `reports.txt` (player reports), `server.id` (the server's identity in the public list), `logs/` and `backups/`. Settings in `.env` (name, players, listed, address) win over the same settings in `server.ini`.

### 3.3 Without Docker (systemd)

Build the server (`cargo build --release -p vicelink-mp-server`), copy `target/release/vicelink-server` to `/opt/vicelink/bin/`, and follow the steps at the top of [`mp-server/deploy/vicelink-server.service`](../mp-server/deploy/vicelink-server.service). Install `curl` and `ca-certificates`: on Linux the server uses the system `curl` to reach the https server list. Updating then means: build, copy the new binary over the old one, write `update-notice 60 <reason>` to `console.cmd`; systemd starts the new binary after the countdown. There is no automatic rollback in this mode.

## 4. Windows (spare computer or Windows VPS)

1. Put the `server` folder from the Vice Link FULL package somewhere fixed, for example `C:\ViceLink\server`.
2. Open the port (PowerShell as administrator):

   ```powershell
   New-NetFirewallRule -DisplayName "Vice Link server" -Direction Inbound -Protocol UDP -LocalPort 27460 -Action Allow
   ```

   At home also forward UDP 27460 in your router to this computer (or set `upnp = true` in `server.ini`).
3. Run it once by hand to create `server.ini`, set your settings in it, and stop it with `stop`:

   ```bat
   C:\ViceLink\server\vicelink-server.exe --config C:\ViceLink\server\server.ini
   ```

   To be listed, add `--public --master-url https://vicelink.vicelink-mp.workers.dev --public-address <your public IP>:27460`.
4. **Start at boot, even when nobody is logged in:** open Task Scheduler, *Create Task*:
   - General: *Run whether user is logged on or not*.
   - Triggers: *At startup*.
   - Actions: start `C:\ViceLink\server\vicelink-server.exe` with the same arguments as above.
   - Settings: *If the task fails, restart every 1 minute*, and turn off *Stop the task if it runs longer than*.
5. A task has no window, so use `console.cmd` for commands: put one command per line in `C:\ViceLink\server\console.cmd` (for example `echo stop> C:\ViceLink\server\console.cmd`). Results go to the log in `logs\`.

## 5. The console

Every line typed in the console (or written to `console.cmd`) runs as the owner, without `/login`:

| Command | Does |
| --- | --- |
| `status`, `players` | Server state, who is online |
| `who` | Who can join right now, and why |
| `invite` | The line to send a friend |
| `say <text>`, `announce <text>` | Message to everyone as "Server" |
| `kick <player> [reason]` | Kick (they can join again) |
| `ban <player> [30m\|2h\|7d\|2w\|perm] [reason]`, `unban <name\|number\|#ban id>`, `bans` | Bans with an end time and a reason (no time = permanent). `ban` also works for someone offline, by player number or name |
| `player <number>` | Who has that player number, their role and ban |
| `staff`, `staff add <player> <role>`, `staff remove <player>`, `staff perms <player> +ban -kick` | Staff (see below) |
| `audit [n]`, `undo <id>`, `reports [n]` | What the staff did, undo it, player reports |
| `password <new>`, `password off` | Change the join password now (saved to `server.ini`; see Private server) |
| `money <player>`, `inv <player>`, `give`/`take <player> cash\|bank <amount>`, `give`/`take <player> weapon <name>` | Economy |
| `save` | Write bans and economy to disk now |
| `backup` | Copy `server.ini`, `bans.txt`, `economy.txt`, `players.txt`, `staff.txt`, `audit.txt`, `reports.txt` and `server.id` to `backups/<date>_<time>/` (the last 14 are kept) |
| `update-notice <seconds> <reason>` | Countdown for every player ("Server update in 60 s: <reason>" at 60, 30, 10, 5 to 1 s), then a clean stop |
| `update-cancel` | Stop the countdown |
| `stop` | Clean stop |

`<player>` is a name, a player number (`17` or `No.17`, shown in `/players`) or `#` and the session id.

Staff in game use the same commands with `/` in front (`/ban 17 7d spam`), as far as their role allows. `/help` shows each player only what they may do.

### Staff, bans and reports

- **Roles:** Owner > Admin > Moderator > Helper.
  - Owner: everything. Admin: everything except changing the staff. Moderator: kick, ban (up to 30 days), unban, tp, bring, spectate, invisible, inventory, announce, logs. Helper: kick, tp, spectate, logs.
  - Change one member: `staff perms <player> +ban_perm -kick`. Permissions: `kick ban ban_perm unban tp bring invisible noclip spectate economy see_inventory announce rules staff logs update`.
  - Nobody acts on someone of the same or a higher rank. Only the console acts on an owner.
- **Owners** are set in `server.ini`: `owners = fluxer:123, fluxer:456`. A signed-in player sees their id with `/whoami`. Other staff: `staff add <player> admin|moderator|helper` (kept in `staff.txt`).
- Staff are known by their Vice Link account. A server with no account checks knows them by name only: a name alone gives nothing, the saved role counts only after `/login` with the admin password, and anyone who has that password can reach Admin under another name. For real ranks keep account checks on.
- `admin_password` still works: `/login <password>` makes a player Admin until they leave.
- **Bans** hold the account, the name and the address. A banned player sees until when and why. Timed bans end by themselves.
- **`audit.txt`** has one line per staff action. `undo <id>` reverses a ban, an unban or a staff change (a kick can't be undone).
- **`/report <player> <what happened>`** (once a minute per player) goes to `reports.txt` and to staff online with the `logs` permission.

### Private server

Only players who know the password get in:

1. In `server.ini` set `private = true` and `password = <a strong password>`. With `private = true` and no password the server does not start.
2. Give the password only to your players. They type it on the Join page.
3. Change it any time in the console: `password <new>`. Players already in stay. `password off` only works with `private = false`.

5 wrong passwords in 10 minutes from one address or one name wait 15 minutes (the player is told how long). This is not a ban and is forgotten at restart. Wrong `/login` passwords are limited the same way.

A clean stop (`stop`, the end of a countdown, Ctrl+C, `docker stop`, `systemctl stop`) saves, tells the players, removes the server from the public list and exits with code 0.

## 6. Updating

On a Linux VPS one command does everything, with no one at the keyboard:

```bash
ssh deploy@<your VPS IP> sudo /opt/vicelink/src/mp-server/deploy/deploy.sh <new tag> "New weapons and fixes"
```

1. The new version is downloaded and built **while the old server keeps running**. If the build fails, nothing changes.
2. Every player sees a **60-second countdown with the reason** ("New version <tag>" if you give none).
3. The server stops cleanly (saved, players told, removed from the list).
4. `data/` is backed up to `/opt/vicelink/deploy-backups/` (the last 14 are kept).
5. The new version starts. Within 30 seconds its log must show it listening, and it must stay up.
6. If not, the previous version is started again automatically, and the script says so.

Each step is written to `/opt/vicelink/deploy.log`. Players need the same major mod version as the server, so update the mod and the server together.

On Windows: write `update-notice 60 <reason>` to `console.cmd`, wait for the task to end, replace `vicelink-server.exe`, and run the task again (or restart the computer).

## 7. Backups

- `backup` in the console, any time. The deploy script also backs up before every update.
- Copy the backups off the machine from time to time, for example: `scp -r deploy@<VPS IP>:/opt/vicelink/deploy-backups ./vicelink-backups` (the files belong to root and uid 10001; copy them to the `deploy` home with `sudo cp` first if needed).
- **Keep `server.id`**: it keeps your server the same entry in the public list after restarts and moves. Losing it only means a new entry.

## 8. Security

- Log in to the VPS with an SSH key only; no passwords, no root login (`setup-vps.sh` does this).
- Open only SSH and the game's UDP port.
- Keep automatic security updates on.
- Use a strong `admin_password` in `server.ini`, or leave it empty and use only the console.
- Never share `server.ini`, `server.id`, `bans.txt`, `economy.txt`, `players.txt`, `staff.txt`, `audit.txt` or `reports.txt`. `server.id` holds the secret that proves the list entry is yours.
- The server never writes secrets on a command line or in its log.

## 9. Hosting from home without opening ports (fallback)

If your router can't forward a port (or your internet provider shares one IP between homes), set `tunnel = true` in `server.ini`. The server then starts a Cloudflare Tunnel and players join with a `https://…trycloudflare.com` link. It works without any router change, but it is less smooth than plain UDP: the tunnel carries the game over TCP, so one lost packet holds up the ones after it. Use a VPS or an open port when you can.
