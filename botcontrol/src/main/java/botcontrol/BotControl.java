package botcontrol;

import com.mojang.blaze3d.platform.InputConstants;
import net.fabricmc.api.ClientModInitializer;
import net.fabricmc.fabric.api.client.event.lifecycle.v1.ClientTickEvents;
import net.fabricmc.fabric.api.client.keymapping.v1.KeyMappingHelper;
import net.fabricmc.fabric.api.client.message.v1.ClientReceiveMessageEvents;
import net.fabricmc.fabric.api.client.message.v1.ClientSendMessageEvents;
import net.fabricmc.fabric.api.client.networking.v1.ClientPlayConnectionEvents;
import net.fabricmc.fabric.api.client.rendering.v1.hud.HudElementRegistry;
import net.fabricmc.fabric.api.client.screen.v1.ScreenEvents;
import net.fabricmc.fabric.api.client.screen.v1.Screens;
import net.minecraft.client.KeyMapping;
import net.minecraft.client.gui.screens.PauseScreen;
import net.minecraft.resources.Identifier;

public class BotControl implements ClientModInitializer {
	private static final KeyMapping OPEN = KeyMappingHelper.registerKeyMapping(new KeyMapping(
		"key.botcontrol.open", InputConstants.Type.KEYBOARD, InputConstants.KEY_B, KeyMapping.Category.MULTIPLAYER));
	private static final KeyMapping HUD = KeyMappingHelper.registerKeyMapping(new KeyMapping(
		"key.botcontrol.hud", InputConstants.Type.KEYBOARD, InputConstants.KEY_H, KeyMapping.Category.MULTIPLAYER));

	@Override
	public void onInitializeClient() {
		Swarm.init();

		ClientTickEvents.END_CLIENT_TICK.register(mc -> {
			while (OPEN.consumeClick()) {
				if (mc.player != null && mc.gui.screen() == null) mc.gui.setScreen(new BotScreen(null));
			}
			while (HUD.consumeClick()) {
				Swarm.config.hud = !Swarm.config.hud;
				Swarm.config.save();
			}
			Swarm.tick(mc);
		});

		// Bot traffic never reaches the chat window; the panel, the overlay and the toasts show it instead.
		ClientReceiveMessageEvents.ALLOW_CHAT.register((message, signed, sender, params, time) -> Swarm.allowChat(message, signed, sender));
		ClientReceiveMessageEvents.ALLOW_GAME.register(Swarm::allowGame);
		// Messages the player types count toward the same spam limit as ours.
		ClientSendMessageEvents.CHAT.register(message -> Swarm.noteSent());
		ClientSendMessageEvents.COMMAND.register(command -> Swarm.noteSent());

		ClientPlayConnectionEvents.JOIN.register((handler, sender, mc) -> Swarm.join(mc));
		// May run on the network thread; the state belongs to the client thread.
		ClientPlayConnectionEvents.DISCONNECT.register((handler, mc) -> mc.execute(Swarm::reset));

		HudElementRegistry.addLast(Identifier.fromNamespaceAndPath("botcontrol", "bots"), BotHud::extract);

		// A small button in the pause menu's corner, clear of the vanilla layout.
		ScreenEvents.AFTER_INIT.register((mc, screen, width, height) -> {
			if (screen instanceof PauseScreen && mc.getConnection() != null) {
				Screens.getWidgets(screen).add(new FlatButton(6, 6, 60, 20, "Bots", FlatButton.Style.NORMAL,
					() -> mc.gui.setScreen(new BotScreen(screen))));
			}
		});
	}
}
