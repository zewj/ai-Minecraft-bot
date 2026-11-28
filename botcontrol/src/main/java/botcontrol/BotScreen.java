package botcontrol;

import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.AbstractWidget;
import net.minecraft.client.gui.components.EditBox;
import net.minecraft.client.gui.components.events.GuiEventListener;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.network.chat.Component;
import org.jspecify.annotations.Nullable;

import java.util.List;
import java.util.Optional;

/**
 * The control panel: a sidebar with the tabs and a content area drawn with the mod's own palette. The content is
 * laid out from the space actually available and scrolls vertically, clipped to its viewport. The tabs themselves
 * live in their own classes; this is the shell around them.
 */
public class BotScreen extends Screen {
	private static final int SCROLL_STEP = 16;
	// One instance of each tab for the session, so the panel comes back the way it was left.
	private static final List<PanelTab> TABS = List.of(new BotsTab(), new OrdersTab(), new BuildTab(), new AccessTab(), new LogTab());
	private static PanelTab tab = TABS.getFirst();

	private final @Nullable Screen parent;
	private @Nullable Layout layout;
	private int seenVersion;
	/** Panel, sidebar width, padding, and the height of the current tab's content. */
	private int px, py, pw, ph, sidebar, pad, contentHeight;

	public BotScreen(@Nullable Screen parent) {
		super(Component.literal("Bot Control"));
		this.parent = parent;
		Swarm.pollOnOpen();
	}

	// ---- layout ----

	@Override
	protected void init() {
		if (minecraft.getConnection() == null || minecraft.player == null) {
			onClose();
			return;
		}
		seenVersion = Swarm.version;
		if (!tab.available()) tab = TABS.getFirst();

		pw = Math.min(width - 16, 640);
		ph = Math.min(height - 16, 400);
		px = (width - pw) / 2;
		py = (height - ph) / 2;
		boolean narrow = pw < 520;
		sidebar = narrow ? 88 : 112;
		pad = narrow ? 12 : 16;
		int cx = px + sidebar + pad;
		int cy = py + pad;
		int viewTop = cy + 18;
		int viewBottom = tab.scrollsContent() ? footerY() - 8 : py + ph - pad;
		Layout l = new Layout(font, cx, px + pw - pad - cx, cy, viewTop, viewBottom, this::addWidget, this::refresh);
		layout = l;

		int step = ph < 300 ? 22 : 24;
		int y = py + pad + 32;
		for (PanelTab t : TABS) {
			if (!t.available()) continue;
			l.addFixed(new FlatButton(px + 8, y, sidebar - 16, step - 2, t.label, FlatButton.Style.TAB, () -> {
				tab = t;
				t.opened();
				refresh();
			}).selected(t == tab));
			y += step;
		}
		l.addFixed(new FlatButton(px + 8, py + ph - 28, sidebar - 16, Layout.ROW, Swarm.config.hud ? "Overlay on" : "Overlay off", FlatButton.Style.NORMAL, () -> {
			Swarm.config.hud = !Swarm.config.hud;
			Swarm.config.save();
			refresh();
		}).selected(Swarm.config.hud).tooltip("The bot overlay in the top left corner. Key: H"));

		int base = viewTop - tab.scroll;
		tab.l = l;
		contentHeight = tab.init(base) - base;
		int max = maxScroll();
		if (tab.scroll > max) {
			tab.scroll = max;
			rebuildWidgets();
		}
	}

	private int footerY() {
		return py + ph - pad - 8;
	}

	private int maxScroll() {
		return layout == null ? 0 : Math.max(0, contentHeight - (layout.bottom - layout.top));
	}

	/** Rebuilds the widgets, keeping the focused text field focused. */
	private void refresh() {
		String focused = layout == null ? null : layout.focusedKey();
		rebuildWidgets();
		EditBox box = layout == null ? null : layout.box(focused);
		if (box != null) setFocused(box);
	}

	@Override
	public void tick() {
		if (layout == null) return;
		if (Swarm.version != seenVersion || tab.tick()) refresh();
	}

	// ---- drawing ----

	@Override
	public void extractRenderState(GuiGraphicsExtractor g, int mouseX, int mouseY, float partialTick) {
		Layout l = layout;
		if (l == null) return;
		int cx = l.x, cw = l.w;
		Ui.round(g, px, py, pw, ph, Ui.PANEL);
		g.fill(px + sidebar, py + 12, px + sidebar + 1, py + ph - 12, Ui.CONTROL);
		int sideW = sidebar - 2 * pad + 4;
		g.text(font, Ui.fit(font, "Bot Control", sideW), px + pad, py + pad, Ui.TEXT, false);
		int n = Swarm.bots.size();
		String sub = (n == 0 ? "No bots" : n == 1 ? "1 bot" : n + " bots") + (Swarm.role != null ? " \u00b7 " + Swarm.role : "");
		g.text(font, Ui.fit(font, sub, sideW), px + pad, py + pad + 12, Ui.MUTED, false);
		int pending = Swarm.pending();
		if (pending > 0) g.text(font, Ui.fit(font, "Sending " + pending + "...", sideW), px + pad, py + ph - 40, Ui.FAINT, false);

		g.text(font, tab.label, cx, l.titleY + 2, Ui.TEXT, false);
		if (tab.scrollsContent()) {
			int room = cw - font.width(tab.label) - 12;
			Ui.textRight(g, font, Ui.fit(font, "To: " + Swarm.targetLabel(), room), cx + cw, l.titleY + 2, Ui.MUTED);
			extractFooter(g, cx, cw);
		}

		// The scrolling content, clipped to its viewport.
		g.enableScissor(cx - 2, l.top, cx + cw + 2, l.bottom);
		l.extract(g);
		tab.extract(g);
		for (AbstractWidget widget : l.content) widget.extractRenderState(g, mouseX, mouseY, partialTick);
		g.disableScissor();
		if (tab.scrollsContent()) Layout.scrollbar(g, cx + cw + pad / 2 - 1, l.top, l.bottom - l.top, tab.scroll, l.bottom - l.top, contentHeight);

		for (AbstractWidget widget : l.fixed) widget.extractRenderState(g, mouseX, mouseY, partialTick);
	}

	/** The newest log line under the content. */
	private void extractFooter(GuiGraphicsExtractor g, int cx, int cw) {
		int y = footerY();
		g.fill(cx, y - 5, cx + cw, y - 4, Ui.CONTROL);
		Swarm.Entry entry = Swarm.log.peekLast();
		if (entry == null) return;
		String time = entry.time().format(LogTab.TIME);
		g.text(font, time, cx, y, Ui.FAINT, false);
		int x = cx + font.width(time) + 8;
		if (entry.bot() != null) {
			String bot = Ui.fit(font, entry.bot(), Math.max(0, cx + cw - x) / 3);
			g.text(font, bot, x, y, Ui.MUTED, false);
			x += font.width(bot) + 8;
		}
		g.text(font, Ui.fit(font, entry.display(), Math.max(0, cx + cw - x)), x, y, Ui.color(entry.kind()), false);
	}

	// ---- input ----

	private boolean inViewport(double x, double y) {
		Layout l = layout;
		return l != null && x >= l.x - 2 && x < l.x + l.w + 2 && y >= l.top && y < l.bottom;
	}

	/** Content widgets scrolled out of the viewport must not take clicks. */
	@Override
	public Optional<GuiEventListener> getChildAt(double x, double y) {
		boolean inside = inViewport(x, y);
		for (GuiEventListener child : children()) {
			boolean clipped = layout != null && child instanceof AbstractWidget w && layout.content.contains(w);
			if ((inside || !clipped) && child.isMouseOver(x, y)) return Optional.of(child);
		}
		return Optional.empty();
	}

	@Override
	public boolean mouseScrolled(double mouseX, double mouseY, double scrollX, double scrollY) {
		if (scrollY == 0 || !inViewport(mouseX, mouseY)) return super.mouseScrolled(mouseX, mouseY, scrollX, scrollY);
		int step = scrollY > 0 ? -1 : 1;
		if (!tab.mouseScrolled(mouseX, mouseY, step)) {
			int next = Math.clamp(tab.scroll + step * SCROLL_STEP, 0, maxScroll());
			if (next != tab.scroll) {
				tab.scroll = next;
				refresh();
			}
		}
		return true;
	}

	@Override
	public boolean isPauseScreen() {
		return false;
	}

	@Override
	public void onClose() {
		minecraft.gui.setScreen(parent);
	}
}
