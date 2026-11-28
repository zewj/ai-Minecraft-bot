# botswarm

Headless Minecraft 26.3 bots on real Microsoft accounts. They follow orders from chat or from the **botcontrol** Fabric mod. Think Baritone, but for a whole team of bots: they path anywhere (digging, pillaring and bridging when they have to), mine anything, and build Litematica schematics together.

## Running

```
cargo run --release -- <server-address> <your-player-name>
```

- `accounts.txt`: one Microsoft account email per line, one bot per account. The first run prints a microsoft.com sign-in link for each account. After that the logins are cached.
- `<your-player-name>` is the **owner**. The owner can always command the bots and decides who else may.

Files the bots keep next to the executable's working directory:

| File | What |
|---|---|
| `authorized.txt` | Players the owner authorized (`!auth name`) |
| `supply.txt` | Supply chests (`!supply add x y z`) |
| `schematics/` | `.litematic` files. Upload them with the mod or copy them in. |
| `placement_rules.txt` | How each kind of block has to be placed to face the right way. The bots learn this while building. |

## Orders

Type `!command` in chat for every bot, or `/msg <bot> command` for one bot. With the mod installed, use its panel instead (press **B**).

| Order | Does |
|---|---|
| `goto x y z`, `goto x z`, `goto y` | Go there whatever it takes: dig, pillar up, bridge across |
| `come [x y z]` | Walk to you, or to the coordinates. Only digs if it gets stuck. |
| `follow [player]` | Follow you or someone else |
| `mine <blocks> [count]` | Mine and collect, e.g. `mine diamonds 20`, `mine iron,coal`, `mine oak_log`. Aliases: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone. Bots sharing an order share the count. When nothing is loaded nearby they go exploring. When the inventory is full they empty it into supply chests. |
| `chop` | `mine logs` |
| `build <file> [x y z] [rot=90] [mirror=lr\|fb]` | Build a schematic with its origin there (default: your feet). Every bot that gets the order works on the same build. |
| `clear x1 y1 z1 x2 y2 z2` | Dig out a box |
| `supply add x y z` / `remove` / `list` / `clear` | Chests the builders take materials from and the miners drop loot into |
| `give [player]` | Bring over everything that isn't gear or food |
| `materials <file>` | A schematic's material list (the full list is saved to `schematics/<file>.materials.txt`) |
| `schematics` | List the schematic files |
| `status`, `stop`, `help`, `bots` | |
| `auth <player>`, `unauth <player>`, `authlist` | Owner only: who may command the bots |

## How the builder works

- It digs out blocks that don't belong (top down), then places blocks bottom up. Torches, buttons and other blocks that hang on something go after the block they hang on.
- It gets each block's facing, axis, top/bottom half, wall/floor attachment and sign rotation right by looking and clicking the way a player would. When a block comes out wrong, the bot breaks it, tries the next placement rule, and remembers the one that worked.
- Blocks with nothing to place against get a temporary scaffolding column of dirt or cobblestone, which comes down at the end.
- Materials come from your supply chests. If they run out, the bots tell you what's missing and wait.
- At the end they check the whole build once more and fix anything that changed.

## Combat and survival

Bots fight hostile mobs with crits when they're geared (a sword and 2+ armor pieces), run when they're hurt or under-geared, and back away from creepers. They use a shield against archers, wear their best armor, keep a totem in the off-hand, keep their best tools in the hotbar, and eat when hungry. The server owner allows the movement tricks in `cheats.rs`: no fall damage and no sprint hunger.

## Protocol

[PROTOCOL.md](PROTOCOL.md) covers everything the mod and the bots say to each other. It all goes over normal `/msg`, so no server plugin or port forwarding is needed.
