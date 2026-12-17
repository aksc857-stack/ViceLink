# Help us test Vice Link

Thank you for testing! Every bug you report with a log gets fixed much faster.
You don't need to know anything about code: play, write down when something goes wrong, and send us your log.

العربية: [TESTING.ar.md](TESTING.ar.md)

---

## 1. Before you play

- Everyone in the session needs **the same version**. Open the menu (`F11`): the version is at the bottom right (for example `Vice Link 0.14.0`).
- Install it with `Install-ViceLink.cmd` (see the [README](README.md#install)).

## 2. While you play

When something looks wrong, write down three things right away:

1. **The time on your PC clock** (bottom right of Windows), for example `18:57`. The log uses the same clock, so we can find the moment.
2. **What you did** (for example: "I dropped my pistol next to my friend").
3. **What you expected, and what happened instead** ("he should see it on the ground, he saw nothing").

A screenshot or a short video helps a lot: `Win + Alt + R` starts and stops a recording with the Windows Game Bar.

## 3. After you play: get your log

1. **Close the game completely** (the log is finished only then).
2. Open your launcher folder (LarpCity or VODKA), then `mods\ViceLink\`.
3. Take these files:

| File | Who sends it |
|---|---|
| `ViceLink.log` | **Everyone** in the session (the log of the last game start) |
| `ViceLink.1.log` | If the game **crashed** and you started it again: this is the log of the crashed run (`ViceLink.2.log` … `ViceLink.5.log` are older starts) |
| `ViceLink-coop-<date>_<time>.log` | Co-op sessions: the one with the date and time of the problem |
| `profile.log` | The **host** (the one who pressed Host) |
| `logs\server-<date>.log` | The owner of a **dedicated server** (next to `server.ini`): the day of the problem |

4. Select them, right-click, **Send to → Compressed (zipped) folder**. Name the zip like `0.14.0-YourName-18-57.zip`.

**The game crashed?** Also add `logs\play.log` from the launcher folder. Don't start the game again more than four times before you send the logs: each start moves the older logs one place up, and only five are kept.

**You saw a code like `VL-NET-003` or `VL-HANG-001`?** Write it in your report. The list of codes: [docs/LOG_CODES.md](docs/LOG_CODES.md).

**The mod doesn't start or the menu doesn't open?** Run `Install-ViceLink.cmd check` from the zip folder, then copy what it prints into your report.

## 4. Send it to us

**On the project site (best):**

1. Go to **[git.gtahub.st/NextMP/ViceLink/issues](https://git.gtahub.st/NextMP/ViceLink/issues)** and sign in (a free account).
2. Click **New issue** and pick **Bug report**.
3. Fill in the short form and **drag your zip into the text box** to attach it.
4. If your friends were in the same session, put all your zips in the **same** issue.

**No account?** Send the zip to the person who gave you the mod.

## 5. What is in the log (and what is not)

- **In it:** your player name, the names of the players in the session, the server's name and link, what your character and the mod did, and the time of each line.
- **Not in it:** passwords, your friend key, your friends list, IP addresses (shown as `<ip>`), your Windows user name in folder paths (shown as `<user>`).
- **Also in it:** each start begins with a short header (Vice Link version, launcher, the files in your `mods` folder with their sizes, Windows version, CPU, RAM, graphics card and your Vice Link settings), and each session ends with a summary. If the game freezes, the log names what Vice Link was doing.
- **Never send** `mp.ini`, `account.dat`, `server.ini` or `economy.txt`: they hold your own settings, sign-in and passwords. We never need them.

## 6. What to test in 0.14.0

- [ ] **Host / Join / Leave:** the camera goes up into the sky and comes down again. Does it ever get stuck?
- [ ] **Empty World:** are there still cars driving on the streets? Write the time when you see one.
- [ ] **People:** in shops, bars and gang areas, do the people stay? On normal streets (Light World), are walkers cleared?
- [ ] **Money:** `/money`, `/pay`, `/deposit`, `/withdraw`. Does it stay after you leave and join again?
- [ ] **Admins:** `/give <player> cash 500`, `/give <player> weapon pistol`, `/take`, `/inv`.
- [ ] **Your weapons come back** when you join again.
- [ ] **Dropped weapons:** drop a weapon; does your friend see its name on the ground, and can they take it with `E`?
- [ ] **Attachments:** put a scope or silencer on a gun; does your friend see it on your character?
- [ ] **Icons:** do weapon pictures and menu icons show?

## 6b. Cutscene study (0.20.0, experimental)

We are studying whether a mission cutscene can be shown to a second player. The mod watches cutscenes by itself and writes `[cutscene]` lines to the log; on its own it only reads and changes nothing.

1. Join any server and play a story mission up to a cutscene. Watch it to the end once, and skip one other cutscene.
2. During a cutscene, open chat and type, one at a time:
   - `/cutscene dump`: writes what the mod sees right now.
   - `/cutscene rate`: plays the cutscene a little faster for 2 seconds, then puts it back.
   - `/cutscene pause`: stops the cutscene for 2 seconds, then lets it go on.
3. Write down whether the picture and the sound really went faster or stopped.
4. Send the log (`/sendlogs cutscene`). We need every line with `[cutscene]` in it.

If anything goes wrong, `/cutscene off` turns the study off until you join again.

## 6c. The console (0.20.0)

The chat key (`]`) opens the console on its text box, as before. Press **Up** to reach the tabs, then **Left/Right**:

- **Console:** chat and commands. New: `/connect <address>`, `/disconnect`, `/reconnect` (run by the mod), `/report <player> <what happened>` and `/rules` (answered by the server).
- **Players:** search, pick a player: ping and time here come from the server; kills/deaths, and weapons for staff, are marked "said by the player(s)" because the players' games report them.
- **Server:** name, players, your ping and role, the rules, Reconnect, Disconnect.
- **Report:** pick a player, type what happened, Enter.
- Staff see more tabs (Moderation, Bans, Staff, Rules, Logs) and more buttons on a player.

- [ ] Up from the text box reaches the tabs, and what you typed is still there.
- [ ] Players: search finds a name; the numbers show after a moment.
- [ ] `/reconnect` and `/disconnect` work; `/connect` joins the address you give.
- [ ] Staff: `/invisible`: your friend no longer sees you (after a few seconds), and sees you again with `/invisible off`.
- [ ] Staff: Spectate takes you next to the player; the line under the status panel says Invisible.
- [ ] Staff: a report from another player shows "1 new report" under the status panel.

## 6d. The menus and the Server Browser (0.20.0)

The first page has three big cards: **Online** (Server Browser, Join by Link, Host a Free Roam Game, Host Rules), **Co-op Story** (Story Character, Server Browser, Join by Link, Host a Co-op Game) and **Me** (Character, Friends, Account), then Settings and About. Inside a game the first page shows that game's cards instead: Tools (where the server allows them), Players, Me, Switch to Co-op or Switch to Online, Settings and Leave. The Console and the Scoreboard are at the top of the Players page.

The Server Browser is one list of every server, with Search, Refresh, Sort, Filters and Quick Join on top, and a row of chips under them: All / Favourites / Recent / On my network (each with a count) and Has space / My version / No password / Under 80 ms. The right side shows everything about the server you are on, or "What's new" while you are on the top row.

- [ ] Online, Co-op Story and Me open, and Esc goes back. After the list loaded once, the Online card says how many servers there are.
- [ ] Co-op Story → Host a Co-op Game opens the Host page with Co-op on; Online → Host a Free Roam Game with it off.
- [ ] In a game: Switch to Co-op leaves the game and opens Co-op Story (Switch to Online the same way). The Console and Scoreboard rows on the Players page open them.
- [ ] Each server shows a coloured badge, the version and a ping (a number, or "—" until it arrives).
- [ ] The right side says why a server is yellow or red, and the ping in ms or "n/a (...)".
- [ ] A tunnel server (link starting with `https://`): does it show a ping? Write it down, and the ping you see once you are in.
- [ ] Right on a server copies its link or address; paste it in Join by Link: same server.
- [ ] Enter on a server joins it. A server with a password asks for it on a small page first: the field shows `*`; a wrong password says so; the right one gets you in.
- [ ] An account server: after Join, the Server Account page opens.
- [ ] Sort: Left/Right on Sort changes the order (Best ping, Worst ping, Most players, Fewest players). Filters: search, Hide Empty, Joinable Only, a tag. Back from Filters keeps the list (no reload).
- [ ] The status line says "N servers up · M players online · updated ... ago". Leave the browser open for a minute: it reloads by itself about every 30 seconds and the list does not jump or empty.
- [ ] The chips: each one narrows the list, several together combine; the counts on All / Favourites / Recent / On my network match what you see. Click a chip with the mouse too.
- [ ] Search finds a server by its name, a tag, or the name of a player on it.
- [ ] Left on a server (or a click on its star) stars it; Favourites shows it. Restart the game: the star is still there. Join a server, come back: it is first under Recent (at most 8). Look in `mp.ini`: only addresses, never a password.
- [ ] Quick Join: a box says which server and why ("45 ms, 6 of 16, same version"); Join joins, Cancel stays. With every server full or locked it says none fits.
- [ ] On a server, the tiles show ping (after two refreshes "38-52 ms seen"), players with "peak N today", up for, PvP On/Off, world and connection, and the names of the players in the session. On an older server PvP and the names show "—" or are left out; nothing else breaks.
- [ ] Two PCs on the same network (or the same VPN): one hosts, the other opens the browser. The host's game appears under On my network with a LAN mark within a second, even when it is not public.
- [ ] "What's new" shows on the right while you are on Refresh, Sort or Filters. Without internet it says "Could not load the news" and shows what came with this version. If a post has a picture, it appears a moment after the text.

## 6e. Other players' movement and cars (0.21.0, two players)

Play together for 30 seconds or more at each step (the log writes its `[smooth]` line every 30 s), then both send your logs with `/sendlogs`. For each step write: smooth / some stutter / clearly wrong.

- [ ] Stand close without weapons, then walk and run. The log should show `[pose] skeleton-build hooks installed` and `[pose] rig ... learned`.
- [ ] Hold a pistol, aim and shoot. Is the gun in the other player's hand on your screen?
- [ ] Punch each other. Does the hit show and land?
- [ ] Jump, climb, fall from a height.
- [ ] One car, a driver and a passenger: swap seats, then get out of the driver's seat while the car still moves.
- [ ] Crash the car, shoot out a window, then repair it. Do both screens show the same damage?
- [ ] A rocket or a grenade, if you have one. Known: not shared yet; the log says `[projectile]`.

## 6f. The fixes from the first two-player test (0.22.0, two players)

Both players on 0.22.0. Both send logs with `/sendlogs` at the end.

- [ ] Both logs show `[pose] skeleton-build hooks installed`. If one says "in front of another mod's hook", write which mods you run.
- [ ] Each spawns a car: does the other one see it (not only the name and health)? Look for `[sync_vehicles] spawning copy` in the log.
- [ ] One dies and respawns: is there a frozen body next to them? Do they keep their clothes and hair?
- [ ] Fist fight: does each punch show, take a fair part of the health, and only hard blows knock you down?
- [ ] Fire a rocket near the other player and near cars: does the other one see and hear it? Does the damage match on both screens? Look for `[projectile]` lines.
- [ ] Damage a car door with gunfire, then drive: does the door stay steady on the other screen?
- [ ] Get in a car while the other one watches: does the copy sit down quickly, not ride on the roof?

## 6g. Events, races and duels (0.24.0, two players)

Both players on 0.24.0, on a 0.24.0 server. Both send logs with `/sendlogs` at the end.

- [ ] Main menu: is there an **Events** card? Inside: **Races** and **1v1 Duels**.
- [ ] **Duel:** Events → 1v1 Duels → Challenge a Player. Is the 3-2-1 smooth (no jumps)? After each kill, do both bars show the same score, with **YOU SCORED** / **<NAME> SCORED**? Look for `[duel] point:` (server) and `[ui] animation drawn` (mod).
- [ ] **Quick race:** set a map waypoint 500 m+ away, Events → Races → Quick Race to My Map Waypoint, invite the other one. Does the invitation card come? Do both get **Ready** once in a car? Does the car stay still during 3-2-1? Are the pin and the map marker on the next checkpoint?
- [ ] **Track race:** Races → Make a Track (name, 4+ points while driving, Save), then Open a Race on it with 2 laps. Does the lap count go up? Skip a checkpoint: are you sent back? Do both see the same results?
- [ ] While the menu or console is open and you type: does your character stay still? Look for `[input] menu or console open`.
- [ ] Pause the game (map open): do the other player's markers keep moving?
- [ ] Spawn a car from Tools while driving: is your car replaced (not one on top)?
- [ ] Stand on the roof of a moving car: look for `[players] we stand on something moving`.

## 6h. New menus, Arabic and server logos (0.24.0, one player)

1. Start the game. The first start makes the menu pictures from your game files (a few seconds). Open the menu: each page should have a picture behind the logo (cars on the car menu, a race on Events, and so on). A page with only the logo on night means the pictures did not load: send the log (look for `[ui] menu pictures`).
2. **Settings → Screen → Language → Arabic.** Every menu should read from the right and the Arabic letters should join. Switch back to English.
3. **Online → Server Browser:** the official server shows its animated logo next to its name and bigger in its details. A server without a logo shows its first letter.
4. In a session, open **Players**: you should see **you** (and **host**) beside the names and the ping on the right.
5. Send `ViceLink.log` with anything that looks wrong (a picture cut, text over text, a logo that does not move).

## 6i. The Vice Link phone, Team Deathmatch, money, Player IDs and pictures (0.25.0, two players)

Both players on 0.25.0, on a 0.25.0 server, both **signed in with Fluxer**. Both send logs with `/sendlogs` at the end.

- [ ] **Phone:** press the game's own phone button. Does the **Vice Link phone** come up, and the game's phone stay shut? Look for `[phone] the game's phone button opens the Vice Link phone` (or the line that says why not; then try `F2`). Move with the arrows or D-pad, choose with Enter or A, go back with Esc or B.
- [ ] **Players** in the phone: do you see the other one with their **picture** and **ID**? Open them: **Add friend**, **Message**, **Pay** ($100), **Teleport to them**. Does each one happen? Look for `[phone] choice:` lines.
- [ ] **Calls:** call the other one from the phone. Does their phone open on **Answer** when they press the phone button? Can you hear each other far apart? Hang up.
- [ ] **Wallet:** is the server's cash where the game shows money? Deposit $100, withdraw $100. Buy something in a shop: does the server's money go down? Leave the server: does your story money come back?
- [ ] **Player card over heads:** picture, `ID` label, name, health and armour bars with their numbers. Shoot the other one: does health go down and turn red at 25?
- [ ] **Team Deathmatch:** Events → Team Deathmatch → open a match, the other one joins. 3-2-1, GO; are you safe for 3 seconds (until you shoot)? Kill each other a few times: score bar, kill feed, callouts, VICTORY / DEFEAT. Do you come back where you were 3 seconds after the end?
- [ ] **Ammo:** fire half a clip, leave and join again: is the ammo the same?
- [ ] Send both logs, with anything that looked wrong.

## 7. A good report

```
Version: 0.14.0
Launcher: LarpCity / VODKA
I was: host / player
Time (PC clock): 18:57
What I did: dropped my pistol next to my friend
What I expected: he sees it and can take it with E
What happened: he saw nothing
Others in the session: 2 players
Attached: 0.14.0-Name-18-57.zip
```

One problem per report is easiest to fix. Thank you!
