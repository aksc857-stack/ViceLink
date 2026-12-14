# Server rules and server accounts (players)

Some servers ask you to agree to their rules, or to sign in with an account of that server, before you can play. [العربية](SERVER-ACCOUNTS.ar.md).

## Server rules

- On your first visit (and after the owner changes them) a **Server Rules** page opens by itself. Read it with the arrow keys and press **I Agree**, or **Leave Server**.
- Until you agree, nothing you do reaches the other players, and you can't chat. Other players can see your name in the player list.
- No answer in 5 minutes: you are disconnected with "rules not accepted". Join again to read them.
- You are asked again only when the rules change. `/rules` in chat shows them any time.

## Server accounts

A server can have its own accounts: a name and a password **that exist only on that server**. It has nothing to do with your Fluxer sign-in.

- A **Server Account** page opens when you join. New here: type a name and a password and press **Make Account**. Next time press **Sign In**.
- **Never reuse a password from anywhere else** (your e-mail, Fluxer, Steam, another server). The server owner runs that server; pick a new password just for it.
- A password needs at least 12 characters with 3 of: capitals, small letters, numbers, symbols, and must not contain your name. The password field shows `*`.
- The game sends the password only to that server, over the encrypted connection, and never writes it to the chat, the chat history or a log. The server keeps only a slow hash of it (Argon2id), never the password.
- 5 wrong passwords in 10 minutes: wait 15 minutes (you are told how long).
- Some servers approve new accounts by hand: you see "Join request sent"; join again later. Others only take names the staff allowed first.
- Change your password: `/account password <old> <new>` in chat (the line is sent to the server only, not shown).
- Forgot it? Ask the server's staff to remove the account (`accounts remove <name>`), then make it again. Your money and player number on that server stay with the old account number, so ask them how they handle it.

## The Server Browser (0.20.0)

**Online → Server Browser** (or **Co-op Story → Server Browser**, the same list) shows every public server in one list. Each card shows the name with its first letter (server pictures are not drawn in the game yet), the version, the players, the ping and a badge:

- **Green (Compatible):** joins, and everything works.
- **Yellow:** joins, but something is missing, for example "Server is older (v0.18.0): voice, duels do not work", or the server is newer than your game.
- **Red:** you can't get in as you are: your version is older or newer, the server is full, it banned you (what it said when you tried, remembered until you close the game), it needs an account on that server, or a password.

Move to a card and the right side shows everything about it: the reason, the description, tags, players, ping, how long it has been up, how many mods it asks for, the connection and its website. Then:

- **Right** copies its link or address: what you would type in Join by Link. A tunnel server gives its tunnel link, never an IP; a direct server's address is the one its owner chose to publish.
- **Enter** joins. A locked server asks for its **Password** on a small page first (it shows `*`). That password goes only to that server and is not saved in `mp.ini`. An account server asks you to sign in after you join (above).
- On the top row (Refresh, Sort, Filters) the right side shows **What's new**: posts from the list service, or the notes of your own version when it can't be reached.

**Ping** is measured from your PC: one small question per server, for the first 60 servers, 6 at a time, waiting at most 1.5 seconds for the answer (a tunnel gets 4 more seconds to open), never repeated. Tunnel servers are asked through their tunnel, so it is the ping you will play with. No answer: the page says "n/a" and why.

**Sort** (on top): best or worst ping, most or fewest players. **Filters:** search by name, hide full or empty servers, Joinable Only (hides the red ones), and a tag. There is no region filter: no server sends a region yet.

## Your Fluxer sign-in on this PC

`mods\ViceLink\account.dat` holds your Fluxer sign-in. From 0.20.0 it is locked with Windows' own protection (DPAPI) to your Windows account: a copy on another PC or another Windows user can't be opened. An older plain file is locked the first time 0.20.0 starts. If the file can't be opened (for example after moving to a new PC) the game says so and you just sign in again; nothing breaks.

What it does not stop: a program running as your own Windows user can still open it, as with a browser's saved sign-ins.
