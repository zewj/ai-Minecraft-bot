package botcontrol;

import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.AbstractWidget;
import net.minecraft.client.gui.components.EditBox;
import net.minecraft.core.BlockPos;
import net.minecraft.network.chat.Component;
import org.jspecify.annotations.Nullable;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.function.Consumer;

/**
 * The panel's content column for one layout pass, and the helpers the tabs build their rows with. The screen makes a
 * new one on every init; the text field contents outlive it.
 */
final class Layout {
	static final int ROW = 20;
	/** Below this content width, rows stack instead of sitting side by side. */
	static final int WIDE = 420;

	/** Text field contents by key, kept between openings. */
	private static final Map<String, String> values = new HashMap<>();

	/** A button before it is placed, so rows can size and wrap it. */
	record Spec(String label, FlatButton.Style style, Runnable action, @Nullable String tooltip, boolean enabled, boolean selected) {
		Spec tip(String text) {
			return new Spec(label, style, action, text, enabled, selected);
		}

		Spec enabled(boolean on) {
			return new Spec(label, style, action, tooltip, on, selected);
		}

		Spec selected(boolean on) {
			return new Spec(label, style, action, tooltip, enabled, on);
		}
	}

	static Spec spec(String label, Runnable action) {
		return new Spec(label, FlatButton.Style.NORMAL, action, null, true, false);
	}

	static Spec primary(String label, Runnable action) {
		return new Spec(label, FlatButton.Style.PRIMARY, action, null, true, false);
	}

	private record Frame(String key, EditBox box, int x, int y, int w, String prefix) {}

	private record Label(String text, int x, int y) {}

	final Font font;
	/** Content column: left edge and width. {@code titleY}: the title row. {@code top}/{@code bottom}: the scrolling viewport. */
	final int x, w, titleY, top, bottom;
	/** Space between buttons and columns. */
	final int gap;
	/** Widgets in the scrolling content area, drawn clipped. */
	final List<AbstractWidget> content = new ArrayList<>();
	/** Title-row and sidebar widgets, never clipped. */
	final List<AbstractWidget> fixed = new ArrayList<>();
	private final List<Frame> frames = new ArrayList<>();
	private final List<Label> labels = new ArrayList<>();
	private final Consumer<AbstractWidget> register;
	private final Runnable refresh;

	Layout(Font font, int x, int w, int titleY, int top, int bottom, Consumer<AbstractWidget> register, Runnable refresh) {
		this.font = font;
		this.x = x;
		this.w = w;
		this.titleY = titleY;
		this.top = top;
		this.bottom = bottom;
		this.gap = w < 360 ? 4 : 8;
		this.register = register;
		this.refresh = refresh;
	}

	boolean wide() {
		return w >= WIDE;
	}

	/** Rebuilds the screen's widgets, keeping the focused text field focused. */
	void refresh() {
		refresh.run();
	}

	// ---- widgets ----

	<T extends AbstractWidget> T add(T widget) {
		register.accept(widget);
		content.add(widget);
		return widget;
	}

	<T extends AbstractWidget> T addFixed(T widget) {
		register.accept(widget);
		fixed.add(widget);
		return widget;
	}

	FlatButton place(Spec s, int x, int y, int w) {
		FlatButton button = add(new FlatButton(x, y, w, ROW, s.label(), s.style(), s.action()).selected(s.selected()).enabled(s.enabled()));
		if (s.tooltip() != null) button.tooltip(s.tooltip());
		return button;
	}

	/** The width a button needs for its label. */
	int natural(List<Spec> specs) {
		int natural = 0;
		for (Spec s : specs) natural = Math.max(natural, font.width(s.label()) + 16);
		return natural;
	}

	/**
	 * Buttons in an even grid of {@code width}: as many columns as fit the widest label, all stretched to the same width.
	 * Returns the y below the last row.
	 */
	int buttonRow(List<Spec> specs, int x, int y, int width) {
		int natural = natural(specs);
		int columns = specs.size();
		while (columns > 1 && columns * natural + (columns - 1) * gap > width) columns--;
		int rows = (specs.size() + columns - 1) / columns;
		columns = (specs.size() + rows - 1) / rows; // even rows: 3 + 3, not 4 + 2
		int w = (width - (columns - 1) * gap) / columns;
		for (int i = 0; i < specs.size(); i++) {
			place(specs.get(i), x + (i % columns) * (w + gap), y + (i / columns) * (ROW + 4), w);
		}
		return y + rows * ROW + (rows - 1) * 4;
	}

	/** A text field with buttons after it, or the field on its own row above the buttons when it would get narrower than {@code minField}. */
	int fieldThenButtons(String key, String hint, int minField, List<Spec> specs, int y) {
		int buttonsW = specs.size() * natural(specs) + (specs.size() - 1) * gap;
		int fieldW = w - buttonsW - gap;
		if (fieldW >= minField) {
			field(key, x, y, fieldW, "", hint);
			return buttonRow(specs, x + fieldW + gap, y, buttonsW);
		}
		field(key, x, y, w, "", hint);
		return buttonRow(specs, x, y + ROW + 4, w);
	}

	/**
	 * Toggle buttons side by side with 4px between them, after a muted label. The buttons are {@code minW} wide, or
	 * their label plus {@code pad}. Returns the x after the last one.
	 */
	int segments(String label, int labelW, List<Spec> specs, int minW, int pad, int x, int y) {
		label(label, x, y + 6);
		x += labelW;
		for (Spec s : specs) {
			int bw = Math.max(minW, font.width(s.label()) + pad);
			place(s, x, y, bw);
			x += bw + 4;
		}
		return x;
	}

	/** Upper case, secondary color. */
	void heading(String text, int x, int y) {
		labels.add(new Label(text.toUpperCase(Locale.ROOT), x, y));
	}

	/** Secondary color, as is. */
	void label(String text, int x, int y) {
		labels.add(new Label(text, x, y));
	}

	/** A borderless EditBox inside a frame drawn by the layout; {@code prefix} is a small grey letter at its left. */
	EditBox field(String key, int x, int y, int w, String prefix, String hint) {
		int inset = prefix.isEmpty() ? 6 : 16;
		EditBox box = new EditBox(font, x + inset, y + 6, w - inset - 6, 12, Component.literal(hint.isEmpty() ? prefix : hint));
		box.setBordered(false);
		box.setMaxLength(64);
		box.setTextColor(Ui.TEXT);
		box.setValue(values.getOrDefault(key, ""));
		if (!hint.isEmpty()) box.setHint(Component.literal(hint).withColor(Ui.FAINT));
		box.setResponder(value -> values.put(key, value));
		add(box);
		frames.add(new Frame(key, box, x, y, w, prefix));
		return box;
	}

	/**
	 * A coordinates section: label, X, Y and Z fields, "Use my position" and an optional action. One row when wide;
	 * when narrow the buttons go on a second row under the fields. Returns the y below it.
	 */
	int coords(String key, int y, String label, String hint, @Nullable Spec action) {
		int labelW = 40;
		label(label, x, y + 6);
		boolean wide = wide();
		int fieldW = wide ? 64 : (w - labelW - 2 * gap) / 3;
		int fx = x + labelW;
		for (String axis : new String[] {"x", "y", "z"}) {
			field(key + "." + axis, fx, y, fieldW, axis.toUpperCase(Locale.ROOT), hint);
			fx += fieldW + gap;
		}
		Spec here = spec("Use my position", () -> {
			BlockPos p = Minecraft.getInstance().player.blockPosition();
			set(key + ".x", p.getX());
			set(key + ".y", p.getY());
			set(key + ".z", p.getZ());
		});
		if (wide) {
			place(here, fx, y, 104);
			if (action != null) place(action, fx + 104 + gap, y, 64);
			return y + ROW;
		}
		return buttonRow(action == null ? List.of(here) : List.of(here, action), x + labelW, y + ROW + 4, w - labelW);
	}

	private void set(String key, int value) {
		values.put(key, Integer.toString(value));
		for (Frame f : frames) if (f.key().equals(key)) f.box().setValue(Integer.toString(value));
	}

	/** The key of the focused text field, or null. */
	@Nullable String focusedKey() {
		for (Frame f : frames) if (f.box().isFocused()) return f.key();
		return null;
	}

	@Nullable EditBox box(@Nullable String key) {
		for (Frame f : frames) if (f.key().equals(key)) return f.box();
		return null;
	}

	// ---- values ----

	static String value(String key) {
		return values.getOrDefault(key, "").strip();
	}

	/** Fills a field the first time it is shown; once the player edited it, their text stays. */
	static void preset(String key, String value) {
		values.putIfAbsent(key, value);
	}

	static boolean isInt(String s) {
		return s.matches("-?\\d{1,8}");
	}

	static void warn(String text) {
		Swarm.log(null, text, Swarm.Kind.WARN);
	}

	static void withName(String key, Consumer<String> action) {
		String name = value(key);
		if (!name.matches("[A-Za-z0-9_.]{1,32}")) warn("Type a player name first.");
		else action.accept(name);
	}

	// ---- drawing ----

	/** The field frames and the labels; the screen calls it inside the content clip. */
	void extract(GuiGraphicsExtractor g) {
		for (Frame f : frames) {
			Ui.framed(g, f.x(), f.y(), f.w(), ROW, Ui.FIELD, f.box().isFocused() ? Ui.ACCENT : Ui.CONTROL);
			if (!f.prefix().isEmpty()) g.text(font, f.prefix(), f.x() + 6, f.y() + 6, Ui.FAINT, false);
		}
		for (Label l : labels) g.text(font, l.text(), l.x(), l.y(), Ui.MUTED, false);
	}

	/** A 2px scrollbar; nothing when everything fits. Offsets and sizes in the same unit (rows or pixels). */
	static void scrollbar(GuiGraphicsExtractor g, int x, int y, int h, int first, int visible, int total) {
		if (total <= visible || h <= 0) return;
		int thumb = Math.max(12, h * visible / total);
		int top = y + (int) ((long) (h - thumb) * Math.clamp(first, 0, total - visible) / (total - visible));
		g.fill(x, y, x + 2, y + h, Ui.CARD);
		g.fill(x, top, x + 2, top + thumb, Ui.CONTROL_HOVER);
	}
}
