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

## Your Fluxer sign-in on this PC

`mods\ViceLink\account.dat` holds your Fluxer sign-in. From 0.20.0 it is locked with Windows' own protection (DPAPI) to your Windows account: a copy on another PC or another Windows user can't be opened. An older plain file is locked the first time 0.20.0 starts. If the file can't be opened (for example after moving to a new PC) the game says so and you just sign in again; nothing breaks.

What it does not stop: a program running as your own Windows user can still open it, as with a browser's saved sign-ins.
