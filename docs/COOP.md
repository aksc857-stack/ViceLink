# Co-op story mode (Experimental)

[العربية](COOP.ar.md) · [Back to the README](../README.md)

> **Experimental.** Co-op was built from two test sessions and changes with every release. Each player's game runs its **own copy of the story**; Vice Link keeps those copies in step. Some things already work well, some are new and not yet played, and some are not shared yet. Back up your story save before you play.

---

## What it is

Play the GTA VI story together on one server:

- **One player is Jason, one is Lucia.** The first player on each character keeps it.
- **Up to 4 more friends** join with characters of their own (6 players at most).
- The story world stays as in the story: police, random events, trains and traffic.

## How to start

1. **Everyone** installs the same Vice Link version (0.17.0).
2. The host ticks **Co-op** on the **Host** page (dedicated server: `coop = true` in `server.ini`).
3. The others join from the **Server Browser**. A Co-op server shows **Co-op** next to its name.
4. The two story players: **Profile → Play My Story Character**. One takes Jason, the other Lucia.

---

## What works now

| Feature | What happens | State |
|---|---|---|
| Co-op in the server list | **Co-op** next to the server's name; 6 players at most | ✅ Live |
| Jason and Lucia, one player each | A second player on the same character is warned, then removed after 2 minutes | 🧪 Played in tests |
| Story world kept | Police, random events, trains, traffic; no empty world, no mission lock | 🧪 Played in tests |
| Shared missions | The player on a mission owns the area; its people (enemies included) are shown to the players near it | 🧪 Played in tests |
| Cutscenes start together | The first player to reach a cutscene waits on its first frame until the other story player reaches it, then it plays for both (60 s at most) | ✅ Seen working in game |
| Players outside the mission | Told to wait during a story cutscene, then brought next to the story players if they are more than 5 m away | 🧪 New, in testing |
| Paused players | A player in the pause menu (ESC) stays visible with **(paused)** instead of disappearing | 🧪 New, in testing |
| Skip by vote | Pressing the game's normal skip button is a vote; the cutscene is skipped when everyone in it presses skip | ⚗️ New, not yet confirmed in game |
| Mission buttons together | A door, a window, knocking or hitting starts a short scene: the first player waits on it until the other does the same, then it plays for both | ⚗️ New, not yet played |
| Dialogue choices by vote | Lock on to someone and choose (talk, insult, accept, decline...): your choice is a vote, the game pauses for you until the other chooses; the most chosen option is played for everyone (a tie goes to the first choice; after 60 s yours is played) | ⚗️ New, not yet played |
| No double Jason or Lucia | In a mission you see the player; in a cutscene the story's own character plays its part and the players are hidden; a story character the mission seats in a player's seat is shown there | 🧪 New, in testing |
| Co-op log | `mods\ViceLink\ViceLink-coop-<date>_<time>.log` for every session (chat text is never written) | ✅ Works |

✅ works · 🧪 in testing · ⚗️ new, not yet played

---

## What you need for it to work well

1. **Everyone on the same version.** An older version joins without Co-op.
2. **A copy of your story save.** Co-op lets the game save the story as it goes.
3. **Exactly one Jason and one Lucia.** Others pick their own characters in **Profile**.
4. **Start missions together.** Both story players stay close and start the same mission. The player on the mission owns the area, so its people are shared within about 250 m.
5. **Do the same thing at the same place.** Cutscenes, mission buttons and choices wait for the other story player, for 60 s at most. If you don't get there in time, the game goes on without you.
6. **Short sessions first** (15–30 minutes, one mission), then send the logs.

## What not to do

- Don't play Co-op only on your main save without a copy.
- Two players must not take the same story character.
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
| Street cars differ between players | Street traffic is not shared yet | Nothing to do yet |
| A mission that needs both characters starts only for one player | Each game runs its own story | Start it together; send the logs if it fails |
| Two missions near each other behave strangely | Two missions fight over the same area | Play one mission at a time |

## Sending logs

When something goes wrong, write down the time (for example 22:41) and what happened. Then send, from **every** player:

- `mods\ViceLink\ViceLink.log`
- `mods\ViceLink\ViceLink-coop-<date>_<time>.log` for that session

See also [TESTING.md](../TESTING.md).
