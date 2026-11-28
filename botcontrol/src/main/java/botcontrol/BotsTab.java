package botcontrol;

import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.network.chat.Component;
import net.minecraft.util.FormattedCharSequence;

import java.util.List;

import static botcontrol.Layout.spec;

/** One card per bot, the target picker and the swarm-wide buttons. */
final class BotsTab extends PanelTab {
	/** Where the cards start, for the empty state. */
	private int listY;

	BotsTab() {
		super("Bots");
	}

	@Override
	int init(int y) {
		y = l.buttonRow(List.of(
			spec("All bots", () -> {
				Swarm.selectAll();
				l.refresh();
			}).selected(Swarm.allBots).tip("Send orders to every bot. Click cards to pick single bots instead."),
			spec("Find bots", Swarm::findBots).tip("Ask the leader bot for the bot names (public chat: !bots)"),
			spec("Refresh", () -> Swarm.order("status")).tip("Ask for a fresh status line"),
			spec("Stop", () -> Swarm.order("stop", true)).tip("Cancel the current job")), l.x, y, l.w) + l.gap;

		listY = y;
		List<Swarm.Bot> bots = List.copyOf(Swarm.bots.values());
		int columns = l.w >= 400 ? 2 : 1;
		int cardW = (l.w - (columns - 1) * l.gap) / columns;
		for (int i = 0; i < bots.size(); i++) {
			Swarm.Bot bot = bots.get(i);
			l.add(new BotCard(l.x + (i % columns) * (cardW + l.gap), y + (i / columns) * (BotCard.HEIGHT + l.gap), cardW, bot, () -> {
				Swarm.toggle(bot.name);
				l.refresh();
			}));
		}
		int rows = (bots.size() + columns - 1) / columns;
		return y + rows * (BotCard.HEIGHT + l.gap);
	}

	@Override
	void extract(GuiGraphicsExtractor g) {
		if (!Swarm.bots.isEmpty()) return;
		int mid = (listY + l.bottom) / 2 - 10;
		String a = "No bots yet";
		g.text(l.font, a, l.x + (l.w - l.font.width(a)) / 2, mid, Ui.TEXT, false);
		for (FormattedCharSequence line : l.font.split(Component.literal("Press Find bots, or wait for the leader bot to greet you."), l.w)) {
			mid += 12;
			g.text(l.font, line, l.x + (l.w - l.font.width(line)) / 2, mid, Ui.MUTED, false);
		}
	}
}
