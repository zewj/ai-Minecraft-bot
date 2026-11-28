package botcontrol;

import net.minecraft.client.DeltaTracker;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;

import java.util.List;

/** The corner overlay (one row per bot, with a C badge for bots in creative mode) and the mod's own toasts. */
final class BotHud {
	private static final int WIDTH = 140, ROW = 18, MAX_ROWS = 6;
	private static final int TOAST_W = 180, TOAST_H = 30;

	private BotHud() {}

	static void extract(GuiGraphicsExtractor g, DeltaTracker delta) {
		Minecraft mc = Minecraft.getInstance();
		if (mc.player == null || mc.gui.hud.isHidden()) return;
		if (Swarm.config.hud && !Swarm.bots.isEmpty() && !(mc.gui.screen() instanceof BotScreen)) bots(g, mc.font);
		toasts(g, mc.font, g.guiWidth());
	}

	private static void bots(GuiGraphicsExtractor g, Font font) {
		List<Swarm.Bot> list = List.copyOf(Swarm.bots.values());
		int shown = Math.min(list.size(), MAX_ROWS);
		Upload upload = Swarm.upload;
		boolean uploading = upload != null && upload.state == Upload.State.RUNNING;
		int rows = shown + (list.size() > shown ? 1 : 0) + (uploading ? 1 : 0);
		int x = 6, y = 6;
		Ui.round(g, x, y, WIDTH, rows * ROW + 6, 0xC0101418);
		int left = x + 8, right = x + WIDTH - 8;
		int rowY = y + 5;
		for (int i = 0; i < shown; i++, rowY += ROW) {
			Swarm.Bot bot = list.get(i);
			Ui.dot(g, left, rowY + 2, Ui.status(bot));
			// The overlay is narrow: no "flying" suffix here, only the card shows it.
			String mode = bot.mode.isEmpty() ? "-" : bot.stuck() ? "stuck" : bot.mode;
			Ui.textRight(g, font, mode, right, rowY, Ui.modeColor(bot));
			int badge = bot.creative() ? Ui.tagWidth(font, "C") + 4 : 0;
			String name = Ui.fit(font, bot.name, right - left - 10 - font.width(mode) - 6 - badge);
			g.text(font, name, left + 8, rowY, Ui.TEXT, false);
			if (badge > 0) Ui.tag(g, font, "C", left + 8 + font.width(name) + 3, rowY - 1, Ui.ACCENT);
			if (bot.hp >= 0) Ui.bar(g, left + 8, rowY + 11, 28, 2, bot.hp / 20f, Ui.health(bot.hp));
			if (bot.progress >= 0 && bot.busy()) Ui.bar(g, left + 42, rowY + 11, right - left - 42, 2, bot.progress, Ui.ACCENT);
		}
		if (list.size() > shown) {
			g.text(font, "+" + (list.size() - shown) + " more", left + 8, rowY, Ui.FAINT, false);
			rowY += ROW;
		}
		if (uploading) {
			String text = upload.waitingForBot() ? "Checking " + upload.name : "Uploading " + upload.name;
			g.text(font, Ui.fit(font, text, right - left), left, rowY, Ui.MUTED, false);
			Ui.bar(g, left, rowY + 11, right - left, 2, upload.chunks == 0 ? 0 : upload.sent() / (float) upload.chunks, Ui.ACCENT);
		}
	}

	private static void toasts(GuiGraphicsExtractor g, Font font, int screenWidth) {
		long now = System.currentTimeMillis();
		int y = 6;
		for (Swarm.Toast toast : List.copyOf(Swarm.toasts)) {
			long age = now - toast.start();
			float in = Math.min(1f, age / 180f);
			float slide = 1 - (1 - in) * (1 - in);
			float alpha = Math.min(1f, (Swarm.TOAST_MS - age) / 400f);
			if (alpha <= 0.05f) continue;
			int x = screenWidth - 6 - TOAST_W + Math.round((1 - slide) * (TOAST_W + 6));
			int accent = switch (toast.kind()) {
				case SUCCESS -> Ui.OK;
				case WARN -> Ui.BUSY;
				case ERROR -> Ui.BAD;
				default -> Ui.ACCENT;
			};
			Ui.round(g, x, y, TOAST_W, TOAST_H, Ui.fade(0xE8101418, alpha));
			g.fill(x, y + 4, x + 2, y + TOAST_H - 4, Ui.fade(accent, alpha));
			String title = toast.bot() != null ? toast.bot() : "Bot Control";
			g.text(font, title, x + 10, y + 6, Ui.fade(Ui.MUTED, alpha), false);
			g.text(font, Ui.fit(font, toast.text(), TOAST_W - 18), x + 10, y + 17, Ui.fade(Ui.TEXT, alpha), false);
			y += TOAST_H + 4;
		}
	}
}
