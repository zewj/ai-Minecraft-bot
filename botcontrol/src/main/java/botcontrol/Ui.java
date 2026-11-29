package botcontrol;

import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;

import java.util.Locale;

/** The palette and the few drawing primitives the panel, the HUD and the toasts share. */
final class Ui {
	private Ui() {}

	static final int PANEL = 0xE0101418;
	static final int CARD = 0xFF1C2228;
	static final int CARD_HOVER = 0xFF20282F;
	static final int CONTROL = 0xFF2A323A;
	static final int CONTROL_HOVER = 0xFF333D46;
	static final int CONTROL_DOWN = 0xFF232A31;
	static final int FIELD = 0xFF151A1F;
	static final int SELECTED = 0xFF1E3836;
	static final int ACCENT = 0xFF3FB6A8;
	static final int ACCENT_HOVER = 0xFF4CC3B5;
	static final int ACCENT_DOWN = 0xFF379E92;
	static final int ON_ACCENT = 0xFF0C1716;
	static final int TEXT = 0xFFE6EDF3;
	static final int MUTED = 0xFF8B98A5;
	static final int FAINT = 0xFF5C6773;
	static final int OK = 0xFF5BBF7A;
	static final int BUSY = 0xFFD9A441;
	/** Behaviour tags: creative in violet, survival in green, so the two read apart at a glance. */
	static final int CREATIVE = 0xFFB48EDB;
	static final int SURVIVAL = 0xFF8FBF6A;
	static final int BAD = 0xFFD8615C;
	static final int FOOD = 0xFFAAB4BE;

	/** A rectangle with 2px rounded corners. The rows never overlap, so translucent colors stay even. */
	static void round(GuiGraphicsExtractor g, int x, int y, int w, int h, int color) {
		g.fill(x + 2, y, x + w - 2, y + 1, color);
		g.fill(x + 1, y + 1, x + w - 1, y + 2, color);
		g.fill(x, y + 2, x + w, y + h - 2, color);
		g.fill(x + 1, y + h - 2, x + w - 1, y + h - 1, color);
		g.fill(x + 2, y + h - 1, x + w - 2, y + h, color);
	}

	/** A rounded rectangle with a 1px border. Opaque colors only. */
	static void framed(GuiGraphicsExtractor g, int x, int y, int w, int h, int fill, int border) {
		round(g, x, y, w, h, border);
		round(g, x + 1, y + 1, w - 2, h - 2, fill);
	}

	/** A thin bar: an empty track and a filled part, fraction 0 to 1. */
	static void bar(GuiGraphicsExtractor g, int x, int y, int w, int h, float fraction, int color) {
		g.fill(x, y, x + w, y + h, CONTROL);
		int filled = Math.round(w * Math.clamp(fraction, 0f, 1f));
		if (filled > 0) g.fill(x, y, x + filled, y + h, color);
	}

	/** A 4px round status dot. */
	static void dot(GuiGraphicsExtractor g, int x, int y, int color) {
		g.fill(x + 1, y, x + 3, y + 1, color);
		g.fill(x, y + 1, x + 4, y + 3, color);
		g.fill(x + 1, y + 3, x + 3, y + 4, color);
	}

	/** A section heading: upper case, secondary color. */
	static void heading(GuiGraphicsExtractor g, Font font, String text, int x, int y) {
		g.text(font, text.toUpperCase(Locale.ROOT), x, y, MUTED, false);
	}

	/** The text cut to a width, with an ellipsis when it had to be cut. */
	static String fit(Font font, String text, int width) {
		if (font.width(text) <= width) return text;
		return font.plainSubstrByWidth(text, Math.max(0, width - font.width("..."))) + "...";
	}

	static void textRight(GuiGraphicsExtractor g, Font font, String text, int right, int y, int color) {
		g.text(font, text, right - font.width(text), y, color, false);
	}

	/** Green when fine, amber when working, red when hurt or stuck, grey before the first status. */
	static int status(Swarm.Bot bot) {
		if (bot.mode.isEmpty()) return FAINT;
		if (bot.inTrouble()) return BAD;
		return bot.busy() ? BUSY : OK;
	}

	static int health(int hp) {
		return hp > 12 ? OK : hp > 6 ? BUSY : BAD;
	}

	/** The color with its alpha scaled by {@code alpha} (0 to 1). */
	static int fade(int color, float alpha) {
		int a = Math.round(((color >>> 24) & 0xFF) * Math.clamp(alpha, 0f, 1f));
		return (a << 24) | (color & 0xFFFFFF);
	}

	/** The mode as the cards show it: "stuck" when stuck, else the mode, with "flying" after it when flying. */
	static String mode(Swarm.Bot bot) {
		if (bot.mode.isEmpty()) return "";
		if (bot.stuck()) return "stuck";
		return bot.flying() ? bot.mode + " \u00b7 flying" : bot.mode;
	}

	static int modeColor(Swarm.Bot bot) {
		return bot.stuck() ? BAD : MUTED;
	}

	private static final float TAG_SCALE = 0.75f;
	static final int TAG_H = 10;

	static int tagWidth(Font font, String text) {
		return (int) Math.ceil(font.width(text) * TAG_SCALE) + 6;
	}

	/** A small outlined badge, such as CREATIVE, with its text at three quarters size. */
	static void tag(GuiGraphicsExtractor g, Font font, String text, int x, int y, int color) {
		g.outline(x, y, tagWidth(font, text), TAG_H, color);
		small(g, font, text, x + 3, y + 2, color);
	}

	/** Text at three quarters size. */
	private static void small(GuiGraphicsExtractor g, Font font, String text, int x, int y, int color) {
		g.pose().pushMatrix();
		g.pose().translate(x, y);
		g.pose().scale(TAG_SCALE, TAG_SCALE);
		g.text(font, text, 0, 0, color, false);
		g.pose().popMatrix();
	}

	/** CREATIVE or SURVIVAL, from the bot's behaviour; empty when its status line says neither. */
	static String behaviour(Swarm.Bot bot) {
		if (!bot.knowsBehaviour()) return "";
		return bot.creative() ? "CREATIVE" : "SURVIVAL";
	}

	static int behaviourColor(Swarm.Bot bot) {
		return bot.creative() ? CREATIVE : SURVIVAL;
	}

	/** "52/min · 1h12m left", or only one half of it, or empty when the bot measured neither. */
	static String rate(Swarm.Bot bot) {
		String perMinute = bot.bpm >= 0 ? bot.bpm + "/min" : "";
		String left = bot.eta >= 0 ? duration(bot.eta) + " left" : "";
		if (perMinute.isEmpty() || left.isEmpty()) return perMinute + left;
		return perMinute + " \u00b7 " + left;
	}

	/** Seconds as "45s", "12m" or "1h12m"; minutes round up so a nearly done job never shows "0m". */
	static String duration(int seconds) {
		if (seconds < 60) return seconds + "s";
		int minutes = (seconds + 59) / 60;
		if (minutes < 60) return minutes + "m";
		int hours = minutes / 60, rest = minutes % 60;
		return rest == 0 ? hours + "h" : hours + "h" + rest + "m";
	}

	/** The text color of a log line. */
	static int color(Swarm.Kind kind) {
		return switch (kind) {
			case ERROR -> BAD;
			case WARN -> BUSY;
			case SUCCESS -> OK;
			case INFO -> MUTED;
			case BOT -> TEXT;
		};
	}
}
