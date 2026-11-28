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
| `mine <targets> [count]` | any | Mine blocks and collect the drops. `<targets>` is a comma-separated list of block ids (`diamond_ore,deepslate_diamond_ore`) or an alias (`logs`, `ores`, `diamonds`, `iron`, `coal`, `gold`, `redstone`, `lapis`, `emerald`, `copper`, `quartz`, `debris`, `stone`). `count` defaults to unlimited (stops when the inventory is full). |
| `chop` | any | Same as `mine logs` |
| `give [player]` | any | Walk to the player (default: the sender) and throw them everything that isn't gear or food |
| `build <file> [x y z] [rot=0\|90\|180\|270] [mirror=none\|lr\|fb]` | any | Build `schematics/<file>.litematic` with its origin at x y z (default: the sender's feet). `rot` is clockwise, and `mirror` applies before rotation, the same as Litematica's placement. Every bot that receives the command helps. |
| `clear x1 y1 z1 x2 y2 z2` | any | Dig out everything in the box |
| `supply add x y z` / `supply remove x y z` / `supply list` / `supply clear` | any | Chests the builder restocks from |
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
@bc st <bot> mode=<idle|follow|goto|mine|build|clear|give|flee> hp=<0-20> food=<0-20> pos=<x>,<y>,<z> | <free text: what it is doing / progress>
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
