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
| `jobs.scaffold` | Scaffolding the builders put up, so it comes down after a restart |
| `home.txt` | The home set with `!sethome` |
| `schematics/` | `.litematic` files. Upload them with the mod or copy them in. |
| `placement_rules.txt` | How each kind of block has to be placed to face the right way. The bots learn this while building. |

## Orders

Type `!command` in chat for every bot, or `/msg <bot> command` for one bot. With the mod installed, use its panel instead (press **B**).

| Order | Does |
|---|---|
| `goto x y z`, `goto x z`, `goto y` | Go there whatever it takes: dig, pillar up, bridge across, or fly in creative |
| `goto player <name>` | Go to where a player is now (the bot has to see them) |
| `come [x y z]` | Walk to you, or to the coordinates. Only digs if it gets stuck. |
| `sethome [x y z]` / `home` | Save a home (default: where the bot stands), and go back to it |
| `follow [player]` | Follow you or someone else. Several bots keep to a ring around the player instead of piling up. |
| `mine <blocks> [count]` | Mine and collect, e.g. `mine diamonds 20`, `mine iron,coal`, `mine oak_log`. Aliases: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone. Bots sharing an order share the count. When nothing is loaded nearby they go exploring. When the inventory is full they empty it into supply chests. |
| `chop` | `mine logs` |
| `mine here [branch\|strip] [x y z] [north\|south\|east\|west]` | Dig a branch mine (a 1x2 main tunnel with side branches every `mining.branch_spacing` blocks) or a strip mine (`mining.strip_count` parallel tunnels), at the bot's height, heading the way it faces. It takes ores in the walls with their whole vein, lights the tunnels with torches it carries (every `mining.torch_every` blocks), plugs lava and water, and empties into supply chests when full. Sending it again picks up where it stopped. |
| `mine stairs y=<level>` | Dig a 1-wide staircase with 3 blocks of headroom down (or up) to that height. It never digs out the block it stands on, re-digs gravel that falls in, and plugs or turns away from lava, water and deep drops. |
| `farm [radius]` | Harvest and replant ripe crops around you, until `stop` |
| `build <file> [x y z] [rot=90] [mirror=lr\|fb]` | Build a schematic with its origin there (default: your feet). Every bot that gets the order works on the same build. |
| `clear x1 y1 z1 x2 y2 z2` | Dig out a box |
| `resume` / `resume clear` | Restart the saved builds, or forget them |
| `buildinfo` | Build progress, materials still needed, and why blocks failed |
| `creative auto\|on\|off` | Creative behaviour: follow the server's gamemode, or force it on or off |
| `supply add x y z` / `remove` / `list` / `clear` | Chests the builders take materials from and the miners drop loot into |
| `give [player]` | Bring over everything that isn't gear or food |
| `deposit [item] [count]` | Put items into the supply chests: everything that isn't gear or food, or just that item (up to `count`) |
| `withdraw <item> [count]` | Take an item from the supply chests (default: one stack) |
| `sort` | Tidy the inventory: merge stacks, then gear, food, blocks and the rest, in order. The hotbar stays as it is. |
| `materials <file>` | A schematic's material list (the full list is saved to `schematics/<file>.materials.txt`) |
| `schematics` | List the schematic files |
| `status`, `stop`, `help`, `bots` | |
| `auth <player>`, `unauth <player>`, `authlist` | Owner only: who may command the bots |

## Creative mode

With `creative.mode = "auto"` (the default), the bots use creative behaviour whenever the server puts them in creative. `"on"` and `"off"` force it, and so does the `creative` command at runtime. In creative:

- **Flying:** they fly instead of walking (`creative.fly`), along a 3D route planned through open air, and place blocks from the air without landing. Long trips are flown in legs at a safe height above the terrain; at the edge of the loaded chunks they wait for more to arrive. They stay inside the world border and the build height, and below `creative.max_flight_altitude` if you set it (a target above it is still reached). `creative.fly_speed` is a multiplier on the base speed of 0.9 blocks per tick, capped at 1 block per tick.
- **When flight fails:** they come down to the ground under them first, then walk. If the server keeps correcting a bot's flight (an anti-cheat), it slows down; after three corrections on one trip it walks for a minute.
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

When a target is in an unloaded chunk, the bot goes as far as it can and waits for the chunks instead of counting itself stuck. Every five minutes the log gets a navigation summary: trips, how they ended, average search times and server movement corrections.

## How the builder works

- **Order of work:** it digs out blocks that don't belong (top down), then places blocks bottom up. Torches, buttons and other blocks that hang on something go after the block they hang on.
- **Scheduling:** the plan is scanned about once a second into a shared task list. Each bot takes the best task near it and *leases* it. If the bot doesn't finish in `build.claim_lease_secs` (it died, got disconnected or was chased off), the task goes back to the pool.
- **Orientation:** it gets each block's facing, axis, top/bottom half, wall/floor attachment and sign rotation right by looking and clicking the way a player would. When a block comes out wrong, the bot breaks it, tries the next placement rule, and remembers the one that worked.
- **Failures:** a block is retried `build.max_failures` times before the bots give up on it. Every failure is logged with the position and reason, and `buildinfo` sums them up.
- **Materials:** in survival they come from your supply chests, and one trip fetches everything still short (up to `build.restock_per_item` of each). If the chests run dry, the bots say what's missing and wait. Floating blocks get a temporary scaffolding column, which comes down at the end.
- **Saving:** builds are saved to `jobs.txt` until they finish, and scaffolding to `jobs.scaffold`. After a crash, a restart or a `stop`, `resume` (or `build.auto_resume` on startup) carries on from the lowest unfinished layer. Blocks left in the wrong state are dug out and placed again, and scaffolding put up before the restart still comes down at the end.
- **Speed:** once a bot is in place, it places every block in reach of that spot before moving on, up to `build.max_places_per_tick` per tick (each aimed separately; set it to 1 for strict anti-cheats). It skips walking or flying when the next block is already in reach, and picks spots with a lot of work around them.
- **Progress:** `buildinfo` shows done/total, the current layer, the speed in blocks per minute and a rough time left; `status` shows the time left too. The log gets a speed line about once a minute.
- **Lag:** the wait for the server to confirm a block adapts to how fast the server answers, and a late answer doesn't count as a failure. Parts of the build in unloaded chunks are approached and waited for.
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
| `build/` | The builder: scheduler (`mod.rs`), block categories (`classify.rs`), one bot's work loop (`worker.rs`), speed and time estimates (`progress.rs`) |
| `place/` | Block placement: rules, comparison, click planning, execution |
| `mine/` | Mining: finding blocks and veins (`mod.rs`), tunnel and staircase layouts (`pattern.rs`), branch, strip and stair jobs (`tunnel.rs`) |
| `farm.rs`, `supply.rs` | Farming, supply chests and `deposit`/`withdraw` |
| `jobs.rs` | Saved builds and resuming orders |
| `inventory.rs`, `home.rs` | Inventory sorting and item names, the saved home |
| `combat.rs`, `survival.rs`, `cheats.rs` | Fighting, eating and gear, movement tricks |
| `schematic.rs`, `upload.rs`, `auth.rs` | Litematica files, chat uploads, authorization |

## Protocol

[PROTOCOL.md](PROTOCOL.md) covers everything the mod and the bots say to each other. It all goes over normal `/msg`, so no server plugin or port forwarding is needed.
