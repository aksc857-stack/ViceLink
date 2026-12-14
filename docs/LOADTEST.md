# Load test

`mp-server/examples/loadtest.rs` starts many fake players (bots) that speak the real game protocol to a server on the same machine: they join, walk and drive in circles, send poses 30 times a second, chat now and then, and measure what comes back. It answers "how many players can this machine hold?" before real players find out.

It only talks to a server on this machine (loopback), so the bots and the server share the CPU: the numbers are a lower bound for the server alone.

## Run it

```bash
cargo build --release -p vicelink-mp-server --bin vicelink-server --example loadtest

# The load test starts its own server (free port, temporary folder, nothing listed) and
# measures it from the inside:
target/release/examples/loadtest --bots 50  --secs 60 --server-exe target/release/vicelink-server
target/release/examples/loadtest --bots 200 --secs 60 --server-exe target/release/vicelink-server --threads 8
```

On Windows add `.exe`. On a VPS run it there, with the server stopped (it uses its own port anyway) or before players come. `--help` lists every option:

| Option | Meaning |
| --- | --- |
| `--bots N` | How many bots (the server's `max_players` is set to match, up to 200) |
| `--clusters K` | Groups of bots, 2 km apart. Default: one group per 50 bots. One group of 200 (`--clusters 1`) is the worst case: everyone sees everyone |
| `--secs S` | Length of the test. The first 10 % is the join phase and is not measured |
| `--threads T` | Threads running the bots. Give the bots enough threads, or they become the bottleneck |
| `--server-exe PATH` | Start and measure this server. Without it the bots go to `--addr` (a server you started) and only the client side is measured |
| `--no-pose` | No poses, for comparison |

A running server also prints its own numbers with the console command `perf` (since the last `perf`).

## From your PC to your own VPS (`--remote`)

On a small VPS the bots and the server fight for the same few cores, so the numbers say little. Run the bots on your PC and only the server on the VPS:

1. Start your **own** test server (not a public one) with `VICELINK_LOADTEST_IP=<your PC's public IP>` in its environment, and `max_players` high enough. Since 0.20.0 a server allows 32 connections and 8 quick handshakes per address; this lifts that **for that one IP only** (each bot port counts on its own) and logs a warning. Never leave it on.
2. `loadtest --remote --addr <vps-ip>:<port> --bots 20 --secs 60 --stagger-ms 100`, then more bots step by step.
3. Type `perf` in the server console (or `console.cmd`) right after the run for the server's own numbers.
4. Remove `VICELINK_LOADTEST_IP` and restart the server.

All the bots' traffic goes through **your home internet**: a group of 50 bots close together downloads about 60 Mbit/s. Spread them (`--clusters`) and grow slowly; if your line is full, the numbers measure your line, not the server.

## Reading the report

`--- 0. Server` (only with `--server-exe`) is measured inside the server:

- **CPU**: of one core, all server threads together. 100 % = one full core.
- **game thread busy**: the thread that runs the game. Near 100 % means it cannot keep up (marked `SATURATED`): packets wait, pings grow.
- **Dropped by the server**: packets the sender threads could not send in time. 0 is good; more means the machine or its network is full.
- **In / Out**: packets and bytes per second (game bytes; a real network adds about 28 bytes per packet for UDP/IPv4).
- **Maintenance tick**: time of the 50-per-second housekeeping step (p50 / p99 / max).

Sections 1 to 6 are what the bots saw: joins and refusals, disconnects, each bot's upload and download, ping (RTT), relay delay and lost packets, and the pose rate by distance. Watch the **RTT p99** (a few ms on loopback is healthy) and **late>100ms**.

## Results so far (local, not a VPS)

One desktop PC: a current 8-core desktop CPU (16 threads), 32 GB, Windows 11, loopback network, bots on the same PC. Version 0.19.1 with the Phase 5 sender threads. **These are local numbers**: a VPS has fewer, slower cores, and a real network link; Linux numbers are not measured yet.

| Test | Server CPU | Game thread | Out | In | Tick p99 | Ping (RTT) p99 | Dropped |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 50 bots, 1 group, 25-30 s (2 runs) | 58-134 % of a core | 7 % busy | 85k pkts/s, 251 Mbit/s | 3.9k pkts/s, 13 Mbit/s | 120 us | 21 ms | 0 |
| 200 bots, 4 groups of 50, 40 s, 8 bot threads | 367 % (3.7 cores) | 43 % busy | 361k pkts/s, 1022 Mbit/s | 18.7k pkts/s, 52 Mbit/s | 1.8 ms | 36 ms | 267k (7 %) |

- 200 bots all joined and stayed connected (0 timeouts, 0 kicks); reliable messages: 4 resends out of 943.
- At 200 the PC's loopback could not carry 1 Gbit/s of small packets: about 7 % of the server's packets were dropped by the sender queue (by design, like a full network link, instead of growing delays). The game thread itself was still at 43 %.
- Before the sender threads, the single server thread did all sending itself: 200 bots saturated it (100 % busy), pings grew to about 22 s, and the server read only 2.4k of the 25k packets per second the bots sent. 50 bots used 74 % of it, of which 69 % was sending.
- Most of the traffic is poses (about 870 bytes each, up to 30 per second to every player within 25 m). That is what grows with crowds.

## Results on the project VPS (0.20.0, Linux)

2 vCPU, 3.8 GB, Debian 12, Docker. To measure the server alone, it was pinned to **one core** (`--cpuset-cpus=0`) and the bots ran on the other core over loopback (`taskset -c 1`), so a home line is not in the way. 45 s per run, encrypted sessions (0.20.0).

| Test | Server busy (1 core) | Out | Ping (RTT) | Verdict |
| --- | --- | --- | --- | --- |
| 50 players in **one crowd** (all within 25 m) | 97 % (saturated) | 23.5 MB/s, 188 Mbit/s | p50 6.4 s | Too much for one core |
| 50 players in 5 groups of 10 | 67 % | 14.6 MB/s, 117 Mbit/s | p50 0.3 ms, p99 5 ms | Smooth |
| 100 players in 10 groups of 10 | 97 % (saturated) | 18 MB/s | p50 8 s | Too much for one core |

- Most of the work is **sending** (50-65 % of the game thread): every pose goes to every player near it, sealed one by one. Crowds cost the square of their size.
- One core holds about **50 players spread over the map**; the second core helps the sender threads, so the whole VPS should hold more, but that is **not measured** (bots and server would share cores).
- At 50 spread players the server sends ~117 Mbit/s: the VPS network port may be the next limit (not measured).
- The public server on the same VPS (3 players during the runs) saw no timeouts.

**For this VPS:** keep `max_players` at 32-48 until a run with bots on another machine shows more. This is a small, low-end VPS: stronger machines (more and faster cores, a faster network port) can set `max_players` up to 200; measure them the same way.

## To do before promising 200 players

- **Big crowds (next after 0.20.0):** a crowd costs the square of its size (every pose to every near player, sealed one by one). Ideas to study: fewer poses to players farther inside a crowd, sending each pose once per sender thread batch, cheaper sealing per packet.

- Run on the target VPS (Linux), with real players or bots on other machines.
- 200 players in one group (`--clusters 1`): about 4 times the traffic of 4 groups.
- The public server list accepts at most 64 players per server for now.
