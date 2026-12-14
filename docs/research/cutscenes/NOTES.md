# Mission cutscenes (0.20.0 study)

Goal: learn how mission cutscenes run in the 1.0.2.1 Xbox build, and whether one can be
mirrored to a second player. Code: `mp/src/sync/cutscene_probe.rs`. Tester steps: `TESTING.md` 6b.

## 1. What a cutscene is

- **A live AnimScene, not a video.** The GTA V `CUTSCENE::` system is not used by any of the
  693 decompiled scripts. A cutscene is an AnimScene that plays authored animation on live
  entities (the player, story peds, cars), with its own camera.
- 3445 `_CREATE_ANIM_SCENE` call sites in 539 scripts (doors, windows and knocks use the same
  system as cutscenes).
- How a mission starts one (airportheistscope.txt, around lines 5226, 10700 and 14869):
  1. `s = ANIMSCENE::_CREATE_ANIM_SCENE(joaat(name), 0, {}, 0, 1)`
  2. `s->SetEntity(joaat("jason"), PLAYER_PED_ID(), 0)`, then the other roles (story peds from
     `_GET_PERSCHAR_PED_BY_NAME`, cars from `_GET_VEHICLE_BY_NAME`)
  3. `s->Load()`, then wait for `IsLoading` / `IsLoaded` / `IsMetadataLoaded`
  4. `s->Start()`
- Scene asset names (`.zas`) are listed in the SparkIV extract's `list_*.txt` files under
  `anim\cinematic\animscene`.

## 2. Natives (handler RVAs)

| Native | Hash | Handler | Notes |
|---|---|---|---|
| `_CREATE_ANIM_SCENE` | `0x6E60C14FB1196778` | `0x04BF3120` | impl `0x04C0D080 (out, nameHash, u64, u64, bool, bool)`; returns a script object (see 3.3) |
| `_IS_CUTSCENE_PLAYING` | | `0x04BF56C0` | used by `coop_scene.rs` |
| `IS_ENTITY_PLAYING_ANIM_SCENE` | | `0x03C0E450` | used by `coop_scene.rs` |
| `_FIND_SCENE_FOR_ENTITY` | `0x9537FF710F2109A1` | `0x04BF3A70` | see 3.1 |
| `_CAN_CREATE_ANIM_SCENE` | | `0x04BF2660` | |
| `_IS_ANIM_SCENE_REGISTERED` | | `0x04BF52F0` | |
| `TAKE_OWNERSHIP_OF_ANIM_SCENE` | | `0x04BF9C50` | |

## 3. Read in the exe for the probe

### 3.1 Finding the player's scene without a script object

`_FIND_SCENE_FOR_ENTITY` (`0x04BF3A70`) takes the native lock, copies the 16-byte entity handle
from slot 0 and calls `0x04C0BB50(out, &handle)`:

1. `0x03162EB0(&u64, &handle)`: the engine lookup. Path 1 hashes the handle (`0x03162D20`)
   and reads a table qword; path 2 finds the entity (`0x03158710`), takes its bucket lock
   (`0x04EDA510` / `0x04EDA530`) and builds the handle from `[ent+0x60]` (`0x054F86A0` just
   stores lo/hi). Every other path writes 0 (`0x0525FBB0`). So: **out = scene handle (u64), 0 = none.**
2. Only if non-zero: `0x04BFD530(out, &id)`, which **allocates a script (GC) object**
   (`0x002A5CA0` -> `0x05369240`, with card-table write barriers) and stores the handle at
   `obj+0x10` (`0x04BFD700`).

The probe calls step 1 only. Step 2 is the same kind of call as `PLAYER_ID`, which crashes when
called from the main tick (it allocates from the script thread's pool).

### 3.2 The method wrappers

Every read wrapper has the same shape (GetTime `0x04BFF270` shown):

```text
rax = [ctx]          ; args
rax = [rax]          ; slot 0: the script object
(write barrier on a stack local only when rax is inside the GC range: not for our object)
rcx = [rax+0x10]     ; the u64 scene handle
call inner(handle)   ; 0x011E2F10 builds a handle ref, 0x04DA3550 -> 0x05171F20 checks it,
                     ; 0x04EDA870 finds the scene and takes its bucket lock; 0 / false if not
[ctx+8] = result
```

No native lock and no allocation. A 0x18-byte object of our own with the handle at `+0x10` is
all they read. An invalid or stale handle returns 0 / false (the lookup fails, nothing is read).

| Method | Wrapper | Inner | Result |
|---|---|---|---|
| IsRunning | `0x04BFE6D0` | `0x04BFE690` -> `0x04EDA480` | bool |
| IsFinished | `0x04BFE790` | `0x04BFE750` -> `0x00E21CE0(_, 1)` | bool |
| GetTime | `0x04BFF270` | `0x04BFF230` -> `0x002437A0` (scene `+0x460`) | f32 |
| GetPhase | `0x04BFF1A0` | `0x04BFF160` -> `0x01FFF1D0` | f32 |
| GetRate | `0x04BFF0D0` | `0x04BFF090` -> `0x00242AB0` | f32 (default from a constant when invalid) |
| SetRate | `0x04BFF010` | `0x04BFEFC0` -> `0x00249AD0` | slot 1 = f32 |
| SetPaused | `0x04BFEF30` | `0x04BFEEF0` | slot 1 = bool (dword != 0) |

Other names from the class registration (`0x01D7B380`, joaat -> wrapper): Load `0x019AB850`,
IsLoading `0x05ABF7B0`, IsLoaded `0x04BFD760`, IsMetadataLoaded `0x04BFD8E0`, Start `0x04BFE460`
(engine `0x00E26350`), Abort `0x04BFE530`, SetEntity `0x04BFFC30` (slot 1 role hash, slots 2-3
entity handle, slot 4 flag), RemoveEntity `0x04C00D90`, CanSkip `0x04C017A0`, get_Id `0x04C01540`
(16-byte id via `0x03162F90`), get_Name `0x04C02290`. About 70 methods are still unnamed. No
seek method is known.

**get_Name returns an empty string** in this build (`0x04C02280` = `0x006B19E0(0, 0, 0)`), and it
would allocate a string object. So the probe cannot read a scene's name; it logs the handle.

### 3.3 Creating a scene

`_CREATE_ANIM_SCENE` impl `0x04C0D090`: builds a params block (name hash, args), creates the scene
through `0x03162910` / `0x0179D200` (-> `0x03147240`, then `0x0179D2D0` on the new scene), and
wraps it with `0x04BFD530` (GC allocation). Who owns and frees a scene made without that script
object is not known.

## 4. What the probe does (0.20.0)

Runs while connected to any server, on the game thread, every 500 ms:

- `0x03162EB0` with the local player's handle (after `alive::check`) -> scene handle.
- For a scene: IsRunning, IsFinished, GetTime, GetPhase, GetRate on our own object.
- Any read without an address or a non-finite float stops the probe for the session, with
  the reason logged.

Log lines (all `[cutscene]`):

```text
start scene 0x... on the local player (cutscene playing true; name: not read, no proven getter)
scene 0x... t 3.250 phase 0.041 rate 1.000 running true finished false     (every 500 ms, 1200 at most)
end scene 0x... after 78.5s: finished (last time 78.400, phase 1.000)
end scene 0x... after 12.0s: stopped before the end (abort, skip or replaced) (...)
```

Opt-in from chat (`/cutscene ...`, handled in `chat.rs` before anything is sent):

- `dump`: one line with everything above.
- `rate`: SetRate 1.1 for 2 s, reads how far time moved, restores the rate it read before.
- `pause`: SetPaused(true) for 2 s, reads time, SetPaused(false), then reads time again.
- `off` / `on`: stop / resume the probe (back on at the next join).

Each experiment: refused when no scene runs, when another runs, or during a co-op hold. Hard
limit 5 s: past it, it restores and cancels with the reason. If the scene ends first, it is
cancelled (nothing to undo). If the session ends, the module keeps ticking until it restored.
Nothing retries.

## 5. Left out, and why

- **Hook logging** of `_CREATE_ANIM_SCENE`, `SetEntity` and `Start`: the repo has no general
  function hook. `vicelink-hookhub` only patches fixed `E8` callsites (main tick, pause-safe
  tick, camera update, skin matrices) and Present / input. A new inline detour on a native
  handler is new, untested hooking code: left out. The per-mission scene and role table can
  be read from the scripts instead (section 1).
- **Creating a scene from the mod** (experiment "create, Load, Start"): needs either the
  native (GC allocation from the main tick, see 3.1) or the engine path in 3.3, whose owner
  and cleanup are unknown. Left out.
- **The scene's name and roles at run time**: no proven getter (3.2).

## 6. What the next test proves

| Question | Answer from the log |
|---|---|
| Is a cutscene an AnimScene on the player? | `start scene` lines line up with `_IS_CUTSCENE_PLAYING` (cutscene playing true) |
| Can the scene be found and read from the mod? | status lines with time moving |
| Time base: seconds, and phase 0..1? | time vs wall clock; phase at the end |
| Finish vs skip | `end ... finished` vs `stopped before the end` |
| Can a second game be kept in step? | `rate result` (time moves x1.1) and `pause result` (time stands still, then moves) |

If rate and pause both work, a mirror is possible without seeking: both players start the same
mission scene (each game plays its own copy, as today with `/coopscene`), and the one that is
behind runs at a slightly higher rate until the times match, or the one ahead pauses. What it
still needs: the scene's name (to know both play the same one) and the roles (to put the other
player's character into a role instead of a story ped), which need the hook left out above.
