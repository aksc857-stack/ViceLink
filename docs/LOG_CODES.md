# Vice Link log codes

When something fails or is given up, Vice Link writes a short code like `VL-NET-003` in the log
and, where it reaches you, in the message you see. Tell us that code when you report a problem:
it says exactly what happened. How to send your logs: [TESTING.md](../TESTING.md#3-after-you-play-get-your-log).

The list lives in `crates/vicelink-diag/src/codes.rs`; a test checks that every code there is in
this table. A number is never reused.

## Connection (`NET`)

| Code | What happened | What to do |
|---|---|---|
| `VL-NET-001` | Refused: your mod or protocol version differs from the server's (or a needed feature is missing) | Install the same Vice Link version as the host |
| `VL-NET-003` | Refused: wrong or missing join password, or locked out for 15 min after 5 wrong tries | Ask the host for the password (Join page, Password); after a lockout, wait the time shown |
| `VL-NET-004` | Refused: you are banned on this server (the notice gives the end time and reason) | Talk to the server owner |
| `VL-NET-005` | Refused: the server is full | Try again later |
| `VL-NET-009` | Refused for another reason | Send both logs |
| `VL-NET-010` | Kicked by the owner, an admin or a server rule (the reason is in the server log) | Read the reason in the message |
| `VL-NET-020` | The server heard nothing from you for its timeout and removed you | Check your connection; send both logs |

## Start-up of the mod (`INIT`)

| Code | What happened | What to do |
|---|---|---|
| `VL-INIT-001` | `rvas.json` not found: no game hooks this run | Reinstall with `Install-ViceLink.cmd` |
| `VL-INIT-002` | HookHub could not attach: Vice Link stays off | Send `ViceLink.log` |
| `VL-INIT-003` | The game's main tick could not be hooked: no sync this run | Check the game version; send `ViceLink.log` |
| `VL-INIT-004` | The game image was not found within 120 s | Send `ViceLink.log` and your launcher's log |
| `VL-INIT-005` | The old DLL is also loaded: Vice Link stays off until the game restarts | Restart the game once |

## Hangs and slow work (`HANG`)

| Code | What happened | What to do |
|---|---|---|
| `VL-HANG-001` | The game thread is stuck inside a Vice Link step. The log line names the step and lists the last 100 steps before it | Send `ViceLink.log` (also after a crash) |
| `VL-HANG-002` | The game thread has not reached Vice Link for a while and is not inside any Vice Link step: pause menu, loading screen, or stuck in game code | Nothing if the game was loading; otherwise send the log |
| `VL-HANG-003` | The server loop is stuck (the line names where) | Send the server log |
| `VL-HANG-004` | One server loop pass took too long (the line names the slow parts) | Send the server log if players noticed lag |

## Spawning other players, cars and people (`SPAWN`)

| Code | What happened | What to do |
|---|---|---|
| `VL-SPAWN-001` | A spawn failed; it is tried again | Nothing unless it repeats |
| `VL-SPAWN-002` | A spawn was given up after its retries: someone or something stays invisible | Send `ViceLink.log` with the time |

## The log itself (`LOG`)

| Code | What happened | What to do |
|---|---|---|
| `VL-LOG-001` | The log reached its size cap (50 MB): from there only warnings and errors are kept, until the next start | Send the log anyway; it still has the start and every warning |
| `VL-LOG-002` | Log lines were dropped because the log queue was full | Send the log; the line says how many |
