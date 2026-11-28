# ai-Minecraft-bot

A team of Minecraft 26.3 bots you command like Baritone, plus a Fabric mod to control them from inside the game.

- **[botswarm/](botswarm/)**: the bots, written in Rust on [azalea](https://github.com/azalea-rs/azalea). They go anywhere (digging, pillaring and bridging in survival, flying in creative), recover by themselves when stuck, mine and farm on request, build Litematica schematics together (resumable, with in-game progress and failure reports), fight or flee mobs and back each other up, and look after their own gear and food. Settings live in `botswarm.toml`. See its [README](botswarm/README.md).
- **[botcontrol/](botcontrol/)**: a client-side Fabric mod with a custom panel (press **B**), a status overlay and notifications. You can give orders, enter coordinates, upload `.litematic` files straight to the bots, build your selected Litematica placement, and manage who may command the bots. See its [README](botcontrol/README.md).

The bots answer only to their owner and the players the owner authorizes. The mod and the bots talk over ordinary `/msg`, so it works on any server without a plugin. See [PROTOCOL.md](botswarm/PROTOCOL.md).

## Quick start

1. Put the bot accounts' Microsoft emails in `botswarm/accounts.txt`, one per line.
2. `cd botswarm && cargo run --release -- <server> <your-name>`
3. Build the mod with `cd botcontrol && ./gradlew build` (on Windows, `gradlew.bat build`), and put `build/libs/botcontrol-1.0.0.jar` in your mods folder together with Fabric API.
4. Join the server and press **B**.
