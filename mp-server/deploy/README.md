# 24/7 Dedicated Server on Linux

Runs `vicelink-server` around the clock and lists it in the in-game **Server Browser** through the live list service (`https://vicelink.vicelink-mp.workers.dev`).

The full guide (Windows too, security, updates, backups) is [docs/HOSTING.md](../../docs/HOSTING.md) ([Arabic](../../docs/HOSTING.ar.md)).

| File | What it is |
| --- | --- |
| `setup-vps.sh` | Run once with sudo on a fresh Debian/Ubuntu VPS (also from the image's own user, e.g. `debian` on Aruba, `ubuntu` on Ubuntu cloud): admin user, SSH keys only, firewall, security updates, Docker (`--no-docker` skips it), `/opt/vicelink` |
| `deploy.sh <tag> ["reason"]` | Docker: build a tag, 60 s countdown for players, clean stop, backup, swap, start, health check, automatic rollback |
| `Dockerfile`, `docker-compose.yml`, `.env.example` | The container (host networking, `restart: unless-stopped`, data in `DATA_DIR`) |
| `install.sh` | No Docker: downloads the newest signed release (or `--binary FILE`), asks name / players / owner, writes `server.ini`, installs the systemd service, opens the firewall. Safe to run again |
| `vicelink-server.service` | The systemd unit `install.sh` writes, with the manual steps |
| `windows/Setup-ViceLink-Server.cmd` | Windows: asks the same questions, writes `server.ini`, firewall rule, start-up task that restarts after updates |

Without Docker, update with `vicelink-server update --config <server.ini>` (signed releases only, backup, rollback; see the guide).
Shell scripts must keep LF line ends (`.gitattributes` does it); a CRLF copy fixes itself on first run.

## Quick start (after `setup-vps.sh`)

```bash
sudo nano /opt/vicelink/src/mp-server/deploy/.env     # PUBLIC_ADDRESS=<public IP>:27460, SERVER_NAME
sudo /opt/vicelink/src/mp-server/deploy/deploy.sh <tag>
```

## Day to day

| What | Command |
| --- | --- |
| Logs | `docker logs -f vicelink-mp`, or files in `/opt/vicelink/data/logs/` |
| Console | `docker attach vicelink-mp`, detach with **Ctrl+P, Ctrl+Q** (Ctrl+C stops the server) |
| One command without attaching | `echo "say Back in 5 minutes" \| sudo tee /opt/vicelink/data/console.cmd` |
| Update | `sudo /opt/vicelink/src/mp-server/deploy/deploy.sh <tag> "reason"` |
| Stop / start | `cd /opt/vicelink/src/mp-server/deploy && sudo docker compose stop` / `sudo docker compose up -d` |
