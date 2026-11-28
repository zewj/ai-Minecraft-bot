# Bot Control

A Fabric client mod for Minecraft 26.3 that controls [botswarm](../botswarm) bots. It talks to the bots through normal chat (see `../botswarm/PROTOCOL.md`), so it works on any server without a plugin. Bot traffic never shows up in the chat window. The mod's panel, overlay and notifications show it instead.

## Install

1. Install Fabric Loader 0.20.1 or newer and Fabric API for Minecraft 26.3.
2. Build with `gradlew.bat build` (or `gradlew.bat build --offline`) and copy `build/libs/botcontrol-1.0.0.jar` into `.minecraft/mods`.
3. Optional: install Litematica to build its placements directly.

Only the bots' owner, and players the owner has authorized, can give orders.

## Use

- **B** opens the control panel. The pause menu also has a **Bots** button in its top left corner.
- **H** turns the bot overlay (top left corner) on or off. Each row shows a bot's status dot, name, mode, health and job progress. A **C** badge marks a bot in creative mode.

The panel has these pages:

- **Bots**: one card per bot with health, food, position, mode and job progress. **All bots** sends orders to every bot. Click cards to pick single bots instead. **Find bots** asks the leader for the bot names, **Refresh** asks for fresh status, and **Stop** cancels the current job.
  - The dot is green when the bot is idle and fine, amber while it works, and red when it is hurt, fleeing or in trouble.
  - A **CREATIVE** tag after the name means the bot is in creative mode.
  - A bot that can't find a way on shows **stuck** in red in place of its mode. A flying bot shows **flying** after its mode.
  - During a job, a bar shows its progress, and the count (`12/400` or `30%`) appears at the right of the position line when it fits.
- **Orders**: a button for every command: follow, come, give, status, stop, help, follow or give to a named player, go to coordinates, mine, chop, farm, clear an area, and supply chests. Coordinate rows have X, Y and Z fields and a **Use my position** button. For Go to, fill X Y Z, only X and Z, or only Y. **Farm** farms the crops within the radius in the field next to it (16 blocks unless you change it). **Add chest** uses the chest you are looking at, or your own position.
  - **Mode** sets creative mode for the bots: **Auto** uses creative abilities only when the server has the bot in creative mode, **On** always uses them, and **Off** never does. The highlighted choice is the last one you sent.
- **Build**: lists the `.litematic` files in `.minecraft/schematics`, including subfolders. **Upload** sends the selected file to the bots. **Build** uploads it if needed, then builds at the origin (leave the fields blank to build at your feet) with the chosen rotation and mirror. **Litematica** builds Litematica's selected placement with its origin, rotation and mirror. **Materials** asks for the material list, and **Bot files** lists the schematics the bots already have. **Resume** carries on with the builds the bots saved when they stopped, and **Build info** puts each bot's build progress and the reasons blocks failed in the Log. If a server's chat filter breaks uploads, switch the encoding from `c14` to `b64`.
- **Access** (owner only): authorize or remove players.
- **Log**: bot replies, errors and the orders you sent, with timestamps. When a bot repeats the same line, the Log shows it once with a count, such as `x3`.

The mod sends at most one message every 1.05 s, so the server's spam filter never kicks you. Long uploads take a while: a 100 KB file is about 260 messages, about 4.5 minutes with `c14`. Orders you give during an upload go out first.

The bot names for each server are saved in `config/botcontrol.json`. When you join, the leader bot also tells the mod the names on its own.
