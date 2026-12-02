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
| `supply.txt` | Supply chests (`!supply add [name] x y z`) |
| `jobs.txt` | Builds in progress, so they survive restarts (`!resume`) |
| `jobs.scaffold` | Scaffolding the builders put up, so it comes down after a restart |
| `waypoints.txt` | Waypoints (`!wp save`), including home and the last 5 deaths |
| `memory/` | Where the bots have seen ores, chests and other useful blocks, per dimension |
| `schematics/` | `.litematic`, `.schem` and `.schematic` files. Upload them with the mod or copy them in. |
| `placement_rules.txt` | How each kind of block has to be placed to face the right way. The bots learn this while building. |

## Orders

Type `!command` in chat for every bot, or `/msg <bot> command` for one bot. With the mod installed, use its panel instead (press **B**).

| Order | Does |
|---|---|
| `goto x y z`, `goto x z`, `goto y` | Go there whatever it takes: dig, pillar up, bridge across, or fly in creative |
| `goto <block>` | Walk to the nearest block of a kind, seen now or remembered (`goto chest`, `goto crafting_table`, `goto diamonds`) |
| `find <block>`, `memory` | Where the nearest known blocks of a kind are; what the bots remember |
| `axis`, `surface` (`top`), `runaway [n]` (`invert`), `thisway <n>` | Nearest axis or diagonal; out of a cave to open sky; at least n blocks away (default 50); n blocks the way the bot faces |
| `explore [x z]` | Explore unseen chunks outward from x z (default: here) until stopped |
| `elytra x z [y]` | Fly there with an elytra and firework rockets (survival), then walk the rest |
| `pause`, `unpause` | Stop moving but keep the order; carry on (`resume` also unpauses a paused bot) |
| `wp save <name> [x y z] [tag]`, `wp goto <name>`, `wp list [tag]`, `wp delete <name>`, `wp clear <tag>` | Waypoints. Tags: home, death, bed, user. `wp goto death` goes to the last death. |
| `tunnel [height width depth]` | Dig straight ahead the way the bot faces: 1x2 until stopped, or that size |
| `sel pos1 [x y z]`, `sel pos2 [x y z]`, `sel fill\|walls\|shell\|sphere\|hsphere <block>`, `sel cylinder\|hcylinder <block> [x\|y\|z]`, `sel cleararea`, `sel replace <from...> <to>`, `sel copy`, `sel paste [x y z]`, `sel expand\|contract\|shift ...`, `sel list\|undo\|clear` | Baritone's selections. Each fill/replace/paste is a build that saves and resumes. `help sel` lists it all. |
| `set [key] [value]`, `set toggle\|reset <key>`, `set modified`, `set save`, `set load` | Change any botswarm.toml setting while running (saved right away). Baritone names work: `set allowBreak false`, `set legitMine true`. |
| `goto player <name>` | Go to where a player is now (the bot has to see them) |
| `come [x y z]` | Walk to you, or to the coordinates. Only digs if it gets stuck. |
| `sethome [x y z]` / `home` | Save a home (default: where the bot stands), and go back to it |
| `follow [player]` | Follow you or someone else. Several bots keep to a ring around the player instead of piling up. |
| `mine <blocks> [count]` | Mine and collect, e.g. `mine diamonds 20`, `mine iron,coal`, `mine oak_log`. Aliases: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone. Bots sharing an order share the count. When nothing is loaded nearby they go exploring. When the inventory is full they empty it into supply chests. |
| `chop` | `mine logs` |
| `mine here [branch\|strip] [x y z] [north\|south\|east\|west]` | Dig a branch mine (a 1x2 main tunnel with side branches every `mining.branch_spacing` blocks) or a strip mine (`mining.strip_count` parallel tunnels), at the bot's height, heading the way it faces. It takes ores in the walls with their whole vein, lights the tunnels with torches it carries (every `mining.torch_every` blocks), plugs lava and water, and empties into supply chests when full. Sending it again picks up where it stopped. |
| `mine stairs y=<level>` | Dig a 1-wide staircase with 3 blocks of headroom down (or up) to that height. It never digs out the block it stands on, re-digs gravel that falls in, and plugs or turns away from lava, water and deep drops. |
| `farm [radius]` | Harvest and replant ripe crops around you, until `stop` |
| `guard [radius] [x y z]` | Stay within `radius` (default `combat.guard_radius`, 2 to 32) of the spot (default: you) and fight hostile mobs that come in, picking up their drops, until the next order |
| `build <file> [x y z] [rot=90] [mirror=lr\|fb]` | Build a schematic with its origin there (default: your feet). Every bot that gets the order works on the same build. |
| `clear x1 y1 z1 x2 y2 z2` | Dig out a box |
| `resume` / `resume clear` | Restart the saved builds, or forget them |
| `buildinfo` | Build progress, materials still needed, and why blocks failed |
| `craft <item> [count]` | Craft tools, planks, sticks, torches, chests, furnaces, armor, slabs, stairs and more. Makes planks and sticks on the way, fetches missing ingredients from the supply chests, and uses a crafting table nearby (or puts one down). |
| `smelt [item] [count]` | Smelt an item (all of it without a count) in a furnace nearby, or a smoker or blast furnace when it fits, putting down or crafting a furnace if needed. Bare `smelt` cooks the ores, raw metal, raw food, sand and clay it carries. Coal burns first; a few logs are kept back. |
| `build preview <file> [rot=90] [mirror=lr\|fb]` | Size, materials, scaffolding needs and rough build times of a schematic, without building it |
| `creative auto\|on\|off` | Creative behaviour: follow the server's gamemode, or force it on or off |
| `supply add [name] x y z` / `remove x y z\|name` / `list` / `clear` | Chests the builders take materials from and the miners drop loot into. A name lets `deposit`/`withdraw` pick that chest. |
| `give [player]` | Bring over everything that isn't gear or food |
| `deposit [item] [count] [in <chest>]` | Put items into the supply chests: everything that isn't gear or food, or just that item (up to `count`) |
| `deposit all [except gear,food,tools,blocks] [in <chest>]` | Put everything in, or everything but the kinds named. Gear is tools, weapons, armor, shields, totems and torches. |
| `withdraw <item> [count\|all] [from <chest>]`, `withdraw all [from <chest>]` | Take an item from the supply chests (default: one stack), or as much as fits |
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

## Pathfinding (ported from Baritone)

- **Moves:** wooden doors and fence gates are opened and walked through, ladders and vines are climbed both ways, gaps up to 3 blocks are jumped (`pathing.allow_parkour`), optionally placing a landing block mid-jump (`allow_parkour_place`), diagonal steps up and down when allowed. With `pathing.no_fall_damage` off, long drops are landed in a water bucket that's picked back up.
- **Safety:** paths never break blocks on `pathing.avoid_breaking` (chests, furnaces, beds, doors, signs, hoppers, spawners and more) or walk into `pathing.avoid` blocks. They keep away from hostile mobs and spawners (`avoid_mobs`).
- **Steadier routes:** re-planning favours the previous path, and the next stretch is planned before the current one runs out.
- **Settings:** every Baritone pathing setting has a `[pathing]` key (`allow_break`, `allow_sprint`, `jump_penalty`, `block_break_additional_penalty`, `max_fall_height_bucket` and so on).
- **Elytra:** in survival, with an elytra and firework rockets, trips longer than `elytra.min_distance` (200 blocks) are flown, cruising above the terrain and landing on a flat spot near the target. It lands early when the elytra is nearly broken or rockets run low. Settings are in `[elytra]`.
- **Memory:** the bots remember where they saw ores, chests, beds, portals and other useful blocks (`[memory]`), so `mine` heads for remembered blocks and, when it knows of none, explores outward chunk by chunk like Baritone. `mining.legit_mine` only mines exposed ores; `mining.min_y`/`max_y` limit the height.
- **Farming:** also melons, pumpkins, sugar cane, bamboo, cactus and cocoa; empty farmland gets planted and bone meal is used.
- **Builder settings** (Baritone's names, in `[build]`): `build_in_layers`, `layer_order`, `layer_height`, `build_ignore_blocks`, `build_ignore_existing`, `build_substitutes`, `ok_if_air`, `build_ignore_direction`, `map_art_mode`, `build_repeat`, `build_repeat_count`.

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
- **Complex blocks:** blocks go in after what they rest on or hang from. Observers wait for the block they watch, redstone near a piston waits for the piston, and the second chest of a double chest waits for the first. Doors get the planned hinge, and the upper half of doors and tall plants and the head of a bed count as done once the first half is right. Properties the game works out from neighbours (connections, stair shape, power, waterlogging) aren't compared.
- **Liquids and falling blocks:** sand and gravel the plan leaves floating are skipped (listed in `buildinfo`). Digging next to water or lava doesn't let it flood the build: the bot plugs it or puts the planned block straight back. Planned water and lava are poured last if the bot has buckets.
- **Full inventory:** a survival builder drops whatever the rest of the build doesn't need into the supply chests.
- **Preview:** `build preview <file>` estimates a build's materials and time with `build.preview_creative_per_min` and `build.preview_survival_per_min`.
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
- **Kiting** (`combat.kite`): idle and guarding bots fight on the move. They zigzag in on archers, blazes and evokers, hit a creeper and back off before it blows, and step back from vindicators, ravagers and brutes while the sword recharges. They check the ground first, so they never back into lava, fire or a drop.
- **Potions** (`survival.use_potions`): healing and regeneration (or a golden apple) at `survival.potion_health` or below, fire resistance when burning, strength in a fight, speed when fleeing. Splash potions are thrown at their own feet. Potions are never deposited or given away.
- **Gear:** they use a shield against archers, wear their best armor, keep a totem in the off-hand and keep their best tools in the hotbar. With `survival.repair_armor`, an idle bot repairs worn armor at an anvil nearby (if it has the material and the levels), or combines two damaged pieces.
- **Tools:** each block is mined with the fastest tool in the whole inventory (`survival.auto_tool`). When the last pickaxe breaks, the bot crafts the best one its inventory and supply chests allow (`crafting.auto_tools`); `chop` crafts an axe first. `survival.save_tools` spares tools with 5 uses left instead, for repairing.
- **Food** (`survival.smart_food`): the food that fits the hunger best, the most filling one when hurt, and rotten flesh or spider eyes only when starving.
- **Full inventory:** miners and builders empty what they don't need into the supply chests and carry on.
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
| `inventory.rs` | Inventory sorting and item names |
| `pathing/` | Baritone-style moves: doors, ladders, falls and bucket landings, parkour place, settings and mob avoidance (`search.rs`), planning ahead |
| `memory/` | Remembered blocks and chunks, exploring, `goto <block>` and `find` |
| `elytra.rs`, `selection.rs` | Elytra flight; `sel` selections |
| `settings.rs`, `waypoints.rs` | `set` at runtime with Baritone names; waypoints and home |
| `combat.rs`, `survival.rs`, `guard.rs`, `cheats.rs` | Fighting and kiting, eating, potions, tools and armor repair, guarding, movement tricks |
| `craft/` | Recipes (`recipes.rs`), crafting and tool replacement (`mod.rs`), smelting (`smelt.rs`) |
| `schematic.rs`, `schematic/`, `upload.rs`, `auth.rs` | Litematica, Sponge and MCEdit schematics, chat uploads, authorization |

## Protocol

[PROTOCOL.md](PROTOCOL.md) covers everything the mod and the bots say to each other. It all goes over normal `/msg`, so no server plugin or port forwarding is needed.
