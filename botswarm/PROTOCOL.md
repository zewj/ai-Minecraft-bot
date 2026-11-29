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
| `goto player <name>` | any | Go to the named player's current position (they must be within the bot's view distance) |
| `sethome [x y z]` | any | Save the home position (default: where the bot stands). One home shared by every bot, kept in `home.txt`. |
| `home` | any | Go to the saved home |
| `mine <targets> [count]` | any | Mine blocks and collect the drops. `<targets>` is a comma-separated list of block ids (`diamond_ore,deepslate_diamond_ore`) or an alias (`logs`, `ores`, `diamonds`, `iron`, `coal`, `gold`, `redstone`, `lapis`, `emerald`, `copper`, `quartz`, `debris`, `stone`). `count` defaults to unlimited (stops when the inventory is full). |
| `mine here [branch\|strip] [x y z] [north\|south\|east\|west]` | any | Branch mine (main tunnel with side branches left and right) or strip mine (parallel tunnels to the right), starting at x y z (default: the bot's position) and heading the given way (default: where the bot faces). Remembered as `mine here <pattern> x y z <dir>`, so a reconnect resumes it. Mines exposed ores with their veins and places torches it carries. |
| `mine stairs y=<level>` | any | Dig a safe 1-wide staircase down or up to that height, in the direction the bot faces |
| `chop` | any | Same as `mine logs` |
| `farm [radius]` | any | Harvest ripe crops (wheat, carrots, potatoes, beetroots, nether wart) within `radius` blocks (default 16, at most 48) of where the order was given, and replant them. Keeps going until `stop`. |
| `give [player]` | any | Walk to the player (default: the sender) and throw them everything that isn't gear or food |
| `deposit [item] [count]` | any | Put items into the supply chests, nearest first. No item: everything that isn't gear or food. With an item: that item, up to `count` (default all). |
| `withdraw <item> [count]` | any | Take up to `count` (default one stack, at most 2304) of an item from the supply chests |
| `sort` | any | Sort the 27 storage slots: merge partial stacks, then gear, food, blocks, everything else, by name. The hotbar is not touched. |
| `build <file> [x y z] [rot=0\|90\|180\|270] [mirror=none\|lr\|fb]` | any | Build `schematics/<file>.litematic` with its origin at x y z (default: the sender's feet). `rot` is clockwise, and `mirror` applies before rotation, the same as Litematica's placement. Every bot that receives the command helps. |
| `clear x1 y1 z1 x2 y2 z2` | any | Dig out everything in the box |
| `resume` | any | Start the saved builds again. Builds are saved to `jobs.txt` until they finish, so they survive `stop`, crashes and restarts. With `auto_resume` in botswarm.toml, a restart picks them up by itself. |
| `resume clear` | any | Forget every saved build |
| `buildinfo` | any | Progress of each running build: blocks done, still to dig, place and adjust, floating and not-yet-loaded blocks, the current layer, speed in blocks per minute with a rough time left, materials still needed, and failure reasons, including a few blocks it gave up on |
| `creative auto\|on\|off` | any | Creative behaviour: `auto` follows the server's gamemode, `on` and `off` force it. In creative the bots fly, conjure any block, place against air and skip scaffolding, restocking, eating and fleeing. |
| `supply add x y z` / `supply remove x y z` / `supply list` / `supply clear` | any | Chests the builder restocks from, miners drop loot into, and `deposit`/`withdraw` use |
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
@bc st <bot> mode=<idle|follow|goto|mine|build|farm|give|flee> gm=<survival|creative|adventure|spectator> nav=<ok|stuck|flying> hp=<0-20> food=<0-20> pos=<x>,<y>,<z> | <free text: what it is doing / progress>
```

`gm` and `nav` were added in v2. Readers must accept lines without them (from v1 bots) and ignore unknown `key=value` pairs before the ` | `.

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
