package botcontrol;

import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.network.chat.Component;
import net.minecraft.util.FormattedCharSequence;
import org.jspecify.annotations.Nullable;

import java.time.format.DateTimeFormatter;
import java.util.ArrayList;
import java.util.List;

/** Bot replies, errors and the orders sent, newest at the bottom, with its own line-based scroll. */
final class LogTab extends PanelTab {
	static final DateTimeFormatter TIME = DateTimeFormatter.ofPattern("HH:mm:ss");
	private static final int LINE = 11;

	/** Lines scrolled up from the bottom. */
	private int logScroll;

	private record Line(Swarm.@Nullable Entry entry, FormattedCharSequence text, int color) {}

	LogTab() {
		super("Log");
	}

	@Override
	boolean scrollsContent() {
		return false;
	}

	@Override
	int init(int y) {
		l.addFixed(new FlatButton(l.x + l.w - 56, l.titleY - 2, 56, 14, "Clear", FlatButton.Style.NORMAL, () -> {
			Swarm.log.clear();
			logScroll = 0;
		}));
		return l.top;
	}

	@Override
	boolean mouseScrolled(double x, double y, int step) {
		logScroll -= step * 2;
		return true;
	}

	@Override
	void extract(GuiGraphicsExtractor g) {
		Font font = l.font;
		int listX = l.x, listY = l.top, listW = l.w, listH = l.bottom - l.top;
		int timeW = font.width("00:00:00") + 8, nameW = l.wide() ? 72 : 56;
		int textX = listX + timeW + nameW, textW = listW - timeW - nameW - 6;
		List<Line> lines = new ArrayList<>();
		for (Swarm.Entry entry : Swarm.log) {
			boolean first = true;
			for (FormattedCharSequence part : font.split(Component.literal(entry.display()), textW)) {
				lines.add(new Line(first ? entry : null, part, Ui.color(entry.kind())));
				first = false;
			}
		}
		if (lines.isEmpty()) {
			int y = listY;
			for (FormattedCharSequence line : font.split(Component.literal("Nothing yet. Bot replies and errors show up here."), listW)) {
				g.text(font, line, listX, y, Ui.FAINT, false);
				y += LINE;
			}
			return;
		}
		int visible = listH / LINE;
		logScroll = Math.clamp(logScroll, 0, Math.max(0, lines.size() - visible));
		int start = Math.max(0, lines.size() - visible - logScroll);
		for (int i = 0; i < visible && start + i < lines.size(); i++) {
			Line line = lines.get(start + i);
			int y = listY + i * LINE;
			if (line.entry() != null) {
				g.text(font, line.entry().time().format(TIME), listX, y, Ui.FAINT, false);
				if (line.entry().bot() != null) g.text(font, Ui.fit(font, line.entry().bot(), nameW - 6), listX + timeW, y, Ui.MUTED, false);
			}
			g.text(font, line.text(), textX, y, line.color(), false);
		}
		Layout.scrollbar(g, listX + listW - 2, listY, listH, start, visible, lines.size());
	}
}
