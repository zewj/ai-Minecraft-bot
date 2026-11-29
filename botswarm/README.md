# botswarm

Headless Minecraft 26.3 bots on real Microsoft accounts. They follow orders from chat or from the **botcontrol** Fabric mod. Think Baritone, but for a whole team of bots: they path anywhere (digging, pillaring and bridging when they have to, or flying in creative), mine anything, farm, and build Litematica schematics together.

## Running

```
cargo run --release -- <server-address> <your-player-name>
```

- `accounts.txt`: one Microsoft account email per line, one bot per account. The first run prints a microsoft.com sign-in link for each account. After that the logins are cached.
- `<your-player-name>` is the **owner**. The owner can always command the bots and decides who else may.

Files next to the working directory:

| File | What |
|---|---|
| `botswarm.toml` | Settings (written with the defaults on the first run) |
| `botswarm.log` | Log file (see `[log]`) |
| `authorized.txt` | Players the owner authorized (`!auth name`) |
| `supply.txt` | Supply chests (`!supply add x y z`) |
| `jobs.txt` | Builds in progress, so they survive restarts (`!resume`) |
| `schematics/` | `.litematic` files. Upload them with the mod or copy them in. |
| `placement_rules.txt` | How each kind of block has to be placed to face the right way. The bots learn this while building. |

## Orders

Type `!command` in chat for every bot, or `/msg <bot> command` for one bot. With the mod installed, use its panel instead (press **B**).

| Order | Does |
|---|---|
| `goto x y z`, `goto x z`, `goto y` | Go there whatever it takes: dig, pillar up, bridge across, or fly in creative |
| `come [x y z]` | Walk to you, or to the coordinates. Only digs if it gets stuck. |
| `follow [player]` | Follow you or someone else. Several bots keep to a ring around the player instead of piling up. |
| `mine <blocks> [count]` | Mine and collect, e.g. `mine diamonds 20`, `mine iron,coal`, `mine oak_log`. Aliases: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone. Bots sharing an order share the count. When nothing is loaded nearby they go exploring. When the inventory is full they empty it into supply chests. |
| `chop` | `mine logs` |
| `farm [radius]` | Harvest and replant ripe crops around you, until `stop` |
| `build <file> [x y z] [rot=90] [mirror=lr\|fb]` | Build a schematic with its origin there (default: your feet). Every bot that gets the order works on the same build. |
| `clear x1 y1 z1 x2 y2 z2` | Dig out a box |
| `resume` / `resume clear` | Restart the saved builds, or forget them |
| `buildinfo` | Build progress, materials still needed, and why blocks failed |
| `creative auto\|on\|off` | Creative behaviour: follow the server's gamemode, or force it on or off |
| `supply add x y z` / `remove` / `list` / `clear` | Chests the builders take materials from and the miners drop loot into |
| `give [player]` | Bring over everything that isn't gear or food |
| `materials <file>` | A schematic's material list (the full list is saved to `schematics/<file>.materials.txt`) |
| `schematics` | List the schematic files |
| `status`, `stop`, `help`, `bots` | |
| `auth <player>`, `unauth <player>`, `authlist` | Owner only: who may command the bots |

## Creative mode

With `creative.mode = "auto"` (the default), the bots use creative behaviour whenever the server puts them in creative. `"on"` and `"off"` force it, and so does the `creative` command at runtime. In creative:

- **Flying:** they fly instead of walking (`creative.fly`), along a 3D route planned through open air. If no route is found, they walk instead.
- **Materials:** any block they need appears in the hotbar, so there are no inventory checks, restocking or "missing materials" reports.
- **Placing:** blocks with nothing to place against are placed against thin air, so floating parts get no scaffolding.
- **Survival chores:** no eating, fleeing or fighting, and no tool checks when mining.

In survival everything works as before: walking, pillaring and bridging, inventory and supply chests, and scaffolding.

## How navigation recovers

Every trip and job uses one navigator. Short searches go first (`pathing.min_timeout_ms`/`max_timeout_ms`). When a bot makes no real progress for `pathing.stuck_seconds`, it escalates step by step:

1. Search much longer, to find detours.
2. Allow digging, pillaring and bridging.
3. Step off and jump in a random direction to come loose.
4. Fly, in creative.
5. Report that it's stuck.

The bots also keep out of each other's way. They choose places to stand away from other bots (`pathing.bot_spacing`), and never place a block into another bot or dig out the one it stands on.

## How the builder works

- **Order of work:** it digs out blocks that don't belong (top down), then places blocks bottom up. Torches, buttons and other blocks that hang on something go after the block they hang on.
- **Scheduling:** the plan is scanned about once a second into a shared task list. Each bot takes the best task near it and *leases* it. If the bot doesn't finish in `build.claim_lease_secs` (it died, got disconnected or was chased off), the task goes back to the pool.
- **Orientation:** it gets each block's facing, axis, top/bottom half, wall/floor attachment and sign rotation right by looking and clicking the way a player would. When a block comes out wrong, the bot breaks it, tries the next placement rule, and remembers the one that worked.
- **Failures:** a block is retried `build.max_failures` times before the bots give up on it. Every failure is logged with the position and reason, and `buildinfo` sums them up.
- **Materials:** in survival they come from your supply chests, and one trip fetches everything still short (up to `build.restock_per_item` of each). If the chests run dry, the bots say what's missing and wait. Floating blocks get a temporary scaffolding column, which comes down at the end.
- **Saving:** builds are saved to `jobs.txt` until they finish. After a crash, a restart or a `stop`, `resume` (or `build.auto_resume` on startup) carries on where they left off.
- **Final check:** at the end they check the whole build once more and fix anything that changed.

## One bot: the fast path

With a single account in `accounts.txt`, every piece of coordination is skipped, because nobody else can take a task or stand in the way:

- **No coordination:** no task leases, no claimed-block bookkeeping when mining, no spacing checks, no sharing of positions or fight reports.
- **Building order:** the builder takes the plan two layers at a time instead of strictly one. That lets the bot finish everything near it instead of crossing the whole build for each block of the lowest layer.
- **Fewer re-checks:** finished tasks drop off the bot's task list as soon as they're done, so the whole plan is only re-checked every few seconds.
- **No wasted ticks:** placing doesn't wait a tick to re-aim when the bot is already looking the right way, and keeps the block in hand when the next one is the same.

With several bots, the shared paths described above are used.

## Recovery

Each bot remembers the order it's carrying out. After a disconnect it reconnects automatically. After a reconnect, a death or a dimension change, it starts that order again by itself.

## Combat and survival

- **Fighting:** bots fight hostile mobs with crits when they're geared (a sword and 2+ armor pieces), run when they're hurt (`combat.flee_below_health`) or under-geared, and back away from creepers. An idle, geared bot also goes to help another bot fighting within `combat.help_radius`.
- **Gear:** they use a shield against archers, wear their best armor, keep a totem in the off-hand, keep their best tools in the hotbar, and eat when hungry.
- **Movement tricks:** the server owner allows the ones in `cheats.rs`: no fall damage and no sprint hunger.

## Logging

Logs use `tracing`. They go to the console and to `log.file` (`botswarm.log`), filtered by `log.level` (default `info,azalea=warn`). `RUST_LOG=botswarm=debug` overrides the level for one run and shows every navigation result, failed task and chat line sent.

## Code map

| File | What |
|---|---|
| `main.rs` | Startup, logging, event dispatch |
| `config.rs` | `botswarm.toml` |
| `state.rs` | Per-bot and swarm state |
| `commands.rs` | Parsing orders and replying |
| `outbox.rs` | Paced chat, status lines and pushes to the mod |
| `nav.rs` | The navigator: goals, stuck recovery, follow, trips |
| `fly.rs` | Creative flight: 3D route planner and the movement system |
| `gamemode.rs` | Creative detection and conjuring items |
| `pathing.rs`, `pathing/place_moves.rs` | Extra pathfinder moves: big drops, pillar, bridge, swimming |
| `build/` | The builder: scheduler (`mod.rs`), block categories (`classify.rs`), one bot's work loop (`worker.rs`) |
| `place/` | Block placement: rules, comparison, click planning, execution |
| `mine.rs`, `farm.rs`, `supply.rs` | Mining, farming, supply chests |
| `jobs.rs` | Saved builds and resuming orders |
| `combat.rs`, `survival.rs`, `cheats.rs` | Fighting, eating and gear, movement tricks |
| `schematic.rs`, `upload.rs`, `auth.rs` | Litematica files, chat uploads, authorization |

## Protocol

[PROTOCOL.md](PROTOCOL.md) covers everything the mod and the bots say to each other. It all goes over normal `/msg`, so no server plugin or port forwarding is needed.
