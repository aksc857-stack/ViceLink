# Private log reports (`.vlr`)

A log report is one file with your logs in it, **encrypted so only the Vice Link team can open it**. You can attach it to a bug report, send it on Discord or anywhere else: nobody else can read it. [العربية](REPORTS.ar.md).

Nothing is uploaded. The game and the server only write the file; you choose where to send it.

## Make a report

**Player (in game):**
- Menu → **About** → **Send Logs to the Vice Link Team**, or
- in chat: `/sendlogs <what happened>` (the note is optional and is never sent to the server).

The file is saved in `mods\ViceLink\reports\ViceLink-report-<date>_<time>.vlr`. A notification and a chat line tell you its name.

**Server owner (dedicated server console, or a line in `console.cmd`):**

```
sendlogs <what happened>
```

The file is saved in `reports/` next to `server.ini`: `ViceLink-server-report-<date>_<time>.vlr`.

## What is inside

Everything goes through a privacy pass first: **IP addresses, e-mail addresses, the user name in folder paths (`\Users\<name>`, `/home/<name>`), and the values of passwords, secrets and tokens are replaced** (by `<ip>`, `<email>`, `<user>`, `<hidden>`). **Player names are kept**: we need them to follow what happened between players.

| Player report | Server report |
| --- | --- |
| The end of `ViceLink.log` (last 8 MB) | The newest 3 daily logs from `logs/` (last 5 MB of each) |
| The newest 2 co-op logs (last 4 MB of each) | `server.ini` without comments; passwords, tokens, the tunnel URL, the cloudflared path and the owners show only as `<set>` or `<empty>` |
| The end of `profile.log` (last 1 MB) | Only the **number** of entries in `players.txt`, `bans.txt`, `economy.txt`, `staff.txt`, `audit.txt` and `reports.txt` |
| Your settings as already written in the log (friend key, friends, passwords and last server hidden) | Whether `server.id` exists (never its contents) |
| The panic and error lines from the log | |
| Your note, the Vice Link version, the build and the time | Your note, the Vice Link version, the build and the time |

**Never inside:** `account.dat`, `server.id`, keys, tokens, passwords, your friends list, saved characters, the contents of the player, ban, staff and money lists, or any other file.

A report holds at most 20 MB before compression; bigger is refused with a clear message (the log parts above keep it well under that).

## How it is protected

- Each report gets a new one-time X25519 key. With the team's public key (built into the mod and the server) it gives a shared secret; HKDF-SHA256 turns that into the key and nonce for ChaCha20-Poly1305.
- Only the team's private key can rebuild that secret. Changing any byte of the file makes opening fail.
- Libraries: `x25519-dalek`, `chacha20poly1305`, `hkdf`, `sha2` (RustCrypto / dalek), `miniz_oxide` (deflate). No home-made cryptography.

File layout: `"VLR1"` · version byte `1` · the one-time public key (32 bytes) · the encrypted, compressed bundle with its 16-byte tag. The first 37 bytes are authenticated too. Inside: metadata JSON (`kind`, `version`, `build`, `game_build`, `created_unix`, `note`) and a length-prefixed list of text files. Code: [`crates/vicelink-report`](../crates/vicelink-report).

## For the Vice Link team

### Team key (once, before a release)

Until the real public key is in the code, both the mod and the server refuse to make reports ("this build has no Vice Link team key yet").

1. On a trusted machine, outside the repository:
   ```
   cargo run -p vicelink-report --example vlr -- keygen <a folder outside the repository>
   ```
   It writes `vicelink-report.key` (the **private** key) and prints the public key as a Rust line.
2. Put the printed bytes into `TEAM_PUBLIC_KEY` in `crates/vicelink-report/src/lib.rs` (replacing `PLACEHOLDER_PUBLIC_KEY`), remove the `shortcut:` comment, and change the test `placeholder_and_bad_keys_are_refused` and the two `no team key` checks in `mp/src/report.rs` and `mp-server/src/report.rs` (they check that the placeholder is still there).
3. Back up `vicelink-report.key` offline (two places). **Never** commit it, upload it, or put it on the VPS. If it is lost, every report made for it is unreadable; if it leaks, make a new pair and ship a new version.

### Open a report

```
cargo run -p vicelink-report --example vlr -- open <path to vicelink-report.key> <report.vlr> [out folder]
```

It prints the metadata and writes the files (and `report-meta.json`) into the out folder (default: the report's name without `.vlr`). `pubkey <key file>` prints the public key of a private key.

## Later: upload to our server (not built yet)

The format is ready for an optional upload to the Vice Link VPS. Nothing in the game or the server uploads today. The planned endpoint:

- `POST /v1/reports`, body = the `.vlr` bytes unchanged, `Content-Type: application/octet-stream`, over HTTPS.
- The server checks only the size (at most 21 MB), the `VLR1` magic and the version byte. It cannot read the report: the private key is never on the VPS. Reports are opened offline with the tool above.
- It stores the file under its SHA-256 and answers `201 {"id": "<first 16 hex of the SHA-256>"}` so the sender can quote the id in a bug report. The same file twice is stored once.
- Limits: a few uploads per IP per day (the IP is used for the limit only and is not stored with the file); files are deleted after 30 days.
- No account or name is needed; the sender's note is inside the encrypted file.
- Server owners may later sign the upload with their server-list key (already registered in the master) so server reports can be told apart; this does not change the file format.
