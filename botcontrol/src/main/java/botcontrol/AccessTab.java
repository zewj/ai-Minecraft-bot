package botcontrol;

import net.minecraft.client.gui.GuiGraphicsExtractor;

import java.util.List;

import static botcontrol.Layout.ROW;
import static botcontrol.Layout.primary;
import static botcontrol.Layout.spec;
import static botcontrol.Layout.withName;

/** Owner only: authorize and remove players. */
final class AccessTab extends PanelTab {
	private int listY;

	AccessTab() {
		super("Access");
	}

	@Override
	boolean available() {
		return Swarm.isOwner();
	}

	@Override
	void opened() {
		if (Swarm.authorized == null) Swarm.ask("authlist");
	}

	@Override
	int init(int y) {
		int cx = l.x, cw = l.w;
		l.heading("Authorize a player", cx, y);
		y = l.fieldThenButtons("auth", "player name", 120, List.of(
			primary("Authorize", () -> withName("auth", name -> {
				Swarm.ask("auth " + name);
				Swarm.ask("authlist");
			})).tip("Let this player give the bots orders"),
			spec("Remove", () -> withName("auth", AccessTab::remove))), y + 14) + 14;
		l.heading("Authorized players", cx, y);
		l.add(new FlatButton(cx + cw - 64, y - 4, 64, 16, "Refresh", FlatButton.Style.NORMAL, () -> Swarm.ask("authlist")));
		y += 16;
		listY = y;
		List<String> names = Swarm.authorized;
		if (names == null || names.isEmpty()) return y + ROW;
		for (int i = 0; i < names.size(); i++) {
			String name = names.get(i);
			l.add(new FlatButton(cx + cw - 64 - 4, y + i * 24 + 3, 64, 16, "Remove", FlatButton.Style.NORMAL, () -> remove(name)));
		}
		return y + names.size() * 24;
	}

	private static void remove(String name) {
		Swarm.ask("unauth " + name);
		Swarm.ask("authlist");
	}

	@Override
	void extract(GuiGraphicsExtractor g) {
		List<String> names = Swarm.authorized;
		if (names == null) {
			g.text(l.font, "Loading the list...", l.x, listY + 6, Ui.FAINT, false);
			return;
		}
		if (names.isEmpty()) {
			g.text(l.font, "Only you can give orders.", l.x, listY + 6, Ui.MUTED, false);
			return;
		}
		for (int i = 0; i < names.size(); i++) {
			int y = listY + i * 24;
			Ui.round(g, l.x, y, l.w, 22, Ui.CARD);
			g.text(l.font, Ui.fit(l.font, names.get(i), l.w - 88), l.x + 10, y + 7, Ui.TEXT, false);
		}
	}
}
