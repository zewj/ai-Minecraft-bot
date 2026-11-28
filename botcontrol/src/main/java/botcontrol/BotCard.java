package botcontrol;

import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.AbstractButton;
import net.minecraft.client.gui.narration.NarrationElementOutput;
import net.minecraft.client.input.InputWithModifiers;
import net.minecraft.network.chat.Component;

/**
 * One bot on the Bots page: status dot, name, a CREATIVE tag in creative mode, mode (or "stuck"), health and food,
 * position, job progress and activity. Click to pick it.
 */
class BotCard extends AbstractButton {
	static final int HEIGHT = 64;

	private final Swarm.Bot bot;
	private final Runnable onPick;

	BotCard(int x, int y, int width, Swarm.Bot bot, Runnable onPick) {
		super(x, y, width, HEIGHT, Component.literal(bot.name));
		this.bot = bot;
		this.onPick = onPick;
	}

	@Override
	public void onPress(InputWithModifiers input) {
		onPick.run();
	}

	@Override
	protected void extractContents(GuiGraphicsExtractor g, int mouseX, int mouseY, float partialTick) {
		Font font = Minecraft.getInstance().font;
		int x = getX(), y = getY(), w = getWidth(), h = getHeight();
		boolean picked = Swarm.isSelected(bot.name);
		int fill = isHovered() ? Ui.CARD_HOVER : Ui.CARD;
		Ui.framed(g, x, y, w, h, fill, picked ? Ui.ACCENT : fill);

		int left = x + 10, right = x + w - 10;
		Ui.dot(g, left, y + 10, Ui.status(bot));
		String mode = Ui.mode(bot);
		Ui.textRight(g, font, mode, right, y + 8, Ui.modeColor(bot));
		int nameRoom = right - left - 10 - font.width(mode) - 8;
		int tagW = bot.creative() ? Ui.tagWidth(font, "CREATIVE") : 0;
		String name = Ui.fit(font, bot.name, tagW > 0 && nameRoom - tagW - 6 >= 24 ? nameRoom - tagW - 6 : nameRoom);
		g.text(font, name, left + 10, y + 8, Ui.TEXT, false);
		int tagX = left + 10 + font.width(name) + 6;
		if (tagW > 0 && tagX + tagW <= right - font.width(mode) - 6) Ui.tag(g, font, "CREATIVE", tagX, y + 7, Ui.ACCENT);

		if (bot.mode.isEmpty()) {
			g.text(font, "No status yet", left, y + 24, Ui.FAINT, false);
			return;
		}
		int barW = (right - left - 16) / 2 - 28;
		g.text(font, "HP", left, y + 22, Ui.FAINT, false);
		Ui.bar(g, left + 24, y + 25, barW, 3, bot.hp / 20f, Ui.health(bot.hp));
		int foodX = left + 24 + barW + 16;
		g.text(font, "Food", foodX, y + 22, Ui.FAINT, false);
		Ui.bar(g, foodX + 28, y + 25, right - foodX - 28, 3, bot.food / 20f, Ui.FOOD);

		g.text(font, bot.pos, left, y + 34, Ui.MUTED, false);
		boolean working = bot.progress >= 0 && bot.busy();
		if (working && font.width(bot.pos) + 12 + font.width(bot.progressText) <= right - left) {
			Ui.textRight(g, font, bot.progressText, right, y + 34, Ui.TEXT);
		}
		g.text(font, Ui.fit(font, bot.activity, right - left), left, y + 45, Ui.TEXT, false);
		if (working) Ui.bar(g, left, y + 57, right - left, 2, bot.progress, Ui.ACCENT);
	}

	@Override
	public void updateWidgetNarration(NarrationElementOutput output) {
		defaultButtonNarrationText(output);
	}
}
