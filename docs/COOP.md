# Co-op story mode (Experimental)

[العربية](COOP.ar.md) · [Back to the README](../README.md)

> **Experimental.** Co-op was built from two test sessions and changes with every release. Each player's game runs its **own copy of the story**; Vice Link keeps those copies in step. Some things already work well, some are new and not yet played, and some are not shared yet. Back up your story save before you play.

---

## What it is

Play the GTA VI story together on one server:

- **One player is Jason, one is Lucia.** The first player on each character keeps it.
- **Early in the story (chapter 1) there is only Jason.** Two players can both be Jason (0.19.1), or the others help with their own characters.
- **Up to 4 more friends** join with characters of their own (6 players at most).
- The story world stays as in the story: random events, trains and traffic. Police follow `police` in your `mp.ini` (off by default), and are always on during a story mission.

## How to start

1. **Everyone** installs the same Vice Link version (0.17.0).
2. The host picks **Co-op Story → Host a Co-op Game** (it opens the Host page with **Co-op** on; dedicated server: `coop = true` in `server.ini`).
3. The others join from **Co-op Story → Server Browser**. A Co-op server shows **Co-op** next to its name.
4. The story players: **Me → Character → Play My Story Character**. One takes Jason, the other Lucia. If your story has only Jason (chapter 1), you can both be Jason.

---

## When the story has only Jason (chapter 1)

At the start of the story there is no Lucia yet: the game lets you play **only Jason**. Co-op still works:

1. **One player is Jason.** They choose **Me → Character → Play My Story Character** and play the missions.
2. **Everyone else can be Jason too, or help with their own character.** If you join as Jason too, the server tells you who already plays Jason; you stay Jason, so your own save can go on. Nobody is kicked (0.19.1). To help with your own character instead, choose it in **Me → Character**.
3. **Stay close to Jason.** You see the mission's enemies and fight next to them.
4. **During a story cutscene you wait.** When it ends, you are brought next to Jason.

Later in the story, when Lucia is unlocked, a second player can be Lucia: if you join as a second Jason, the server tells you Lucia is free: switch with the character wheel if you like, or stay Jason.

---

## Who plays whom (0.20.0)

Everyone in a Co-op session sees who plays **Jason**, who plays **Lucia** and who plays **their own character**. The server reads it from each player's character and sends the list to everyone whenever it changes. Two or more players may be Jason (or Lucia) at the same time: nobody is kicked or forced to change.

When you pick in the menu:

- **Your own character:** Vice Link puts you in the character saved in **Profile** (save one first), the same way as before.
- **Jason or Lucia, from your own character:** you go back to your story character, as with **Play My Story Character**.
- **Jason ↔ Lucia:** Vice Link puts you in a body of the other one (the same way as your own character: the story character you leave stays hidden under you for the way back), only when your story has the other one (in chapter 1 Lucia shows **Not in your story yet**). Your story still counts your save's character: missions, money and outfits stay that one's; the body wears a default outfit. On a story mission, or when the change fails, you are told to use the game's **character wheel** instead. The body ends with the session.
- Not in a vehicle: get out first (the change waits until you are on foot).
- A change that has not happened after 60 s is reported with the reason (for example "in a vehicle (get out to change character)").

## Does a mission count for everyone?

**Only for the players who finish it in their own game.** Each game runs its own copy of a story mission, and Vice Link has no proven way to pass a mission in someone else's game. What happens today when two players (two Jasons, say) play the same mission:

- Each of you keeps **your own** mission enemies and objectives; the other's enemies are not shown as copies (they would be doubled). Clear your own copy to finish it.
- The **mission car** is shared (0.19.1): you see the area owner's one, and yours stays alive under it.
- Cutscenes, mission buttons and dialogue choices wait for each other (60 s at most), so your copies stay at the same step.
- **New in 0.20.0:** when you start a mission another player is on (same mission in both games), the server tells you that each game runs its own copy. When one copy ends, the others still on it are told, so nobody thinks it counted for them. The game does not tell us whether a copy **passed or failed**, so the message says it ended.

Helpers who are **not** on the mission (their own character, or a story character not on it) fight the area owner's enemies: their shots count in the owner's game.

---

## What works now

| Feature | What happens | State |
|---|---|---|
| Co-op in the server list | **Co-op** next to the server's name; 6 players at most | ✅ Live |
| Jason and Lucia, shared if needed | A second Jason or Lucia is told once who plays it, and pointed to the free one if their story can switch. Nobody is kicked or made to change body (chapter 1 needs Jason in every save). Thanks to LimeColobus | 🧪 Changed in 0.19.1 |
| Story world kept | Random events, trains, traffic; no empty world, no mission lock. Police follow `police` in `mp.ini`, on during a story mission (police are not shared yet) | 🧪 Police rule changed in 0.21.0 |
| Shared missions | The player on a mission owns the area; its people (enemies included) are shown to the players near it | 🧪 Played in tests |
| Mission people in full, for helpers too | The mission's people are shown with their clothes, weapons, aim, shots and deaths to every player in the area, the helpers who did not start the mission included. Your shots on them count, and theirs hurt you | 🧪 New in 0.18.0 |
| One mission car for everyone (0.19.1) | Each game runs its own copy of a mission, so its car, boat, plane or helicopter was there twice. Now the area owner's is the one everyone sees; a player on the same mission hides their own (kept alive on the shared one), and it is wrecked with it, so their mission goes on. Thanks to LimeColobus | 🧪 New in 0.19.1, not yet played |
| Shared street cars | The cars around the area owner, driven or parked, with the people inside, are the same for everyone near them | 🧪 New in 0.18.0 |
| Cutscenes start together | The first player to reach a cutscene waits on its first frame until the other story player reaches it, then it plays for both (60 s at most) | ✅ Seen working in game |
| Players outside the mission | Told to wait during a story cutscene, then brought next to the story players if they are more than 5 m away | 🧪 New, in testing |
| Paused players | A player in the pause menu (ESC) stays visible with **(paused)** instead of disappearing | 🧪 New, in testing |
| Skip by vote | Pressing the game's normal skip button is a vote; the cutscene is skipped when everyone in it presses skip | ⚗️ New, not yet confirmed in game |
| Mission buttons together | A door, a window, knocking or hitting starts a short scene: the first player waits on it until the other does the same, then it plays for both | ⚗️ New, not yet played |
| Dialogue choices by vote | Lock on to someone and choose (talk, insult, accept, decline...): your choice is a vote, the game pauses for you until the other chooses; the most chosen option is played for everyone (a tie goes to the first choice; after 60 s yours is played) | ⚗️ New, not yet played |
| No double Jason or Lucia | In a mission you see the player; in a cutscene the story's own character plays its part and the players are hidden; a story character the mission seats in a player's seat is shown there | 🧪 New, in testing |
| Sky camera at join and leave | The camera rises into the sky when you join or leave a Co-op server, and on a far teleport, so the place is loaded when you land | ⚗️ New in 0.19.0 |
| Tools page | Waypoint teleport, weapons and cars from the menu, when the host allows **Free Tools** | ⚗️ New in 0.19.0 |
| Who plays whom | Everyone sees who plays Jason, Lucia or their own character, updated within a second of any change; two or more may play the same one | ⚗️ New in 0.20.0, not yet played |
| Pick a character from the menu | Own character ↔ story character, and Jason ↔ Lucia as a body, by Vice Link; on a mission Jason ↔ Lucia with the game's character wheel (you are told to); a change not done in 60 s is reported with the reason | ⚗️ New in 0.20.0, not yet played |
| Story saves | **Me → Story Saves** (also on the Co-op Story page): your saves by mission, slot and age; Enter backs one up to `mods\ViceLink\save-backups\`. To put one back, close the game, then copy the backup's folders into `Larp\data\7952987A\saves\0009000000000001\` (the game writes its saves while it runs, so Vice Link never puts one back itself). LarpCity only for now | ⚗️ New in 0.20.0, not yet played |
| Sessions | **Me → Sessions**: your last 30 sessions (server, when, how long, players met), in `mods\ViceLink\sessions.txt` on your PC only, no addresses | ⚗️ New in 0.20.0, not yet played |
| Same mission, told when a copy ends | Players on the same mission are told when they start it together and when one copy ends; each must finish their own copy for it to count. Pass or fail is not known | ⚗️ New in 0.20.0, not yet played |
| Co-op log | `mods\ViceLink\ViceLink-coop-<date>_<time>.log` for every session (chat text is never written) | ✅ Works |

✅ works · 🧪 in testing · ⚗️ new, not yet played

---

## What you need for it to work well

1. **Everyone on the same version.** An older version joins without Co-op.
2. **A copy of your story save.** Co-op lets the game save the story as it goes.
3. **Best: one Jason and one Lucia** (in chapter 1 you can both be Jason). Others may play their own characters from **Profile**.
4. **Start missions together.** Both story players stay close and start the same mission. The player on the mission owns the area, so its people are shared within about 250 m.
5. **Do the same thing at the same place.** Cutscenes, mission buttons and choices wait for the other story player, for 60 s at most. If you don't get there in time, the game goes on without you.
6. **Short sessions first** (15–30 minutes, one mission), then send the logs.

## What not to do

- Don't play Co-op only on your main save without a copy.
- Don't expect a mission to count for you because another player finished it: finish your own copy.
- Don't start two different missions in the same place: two missions fight over the same area.
- Don't expect your shots to kill another player's mission enemies: on your screen they are copies; the real ones are in the game of the player on the mission.
- Don't quit the game during a cutscene: finish or skip it first.
- Don't delete the `ViceLink-coop-*.log` file before sending it when something went wrong.

---

## Problems that can happen

| Problem | Why | What to do |
|---|---|---|
| The game stops on the first frame of a cutscene or a mission scene | It waits for the other story player (by design) | The other player goes to the same place and does the same thing; after 60 s it goes on by itself |
| A pause you didn't expect, up to 60 s | The game may play short scenes on the player for things that are not mission buttons | Send the logs with the time: the next build will leave those out |
| The cutscene starts early | Pressing ESC while waiting can let the game go on | Don't open the pause menu while waiting |
| Skip or a choice doesn't react | The button reading is new and not confirmed in game | Press again; send the logs (`skip pressed` / `lock-on option` lines) |
| A choice plays twice or differently | Not confirmed yet that the choice is held back before it runs | Send the logs with the time |
| Phone calls go to the story character | The mission script decides who calls; this can't be changed | Nothing to do |
| Street cars differ between players | Only the area owner's cars are shared (up to 16 within 150 m) | Stay near the player on the mission |
| A mission that needs both characters starts only for one player | Each game runs its own story | Start it together; send the logs if it fails |
| Two missions near each other behave strangely | Two missions fight over the same area | Play one mission at a time |

## Sending logs

When something goes wrong, write down the time (for example 22:41) and what happened. Then send, from **every** player:

- `mods\ViceLink\ViceLink.log`
- `mods\ViceLink\ViceLink.1.log` too if the game crashed and you started it again (the crashed run's log)
- `mods\ViceLink\ViceLink-coop-<date>_<time>.log` for that session (the newest 10 are kept)
- any code like `VL-HANG-001` you saw ([LOG_CODES.md](LOG_CODES.md))

See also [TESTING.md](../TESTING.md).
