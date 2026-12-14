# Content packs, layer 1: study (no code in 0.20.0)

Owner-server plan, phase 6: could a server send players safe, data-only content (textures, icons, map blips, text)? This is what the mod can load today, and why no pack code ships in 0.20.0.

## What the mod can show today

| Kind | Today | What a pack would need |
| --- | --- | --- |
| Text | Server name in the list, chat and announcements, and now **rules** (`rules.txt`, sent over the encrypted session, at most 4000 bytes, shown as plain text). | Nothing more: text is already covered by `rules.txt` and `announce`. |
| Icons | Menu and HUD icons come from the player's **own game files** (`vicelink-icons` reads them from the installed game) or are drawn by the UI crate. The server list fetches a server icon over HTTPS, checks its size and header, and **never decodes or shows it**. | An image decoder in the game process (PNG or DDS parser), a texture upload path in the renderer, and a cache with size and hash checks. None exists. |
| Textures (cars, clothes, signs) | The mod has no way to register a new texture with the game; it only uses what the game already loaded. | Finding and calling the game's texture streaming, per game version. Large reverse-engineering work, and a crash risk on every game update. |
| Map blips | Blips are game natives the mod already calls for players. A blip is a position, a sprite number from the game's own set, a colour and a short name. | No file at all: a server setting (a list of positions and sprite numbers) would do it, sent as data. That is a normal feature, not a pack. |
| Audio | Voice chat only (Opus frames). | A decoder and mixing path for files: out of scope. |

## Why no pack code now

- Every useful file kind (images, audio) needs a **parser running inside the game process** on data from a server the player may not trust. That is the riskiest place for a parser bug: a crafted file could crash or take over the game. Doing it safely means a well-known, reviewed decoder crate, strict size limits, decoding in a separate process or not at all, and a hash pinned by the server list.
- The mod has **no way to display** a decoded image or texture today (no texture upload path), so a pack downloader would fetch files nothing can show.
- What is safe and useful today is already covered: **text** (rules, announcements) and **blips** (better as a server setting than as files).

## The safety rule (fixed)

A server never sends code to players, and the mod never runs code from a server. Packs, if built, are **data only**, drawn by the mod itself with size, time and hash limits. Server-side scripts are the only place for a server's own logic. See [SCRIPTING.md](SCRIPTING.md#the-safety-rule).

## If it is built later (suggested order)

1. Blips as a server setting: positions, game sprite numbers, colours, names; limits on count and name length. No files.
2. Images for the menu only (server banner): one reviewed decoder crate (for example `png` with `default-features = false`), at most 256 KiB and 512x256 pixels, SHA-256 listed in the server list entry and checked before decoding, decoded once into the mod's own UI atlas (not the game's textures), cached per hash, dropped on any error with the reason in the log.
3. Game textures only after a separate study of the game's streaming per version.

Every download gets a size cap, a time limit and a hash check, and a failure cancels with a stated reason (the owner's fail-safe rule).
