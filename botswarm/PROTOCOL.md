# botswarm control protocol

Everything travels through normal Minecraft chat, so it works on any server with no plugin and no port forwarding.

- `!<command>` in public chat goes to **every** bot.
- `/msg <bot> <command>` goes to **one** bot. A leading `!` is optional in whispers.
- Only the **owner** (the name passed on the command line) and players the owner has **authorized** are obeyed. Everyone else is ignored.
- Messages are limited to 256 characters (vanilla's limit for chat and for `/msg` text).
- Vanilla kicks a player who sends more than about one message per second for a sustained period (it allows a burst of about 9). Senders must pace themselves: the mod sends at most one message per 1050 ms.

## Commands

| Command | Who | Effect |
|---|---|---|
| `help` | any | List the commands |
| `status` | any | One status line from each bot |
| `stop` | any | Cancel the current job |
| `come [x y z]` | any | Walk to the sender, or to the given coordinates |
| `follow [player]` | any | Follow the sender, or the named player |
| `goto x y z` / `goto x z` / `goto y` | any | Baritone-style goto: digs, pillars and bridges if it has to |
| `goto <block>` / `find <block>` / `memory` | any | Go to the nearest known block of a kind (ids or mine aliases); list the nearest known ones (`Nearest <name>: x y z (Nm), ...`); summary of what's remembered |
| `axis` / `surface` (`top`) / `runaway [n]` (`invert`) / `thisway <n>` / `explore [x z]` | any | Nearest axis or diagonal; open sky; at least n blocks away (default 50); n blocks forward; explore unseen chunks until stopped. Replies as for `goto`. |
| `elytra x z [y]` | any | Fly there with an elytra and rockets (survival only), then walk |
| `pause` / `unpause` | any | Hold the current order without moving / carry on. `resume` also unpauses a paused bot. |
| `wp save <name> [x y z] [home\|death\|bed\|user]` / `wp goto <name\|tag>` / `wp list [tag]` / `wp delete <name>` / `wp clear <tag>` | any | Waypoints, stored per dimension in `waypoints.txt` |
| `tunnel [h w d]` | any | Dig straight ahead (default 1x2 until stopped; height 2-6, width 1-32) |
| `sel ...` | any | Baritone selections: `sel pos1/pos2 [x y z]`, `sel list/undo/clear`, `sel expand/contract/shift [all\|newest\|oldest] <dir> <n>`, `sel fill/walls/shell/sphere/hsphere <block>`, `sel cylinder/hcylinder <block> [x\|y\|z]`, `sel cleararea`, `sel replace <from...> <to>`, `sel copy [x y z]`, `sel paste [x y z]`. Builds save as `sel <op> ... @ x1 y1 z1 x2 y2 z2 ...` |
| `set [key] [value]` / `set toggle <key>` / `set reset <key\|all>` / `set modified` / `set save` / `set load` | any | Read or change botswarm.toml settings at runtime (dotted keys, bare keys or Baritone names) |
| `goto player <name>` | any | Go to the named player's current position (they must be within the bot's view distance) |
| `sethome [x y z]` | any | Save the home position (default: where the bot stands): the waypoint named `home` in `waypoints.txt`, shared by every bot |
| `home` | any | Go to the saved home |
| `mine <targets> [count]` | any | Mine blocks and collect the drops. `<targets>` is a comma-separated list of block ids (`diamond_ore,deepslate_diamond_ore`) or an alias (`logs`, `ores`, `diamonds`, `iron`, `coal`, `gold`, `redstone`, `lapis`, `emerald`, `copper`, `quartz`, `debris`, `stone`). `count` defaults to unlimited (stops when the inventory is full). |
| `mine here [branch\|strip] [x y z] [north\|south\|east\|west]` | any | Branch mine (main tunnel with side branches left and right) or strip mine (parallel tunnels to the right), starting at x y z (default: the bot's position) and heading the given way (default: where the bot faces). Remembered as `mine here <pattern> x y z <dir>`, so a reconnect resumes it. Mines exposed ores with their veins and places torches it carries. |
| `mine stairs y=<level>` | any | Dig a safe 1-wide staircase down or up to that height, in the direction the bot faces |
| `chop` | any | Same as `mine logs` |
| `farm [radius]` | any | Harvest ripe crops (wheat, carrots, potatoes, beetroots, nether wart) within `radius` blocks (default 16, at most 48) of where the order was given, and replant them. Keeps going until `stop`. |
| `guard [radius] [x y z]` | any | Stay within `radius` (default 12, 2 to 32) of x y z (default: the sender, else the bot) and fight hostile mobs that enter the area, picking up their drops, until another order. Remembered as `guard r x y z` for reconnects. |
| `give [player]` | any | Walk to the player (default: the sender) and throw them everything that isn't gear or food |
| `deposit [item] [count] [in <chest>]` | any | Put items into the supply chests, nearest first, or into the named chest. No item: everything that isn't gear or food. With an item: that item, up to `count` (default all). |
| `deposit all [except <kinds>] [in <chest>]` | any | Everything in the inventory, or everything except the comma-separated kinds `gear` (tools, weapons, armor, shield, totem, torches), `food`, `tools`, `blocks`, e.g. `deposit all except gear,food` |
| `withdraw <item> [count\|all] [from <chest>]` | any | Take up to `count` (default one stack, at most 2304; `all`: as much as fits) of an item from the supply chests |
| `withdraw all [from <chest>]` | any | Take everything from the supply chests (or the named one) until the inventory is full |
| `sort` | any | Sort the 27 storage slots: merge partial stacks, then gear, food, blocks, everything else, by name. The hotbar is not touched. |
| `craft <item> [count]` | any | Craft `count` (default 1, rounded up to whole crafts) of an item from the built-in recipe table: planks, sticks, crafting table, furnace, smoker, blast furnace, chest, torch, ladder, bowl, wooden to diamond tools and swords, shield, bucket, shears, flint and steel, iron armor and bars, bread, stone bricks, stone slabs and stairs, glass panes, lantern. Intermediates are crafted on the way; missing ingredients come from the supply chests. |
| `smelt [item] [count]` | any | Smelt `count` of an item (default all; a stack from the supply chests if the bot has none). Bare `smelt` cooks the ores, raw metal, raw food, sand, clay and wet sponges in the inventory, not building blocks. |
| `build <file> [x y z] [rot=0\|90\|180\|270] [mirror=none\|lr\|fb]` | any | Build `schematics/<file>.litematic` with its origin at x y z (default: the sender's feet). `rot` is clockwise, and `mirror` applies before rotation, the same as Litematica's placement. Every bot that receives the command helps. |
| `clear x1 y1 z1 x2 y2 z2` | any | Dig out everything in the box |
| `resume` | any | Start the saved builds again. Builds are saved to `jobs.txt` until they finish, so they survive `stop`, crashes and restarts. With `auto_resume` in botswarm.toml, a restart picks them up by itself. |
| `resume clear` | any | Forget every saved build |
| `buildinfo` | any | Progress of each running build: blocks done, still to dig, place, adjust and pour, blocks waiting on others, floating and not-yet-loaded blocks, the current layer, speed in blocks per minute with a rough time left, materials still needed, skipped blocks, and failure reasons, including a few blocks it gave up on |
| `build preview <file> [rot=..] [mirror=..]` | any | The leader reports the schematic's size, block count, materials (in stacks and shulker boxes), unknown blocks, what survival would need (scaffolding spots, falling blocks, liquids) and a rough one-bot build time for creative and survival. Starts nothing. |
| `creative auto\|on\|off` | any | Creative behaviour: `auto` follows the server's gamemode, `on` and `off` force it. In creative the bots fly, conjure any block, place against air and skip scaffolding, restocking, eating and fleeing. |
| `supply add [name] x y z` / `supply remove x y z\|name` / `supply list` / `supply clear` | any | Chests the builder restocks from, miners drop loot into, and `deposit`/`withdraw` use. Names are letters, digits, `-` and `_` (not a number), up to 24 characters; adding a name already in use moves it to the new chest. |
| `materials <file>` | any | Material list of a schematic |
| `schematics` | any | List the schematic files the bots have |
| `bots` | any | The leader replies with the bot names and the sender's role |
| `auth <player>` / `unauth <player>` / `authlist` | **owner** | Manage who may control the bots |

## Mod protocol (`@bc`)

A command that starts with `@bc ` (always sent by whisper) gets machine-readable replies, also by whisper, which also start with `@bc `. The mod hides these from the chat window. The command grammar is the same as the table above, for example `/msg Bot1 @bc goto 100 64 -20`.

### Bot → mod replies

All replies are whispered to the sender.

```
@bc bots role=<owner|user> names=<bot1>,<bot2>,...
@bc st <bot> mode=<idle|follow|goto|mine|build|farm|give|items|guard|flee> gm=<survival|creative|adventure|spectator> beh=<creative|survival> nav=<ok|stuck|flying> hp=<0-20> food=<0-20> pos=<x>,<y>,<z> [bpm=<n>] [eta=<seconds>] | <free text: what it is doing / progress>
```

- `beh` is the behaviour the bot is using. It differs from `gm` when `creative on|off` forces it.
- `bpm` (blocks per minute) and `eta` (seconds left, rounded down) are only present while the job can measure them: builds, and mining with a count, tunnels and stairs.

`gm` and `nav` were added in v2, `beh`, `bpm` and `eta` in v3. Readers must accept lines without them and ignore unknown `key=value` pairs before the ` | `.

```
@bc msg <free text>                      general reply or error, show it in the log
@bc schem <file1>,<file2>,...            reply to `schematics` (no .litematic suffix)
@bc auth <player1>,<player2>,...         reply to `authlist`
@bc up ok <id>                           upload finished and saved (or the same file already existed)
@bc up need <id> <i>,<j>,...             chunk indices still missing after `ue`, re-send them and then `ue` again (at most 30 indices per message; ask again for more)
@bc up err <id> <reason>                 upload failed, give up
```

When an authorized player joins the server (appears in the tab list), the leader bot whispers them `@bc bots ...` without being asked.

### Uploading a .litematic (mod → bot)

```
@bc ub <id> <name> <size> <chunks> <crc32> <enc>      begin
@bc uc <id> <index> <data>                            chunk, index 0..chunks-1
@bc ue <id>                                           end: the bot answers up ok / up need / up err
```

- `id`: 1-8 characters `[a-z0-9]`, chosen by the sender and unique per upload.
- `name`: the file name without `.litematic`, made only of `[A-Za-z0-9_.-]` and at most 48 characters.
- `size`: the total byte count. `crc32`: 8 lowercase hex digits (IEEE CRC-32, the same as `java.util.zip.CRC32`) of the whole file.
- `enc`: `c14` or `b64`. The maximum file size is 4 MiB.
- Bytes per chunk: **392** for `c14`, **168** for `b64`. Every chunk except the last is full, so `chunks = ceil(size / bytesPerChunk)`.
- `b64`: standard base64 with `=` padding.
- `c14`: the chunk's bytes are read as one bit stream, most significant bit first. Each group of 14 bits becomes the character `U+4E00 + value` (CJK ideographs, which vanilla chat allows). The last group is padded with zero bits. A 392-byte chunk is 224 characters. The decoder gets `floor(chars × 14 / 8)` bytes and keeps only the chunk's real length (392, or whatever remains for the last chunk).
- If a file with the same name and the same CRC already exists, `ub` is answered with `up ok <id>` straight away, so the mod can skip sending chunks.
- After 120 s without a chunk, the bot drops an unfinished upload.
