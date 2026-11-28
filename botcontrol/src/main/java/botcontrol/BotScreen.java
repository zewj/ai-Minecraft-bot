package botcontrol;

import net.fabricmc.loader.api.FabricLoader;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.AbstractWidget;
import net.minecraft.client.gui.components.EditBox;
import net.minecraft.client.gui.components.Tooltip;
import net.minecraft.client.gui.components.events.GuiEventListener;
import net.minecraft.client.gui.screens.Screen;
import net.minecraft.core.BlockPos;
import net.minecraft.network.chat.Component;
import net.minecraft.util.FormattedCharSequence;
import net.minecraft.world.level.block.ChestBlock;
import net.minecraft.world.phys.BlockHitResult;
import net.minecraft.world.phys.HitResult;
import org.jspecify.annotations.Nullable;

import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.format.DateTimeFormatter;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Optional;
import java.util.function.Consumer;
import java.util.stream.Stream;

/**
 * The control panel: a sidebar with the pages and a content area drawn with the mod's own palette. The content is
 * laid out from the space actually available and scrolls vertically, clipped to its viewport.
 */
public class BotScreen extends Screen {
	private enum Tab {
		BOTS("Bots"), ORDERS("Orders"), BUILD("Build"), ACCESS("Access"), LOG("Log");

		final String label;

		Tab(String label) {
			this.label = label;
		}
	}

	private static final int ROW = 20, FILE_ROW = 14, LOG_LINE = 11, SCROLL_STEP = 16;
	/** Below this content width, rows stack instead of sitting side by side. */
	private static final int WIDE = 420;
	private static final DateTimeFormatter TIME = DateTimeFormatter.ofPattern("HH:mm:ss");

	// Kept between openings, so the panel comes back the way it was left.
	private static Tab tab = Tab.BOTS;
	private static final int[] scroll = new int[Tab.values().length];
	private static int fileScroll, logScroll;
	private static final Map<String, String> values = new HashMap<>();
	private static @Nullable List<String> files;
	private static @Nullable String file;
	private static int rotation;
	private static String mirror = "none";

	private record Frame(String key, EditBox box, int x, int y, int w, String prefix) {}

	private record Label(String text, int x, int y, int color) {}

	/** A button before it is placed, so rows can size and wrap it. */
	private record Spec(String label, FlatButton.Style style, Runnable action, @Nullable String tooltip, boolean enabled, boolean selected) {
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

	private static Spec spec(String label, Runnable action) {
		return new Spec(label, FlatButton.Style.NORMAL, action, null, true, false);
	}

	private static Spec primary(String label, Runnable action) {
		return new Spec(label, FlatButton.Style.PRIMARY, action, null, true, false);
	}

	private final @Nullable Screen parent;
	/** Widgets in the scrolling content area, drawn clipped. */
	private final List<AbstractWidget> content = new ArrayList<>();
	/** Sidebar and title-row widgets, never clipped. */
	private final List<AbstractWidget> fixed = new ArrayList<>();
	private final List<Frame> frames = new ArrayList<>();
	private final List<Label> labels = new ArrayList<>();
	private int seenVersion;
	private @Nullable Upload seenUpload;
	private Upload.@Nullable State seenState;

	/** Panel, sidebar width, padding, content column, title row and the content viewport. */
	private int px, py, pw, ph, sidebar, pad, cx, cw, cy, viewTop, viewBottom, gap;
	private int contentHeight;
	/** Bots: empty-state anchor. Build: file list box and details column. Access and Log: list start. */
	private int listX, listY, listW, listH;
	private int detailsX, detailsY, detailsW, materialsRoom, progressY = -1;
	private long fileSize = -1;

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
		content.clear();
		fixed.clear();
		frames.clear();
		labels.clear();
		listW = listH = 0;
		progressY = -1;
		seenVersion = Swarm.version;
		seenUpload = Swarm.upload;
		seenState = seenUpload == null ? null : seenUpload.state;
		if (tab == Tab.ACCESS && !Swarm.isOwner()) tab = Tab.BOTS;

		pw = Math.min(width - 16, 640);
		ph = Math.min(height - 16, 400);
		px = (width - pw) / 2;
		py = (height - ph) / 2;
		boolean narrow = pw < 520;
		sidebar = narrow ? 88 : 112;
		pad = narrow ? 12 : 16;
		cx = px + sidebar + pad;
		cw = px + pw - pad - cx;
		cy = py + pad;
		viewTop = cy + 18;
		viewBottom = tab == Tab.LOG ? py + ph - pad : footerY() - 8;
		gap = cw < 360 ? 4 : 8;

		int step = ph < 300 ? 22 : 24;
		int y = py + pad + 32;
		for (Tab t : Tab.values()) {
			if (t == Tab.ACCESS && !Swarm.isOwner()) continue;
			addFixed(new FlatButton(px + 8, y, sidebar - 16, step - 2, t.label, FlatButton.Style.TAB, () -> {
				tab = t;
				if (t == Tab.ACCESS && Swarm.authorized == null) Swarm.ask("authlist");
				refresh();
			}).selected(t == tab));
			y += step;
		}
		addFixed(new FlatButton(px + 8, py + ph - 28, sidebar - 16, ROW, Swarm.config.hud ? "Overlay on" : "Overlay off", FlatButton.Style.NORMAL, () -> {
			Swarm.config.hud = !Swarm.config.hud;
			Swarm.config.save();
			refresh();
		}).selected(Swarm.config.hud).tooltip("The bot overlay in the top left corner. Key: H"));

		int base = viewTop - scroll[tab.ordinal()];
		int bottom = switch (tab) {
			case BOTS -> initBots(base);
			case ORDERS -> initOrders(base);
			case BUILD -> initBuild(base);
			case ACCESS -> initAccess(base);
			case LOG -> {
				addFixed(new FlatButton(cx + cw - 56, cy - 2, 56, 14, "Clear", FlatButton.Style.NORMAL, () -> {
					Swarm.log.clear();
					logScroll = 0;
				}));
				listX = cx;
				listY = viewTop;
				listW = cw;
				listH = viewBottom - viewTop;
				yield viewTop;
			}
		};
		contentHeight = bottom - base;
		int max = maxScroll();
		if (scroll[tab.ordinal()] > max) {
			scroll[tab.ordinal()] = max;
			rebuildWidgets();
		}
	}

	private int footerY() {
		return py + ph - pad - 8;
	}

	private int maxScroll() {
		return Math.max(0, contentHeight - (viewBottom - viewTop));
	}

	private int initBots(int y) {
		y = buttonRow(List.of(
			spec("All bots", () -> {
				Swarm.selectAll();
				refresh();
			}).selected(Swarm.allBots).tip("Send orders to every bot. Click cards to pick single bots instead."),
			spec("Find bots", Swarm::findBots).tip("Ask the leader bot for the bot names (public chat: !bots)"),
			spec("Refresh", () -> Swarm.order("status")).tip("Ask for a fresh status line"),
			spec("Stop", () -> Swarm.order("stop", true)).tip("Cancel the current job")), cx, y, cw) + gap;

		listY = y;
		List<Swarm.Bot> bots = List.copyOf(Swarm.bots.values());
		int columns = cw >= 400 ? 2 : 1;
		int cardW = (cw - (columns - 1) * gap) / columns;
		for (int i = 0; i < bots.size(); i++) {
			Swarm.Bot bot = bots.get(i);
			addContent(new BotCard(cx + (i % columns) * (cardW + gap), y + (i / columns) * (BotCard.HEIGHT + gap), cardW, bot, () -> {
				Swarm.toggle(bot.name);
				refresh();
			}));
		}
		int rows = (bots.size() + columns - 1) / columns;
		return y + rows * (BotCard.HEIGHT + gap);
	}

	private int initOrders(int y) {
		heading("Movement", cx, y);
		y = buttonRow(List.of(
			spec("Follow me", () -> Swarm.order("follow")),
			spec("Come here", () -> {
				BlockPos p = minecraft.player.blockPosition();
				Swarm.order("come " + p.getX() + " " + p.getY() + " " + p.getZ());
			}).tip("Walk to your exact position, even from far away"),
			spec("Give items", () -> Swarm.order("give")).tip("Bring you everything that isn't gear or food"),
			spec("Status", () -> Swarm.order("status")),
			spec("Stop", () -> Swarm.order("stop", true)).tip("Cancel the current job"),
			spec("Help", () -> Swarm.ask("help")).tip("The bots' command list, in the Log")), cx, y + 14, cw) + 4;
		y = fieldThenButtons("player", "player name", 100, List.of(
			spec("Follow player", () -> withName("player", name -> Swarm.order("follow " + name))),
			spec("Give to player", () -> withName("player", name -> Swarm.order("give " + name)))), y) + 12;

		heading("Go to", cx, y);
		y = coords("goto", y + 14, "Point", "", primary("Go", this::sendGoto)
			.tip("Fill X Y Z, only X and Z, or only Y. Digs, pillars and bridges if needed.")) + 12;

		heading("Gather", cx, y);
		y += 14;
		Spec mine = primary("Mine", this::sendMine)
			.tip("Block ids separated by commas, or an alias: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone");
		Spec chop = spec("Chop trees", () -> Swarm.order("chop"));
		int countW = 80;
		if (cw >= WIDE) {
			int buttonsW = 64 + gap + 80;
			int blocksW = cw - buttonsW - countW - 2 * gap;
			field("mine.blocks", cx, y, blocksW, "", "diamonds, logs, iron_ore...");
			countField(cx + blocksW + gap, y, countW);
			buttonRow(List.of(mine, chop), cx + blocksW + countW + 2 * gap, y, buttonsW);
			y += ROW;
		} else {
			field("mine.blocks", cx, y, cw, "", "diamonds, logs, iron_ore...");
			y += ROW + 4;
			countField(cx, y, countW);
			y = buttonRow(List.of(mine, chop), cx + countW + gap, y, cw - countW - gap);
		}
		y += 12;

		heading("Clear area", cx, y);
		y = coords("clear1", y + 14, "From", "", null) + 4;
		y = coords("clear2", y, "To", "", primary("Clear", this::sendClear).tip("Dig out everything in the box between the two corners")) + 12;

		heading("Supply chests", cx, y);
		return buttonRow(List.of(
			spec("Add chest", () -> supply("add")).tip("The chest you are looking at, or where you stand"),
			spec("Remove chest", () -> supply("remove")).tip("The chest you are looking at, or where you stand"),
			spec("List", () -> Swarm.order("supply list")),
			spec("Clear all", () -> Swarm.order("supply clear"))), cx, y + 14, cw);
	}

	private void countField(int x, int y, int w) {
		field("mine.count", x, y, w, "", "count").setTooltip(Tooltip.create(Component.literal("How many blocks. Blank: until the inventory is full")));
	}

	private int initBuild(int y) {
		if (files == null) files = scan();
		if (file != null && !files.contains(file)) file = null;
		Path path = selectedPath();
		try {
			fileSize = path != null ? Files.size(path) : -1;
		} catch (IOException e) {
			fileSize = -1;
		}
		boolean twoColumns = cw >= WIDE;

		// File list: a fixed-height box with its own scroll.
		listX = cx;
		listW = twoColumns ? 200 : cw;
		heading("Schematics", cx, y);
		addContent(new FlatButton(listX + listW - 56, y - 3, 56, 14, "Rescan", FlatButton.Style.NORMAL, () -> {
			files = scan();
			refresh();
		}));
		listY = y + 16;
		int rows = twoColumns ? 9 : 5;
		listH = rows * FILE_ROW + 4;
		fileScroll = Math.clamp(fileScroll, 0, Math.max(0, files.size() - rows));
		for (int i = 0; i < rows && fileScroll + i < files.size(); i++) {
			String rel = files.get(fileScroll + i);
			addContent(new FlatButton(listX + 2, listY + 2 + i * FILE_ROW, listW - 10, FILE_ROW, rel, FlatButton.Style.ROW, () -> {
				file = rel;
				refresh();
			}).selected(rel.equals(file)));
		}

		// Details: beside the list when wide, under it when narrow.
		detailsX = twoColumns ? cx + listW + 16 : cx;
		detailsW = twoColumns ? cw - listW - 16 : cw;
		detailsY = twoColumns ? y : listY + listH + 12;
		boolean b64 = "b64".equals(Swarm.config.encoding);
		int ex = detailsX + 56;
		addContent(new FlatButton(ex, detailsY + 52, 40, 16, "c14", FlatButton.Style.NORMAL, () -> setEncoding("c14")).selected(!b64)
			.tooltip("Packs 392 bytes into each message as CJK characters. Fastest."));
		addContent(new FlatButton(ex + 44, detailsY + 52, 40, 16, "b64", FlatButton.Style.NORMAL, () -> setEncoding("b64")).selected(b64)
			.tooltip("Plain base64, 168 bytes per message. For servers whose chat filter mangles CJK characters."));
		int materialsY = detailsY + 90;
		List<String> materials = path == null ? null : Swarm.materials.get(Upload.fileName(path));
		int lines = materials == null || materials.isEmpty() ? 1 : materials.size();
		materialsRoom = twoColumns ? Math.max(1, (listY + listH - materialsY) / 10) : Math.min(lines, 12);
		int detailsBottom = materialsY + Math.max(1, Math.min(lines, materialsRoom)) * 10;
		y = Math.max(listY + listH, detailsBottom) + 12;

		heading("Placement", cx, y);
		y = coords("build", y + 14, "Origin", "~", null) + 4;
		y = rotateAndMirror(y) + 8;

		boolean picked = path != null;
		y = buttonRow(List.of(
			spec("Upload", () -> withFile(p -> Swarm.startUpload(p, null))).enabled(picked)
				.tip("Send the file to the bots (skipped if they already have it)"),
			primary("Build", this::buildHere).enabled(picked)
				.tip("Upload if needed, then build at the origin (blank: your feet)"),
			spec("Litematica", this::buildPlacement).enabled(Litematica.installed())
				.tip(Litematica.installed() ? "Upload and build Litematica's selected placement, with its origin, rotation and mirror" : "Litematica is not installed"),
			spec("Materials", () -> withFile(p -> Swarm.requestMaterials(Upload.fileName(p)))).enabled(picked)
				.tip("Ask the bots what the schematic needs"),
			spec("Bot files", () -> Swarm.ask("schematics")).tip("List the schematics the bots have, in the Log")), cx, y, cw);

		Upload upload = Swarm.upload;
		if (upload == null) return y;
		progressY = y + 10;
		if (upload.state == Upload.State.RUNNING) {
			addContent(new FlatButton(cx + cw - 64, progressY, 64, ROW, "Cancel", FlatButton.Style.NORMAL, Swarm::cancelUpload));
		}
		return progressY + ROW;
	}

	/** Rotation and mirror segments: one row when wide, two when narrow. Returns the y below them. */
	private int rotateAndMirror(int y) {
		int x = cx;
		labels.add(new Label("Rotate", x, y + 6, Ui.MUTED));
		x += 40;
		for (int r : new int[] {0, 90, 180, 270}) {
			int w = Math.max(36, font.width(r + "\u00b0") + 12);
			addContent(new FlatButton(x, y, w, ROW, r + "\u00b0", FlatButton.Style.NORMAL, () -> {
				rotation = r;
				refresh();
			}).selected(rotation == r).tooltip("Clockwise, applied after the mirror"));
			x += w + 4;
		}
		String[][] mirrors = {{"none", "None"}, {"lr", "Left-right"}, {"fb", "Front-back"}};
		int mirrorW = 40;
		for (String[] m : mirrors) mirrorW += font.width(m[1]) + 16 + 4;
		if (x + 12 + mirrorW <= cx + cw) {
			x += 12;
		} else {
			y += ROW + 4;
			x = cx;
		}
		labels.add(new Label("Mirror", x, y + 6, Ui.MUTED));
		x += 40;
		for (String[] m : mirrors) {
			int w = font.width(m[1]) + 16;
			addContent(new FlatButton(x, y, w, ROW, m[1], FlatButton.Style.NORMAL, () -> {
				mirror = m[0];
				refresh();
			}).selected(mirror.equals(m[0])));
			x += w + 4;
		}
		return y + ROW;
	}

	private int initAccess(int y) {
		heading("Authorize a player", cx, y);
		y = fieldThenButtons("auth", "player name", 120, List.of(
			primary("Authorize", () -> withName("auth", name -> {
				Swarm.ask("auth " + name);
				Swarm.ask("authlist");
			})).tip("Let this player give the bots orders"),
			spec("Remove", () -> withName("auth", name -> {
				Swarm.ask("unauth " + name);
				Swarm.ask("authlist");
			}))), y + 14) + 14;
		heading("Authorized players", cx, y);
		addContent(new FlatButton(cx + cw - 64, y - 4, 64, 16, "Refresh", FlatButton.Style.NORMAL, () -> Swarm.ask("authlist")));
		y += 16;
		listY = y;
		List<String> names = Swarm.authorized;
		if (names == null || names.isEmpty()) return y + ROW;
		for (int i = 0; i < names.size(); i++) {
			String name = names.get(i);
			addContent(new FlatButton(cx + cw - 64 - 4, y + i * 24 + 3, 64, 16, "Remove", FlatButton.Style.NORMAL, () -> {
				Swarm.ask("unauth " + name);
				Swarm.ask("authlist");
			}));
		}
		return y + names.size() * 24;
	}

	// ---- widgets ----

	private <T extends AbstractWidget> T addContent(T widget) {
		content.add(addWidget(widget));
		return widget;
	}

	private <T extends AbstractWidget> T addFixed(T widget) {
		fixed.add(addWidget(widget));
		return widget;
	}

	private FlatButton place(Spec s, int x, int y, int w) {
		FlatButton button = addContent(new FlatButton(x, y, w, ROW, s.label(), s.style(), s.action()).selected(s.selected()).enabled(s.enabled()));
		if (s.tooltip() != null) button.tooltip(s.tooltip());
		return button;
	}

	/**
	 * Buttons in an even grid of {@code width}: as many columns as fit the widest label, all stretched to the same width.
	 * Returns the y below the last row.
	 */
	private int buttonRow(List<Spec> specs, int x, int y, int width) {
		int natural = 0;
		for (Spec s : specs) natural = Math.max(natural, font.width(s.label()) + 16);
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
	private int fieldThenButtons(String key, String hint, int minField, List<Spec> specs, int y) {
		int natural = 0;
		for (Spec s : specs) natural = Math.max(natural, font.width(s.label()) + 16);
		int buttonsW = specs.size() * natural + (specs.size() - 1) * gap;
		int fieldW = cw - buttonsW - gap;
		if (fieldW >= minField) {
			field(key, cx, y, fieldW, "", hint);
			return buttonRow(specs, cx + fieldW + gap, y, buttonsW);
		}
		field(key, cx, y, cw, "", hint);
		return buttonRow(specs, cx, y + ROW + 4, cw);
	}

	private void heading(String text, int x, int y) {
		labels.add(new Label(text.toUpperCase(Locale.ROOT), x, y, Ui.MUTED));
	}

	/** A borderless EditBox inside a frame drawn by the screen; {@code prefix} is a small grey letter at its left. */
	private EditBox field(String key, int x, int y, int w, String prefix, String hint) {
		int inset = prefix.isEmpty() ? 6 : 16;
		EditBox box = new EditBox(font, x + inset, y + 6, w - inset - 6, 12, Component.literal(hint.isEmpty() ? prefix : hint));
		box.setBordered(false);
		box.setMaxLength(64);
		box.setTextColor(Ui.TEXT);
		box.setValue(values.getOrDefault(key, ""));
		if (!hint.isEmpty()) box.setHint(Component.literal(hint).withColor(Ui.FAINT));
		box.setResponder(value -> values.put(key, value));
		addContent(box);
		frames.add(new Frame(key, box, x, y, w, prefix));
		return box;
	}

	/**
	 * A coordinates section: label, X, Y and Z fields, "Use my position" and an optional action. One row when wide;
	 * when narrow the buttons go on a second row under the fields. Returns the y below it.
	 */
	private int coords(String key, int y, String label, String hint, @Nullable Spec action) {
		int labelW = 40;
		labels.add(new Label(label, cx, y + 6, Ui.MUTED));
		boolean wide = cw >= WIDE;
		int fieldW = wide ? 64 : (cw - labelW - 2 * gap) / 3;
		int x = cx + labelW;
		for (String axis : new String[] {"x", "y", "z"}) {
			field(key + "." + axis, x, y, fieldW, axis.toUpperCase(Locale.ROOT), hint);
			x += fieldW + gap;
		}
		Spec here = spec("Use my position", () -> {
			BlockPos p = minecraft.player.blockPosition();
			set(key + ".x", p.getX());
			set(key + ".y", p.getY());
			set(key + ".z", p.getZ());
		});
		if (wide) {
			place(here, x, y, 104);
			if (action != null) place(action, x + 104 + gap, y, 64);
			return y + ROW;
		}
		return buttonRow(action == null ? List.of(here) : List.of(here, action), cx + labelW, y + ROW + 4, cw - labelW);
	}

	private void set(String key, int value) {
		values.put(key, Integer.toString(value));
		for (Frame f : frames) if (f.key().equals(key)) f.box().setValue(Integer.toString(value));
	}

	private static String value(String key) {
		return values.getOrDefault(key, "").strip();
	}

	/** Rebuilds the widgets, keeping the focused text field focused. */
	private void refresh() {
		String focused = null;
		for (Frame f : frames) if (f.box().isFocused()) focused = f.key();
		rebuildWidgets();
		if (focused != null) for (Frame f : frames) if (f.key().equals(focused)) setFocused(f.box());
	}

	@Override
	public void tick() {
		Upload upload = Swarm.upload;
		if (Swarm.version != seenVersion || upload != seenUpload || (upload == null ? null : upload.state) != seenState) refresh();
	}

	// ---- actions ----

	private static boolean isInt(String s) {
		return s.matches("-?\\d{1,8}");
	}

	private static void warn(String text) {
		Swarm.log(null, text, Swarm.Kind.WARN);
	}

	private void sendGoto() {
		String x = value("goto.x"), y = value("goto.y"), z = value("goto.z");
		for (String v : new String[] {x, y, z}) {
			if (!v.isEmpty() && !isInt(v)) {
				warn("Coordinates must be whole numbers.");
				return;
			}
		}
		if (!x.isEmpty() && !y.isEmpty() && !z.isEmpty()) Swarm.order("goto " + x + " " + y + " " + z);
		else if (!x.isEmpty() && y.isEmpty() && !z.isEmpty()) Swarm.order("goto " + x + " " + z);
		else if (x.isEmpty() && !y.isEmpty() && z.isEmpty()) Swarm.order("goto " + y);
		else warn("Fill X Y Z, only X and Z, or only Y.");
	}

	private void sendMine() {
		String blocks = value("mine.blocks").replaceAll("\\s+", "");
		String count = value("mine.count");
		if (blocks.isEmpty()) {
			warn("Type the blocks to mine, for example diamonds or iron_ore,coal_ore.");
		} else if (!count.isEmpty() && !count.matches("\\d{1,7}")) {
			warn("The count must be a whole number, or blank for no limit.");
		} else {
			Swarm.order("mine " + blocks + (count.isEmpty() ? "" : " " + count));
		}
	}

	private void sendClear() {
		StringBuilder command = new StringBuilder("clear");
		for (String key : new String[] {"clear1.x", "clear1.y", "clear1.z", "clear2.x", "clear2.y", "clear2.z"}) {
			String v = value(key);
			if (!isInt(v)) {
				warn("Fill both corners with whole numbers.");
				return;
			}
			command.append(' ').append(v);
		}
		Swarm.order(command.toString());
	}

	/** supply add/remove: the chest the player looks at, else the player's own block. */
	private void supply(String verb) {
		BlockPos pos = minecraft.player.blockPosition();
		if (minecraft.hitResult instanceof BlockHitResult hit && hit.getType() == HitResult.Type.BLOCK && minecraft.level != null
			&& minecraft.level.getBlockState(hit.getBlockPos()).getBlock() instanceof ChestBlock) {
			pos = hit.getBlockPos();
		}
		Swarm.order("supply " + verb + " " + pos.getX() + " " + pos.getY() + " " + pos.getZ());
	}

	private static void withName(String key, Consumer<String> action) {
		String name = value(key);
		if (!name.matches("[A-Za-z0-9_.]{1,32}")) warn("Type a player name first.");
		else action.accept(name);
	}

	private static void withFile(Consumer<Path> action) {
		Path path = selectedPath();
		if (path == null) warn("Pick a schematic first.");
		else action.accept(path);
	}

	private void buildHere() {
		withFile(path -> {
			String x = value("build.x"), y = value("build.y"), z = value("build.z");
			int ox, oy, oz;
			if (x.isEmpty() && y.isEmpty() && z.isEmpty()) {
				BlockPos p = minecraft.player.blockPosition();
				ox = p.getX();
				oy = p.getY();
				oz = p.getZ();
			} else if (isInt(x) && isInt(y) && isInt(z)) {
				ox = Integer.parseInt(x);
				oy = Integer.parseInt(y);
				oz = Integer.parseInt(z);
			} else {
				warn("Fill all three origin fields, or leave them blank to build at your feet.");
				return;
			}
			String command = buildCommand(Upload.fileName(path), ox, oy, oz, rotation, mirror);
			Swarm.startUpload(path, () -> Swarm.order(command));
		});
	}

	private void buildPlacement() {
		try {
			Litematica.Placement p = Litematica.selected();
			String command = buildCommand(Upload.fileName(p.file()), p.x(), p.y(), p.z(), p.rotation(), p.mirror());
			Swarm.startUpload(p.file(), () -> Swarm.order(command));
		} catch (Exception | LinkageError e) {
			Swarm.log(null, "Litematica: " + (e.getMessage() != null ? e.getMessage() : e.toString()), Swarm.Kind.ERROR);
		}
	}

	private static String buildCommand(String name, int x, int y, int z, int rotation, String mirror) {
		return "build " + name + " " + x + " " + y + " " + z + (rotation != 0 ? " rot=" + rotation : "") + ("none".equals(mirror) ? "" : " mirror=" + mirror);
	}

	private void setEncoding(String encoding) {
		Swarm.config.encoding = encoding;
		Swarm.config.save();
		refresh();
	}

	private static Path schematicsDir() {
		return FabricLoader.getInstance().getGameDir().resolve("schematics");
	}

	private static @Nullable Path selectedPath() {
		return file == null ? null : schematicsDir().resolve(file);
	}

	private static List<String> scan() {
		Path dir = schematicsDir();
		if (!Files.isDirectory(dir)) return List.of();
		try (Stream<Path> walk = Files.walk(dir, 16)) {
			return walk.filter(Files::isRegularFile)
				.filter(p -> p.getFileName().toString().toLowerCase(Locale.ROOT).endsWith(".litematic"))
				.map(p -> dir.relativize(p).toString().replace('\\', '/'))
				.sorted(String.CASE_INSENSITIVE_ORDER)
				.toList();
		} catch (IOException | UncheckedIOException e) {
			Swarm.log(null, "Could not list the schematics folder: " + e.getMessage(), Swarm.Kind.ERROR);
			return List.of();
		}
	}

	// ---- drawing ----

	@Override
	public void extractRenderState(GuiGraphicsExtractor g, int mouseX, int mouseY, float partialTick) {
		Ui.round(g, px, py, pw, ph, Ui.PANEL);
		g.fill(px + sidebar, py + 12, px + sidebar + 1, py + ph - 12, Ui.CONTROL);
		int sideW = sidebar - 2 * pad + 4;
		g.text(font, Ui.fit(font, "Bot Control", sideW), px + pad, py + pad, Ui.TEXT, false);
		int n = Swarm.bots.size();
		String sub = (n == 0 ? "No bots" : n == 1 ? "1 bot" : n + " bots") + (Swarm.role != null ? " \u00b7 " + Swarm.role : "");
		g.text(font, Ui.fit(font, sub, sideW), px + pad, py + pad + 12, Ui.MUTED, false);
		int pending = Swarm.pending();
		if (pending > 0) g.text(font, Ui.fit(font, "Sending " + pending + "...", sideW), px + pad, py + ph - 40, Ui.FAINT, false);

		g.text(font, tab.label, cx, cy + 2, Ui.TEXT, false);
		if (tab != Tab.LOG) {
			int room = cw - font.width(tab.label) - 12;
			Ui.textRight(g, font, Ui.fit(font, "To: " + Swarm.targetLabel(), room), cx + cw, cy + 2, Ui.MUTED);
			drawFooter(g);
		}

		// The scrolling content, clipped to its viewport.
		g.enableScissor(cx - 2, viewTop, cx + cw + 2, viewBottom);
		for (Frame f : frames) {
			Ui.framed(g, f.x(), f.y(), f.w(), ROW, Ui.FIELD, f.box().isFocused() ? Ui.ACCENT : Ui.CONTROL);
			if (!f.prefix().isEmpty()) g.text(font, f.prefix(), f.x() + 6, f.y() + 6, Ui.FAINT, false);
		}
		for (Label l : labels) g.text(font, l.text(), l.x(), l.y(), l.color(), false);
		switch (tab) {
			case BOTS -> drawBots(g);
			case BUILD -> drawBuild(g);
			case ACCESS -> drawAccess(g);
			case LOG -> drawLog(g);
			case ORDERS -> { }
		}
		for (AbstractWidget widget : content) widget.extractRenderState(g, mouseX, mouseY, partialTick);
		g.disableScissor();
		if (tab != Tab.LOG) scrollbar(g, cx + cw + pad / 2 - 1, viewTop, viewBottom - viewTop, scroll[tab.ordinal()], viewBottom - viewTop, contentHeight);

		for (AbstractWidget widget : fixed) widget.extractRenderState(g, mouseX, mouseY, partialTick);
	}

	private void drawBots(GuiGraphicsExtractor g) {
		if (!Swarm.bots.isEmpty()) return;
		int mid = (listY + viewBottom) / 2 - 10;
		String a = "No bots yet";
		g.text(font, a, cx + (cw - font.width(a)) / 2, mid, Ui.TEXT, false);
		for (FormattedCharSequence line : font.split(Component.literal("Press Find bots, or wait for the leader bot to greet you."), cw)) {
			mid += 12;
			g.text(font, line, cx + (cw - font.width(line)) / 2, mid, Ui.MUTED, false);
		}
	}

	private void drawBuild(GuiGraphicsExtractor g) {
		List<String> list = files == null ? List.of() : files;
		Ui.framed(g, listX, listY, listW, listH, Ui.FIELD, Ui.CONTROL);
		if (list.isEmpty()) {
			g.text(font, Ui.fit(font, "No .litematic files", listW - 16), listX + 8, listY + 8, Ui.MUTED, false);
			g.text(font, Ui.fit(font, "Add them to .minecraft/schematics", listW - 16), listX + 8, listY + 20, Ui.FAINT, false);
		} else {
			int rows = (listH - 4) / FILE_ROW;
			scrollbar(g, listX + listW - 5, listY + 2, listH - 4, fileScroll, rows, list.size());
		}

		int x = detailsX, w = detailsW, y = detailsY;
		Ui.heading(g, font, "Details", x, y);
		Path path = selectedPath();
		if (path == null) {
			g.text(font, Ui.fit(font, "Pick a schematic", w), x, y + 16, Ui.FAINT, false);
		} else {
			g.text(font, Ui.fit(font, Upload.fileName(path), w), x, y + 16, Ui.TEXT, false);
			g.text(font, Ui.fit(font, file, w), x, y + 28, Ui.MUTED, false);
			g.text(font, fileSize < 0 ? "Missing" : size(fileSize), x, y + 40, Ui.MUTED, false);
		}
		g.text(font, "Encoding", x, y + 56, Ui.MUTED, false);

		Ui.heading(g, font, "Materials", x, y + 76);
		y += 90;
		List<String> materials = path == null ? null : Swarm.materials.get(Upload.fileName(path));
		if (materials == null) {
			g.text(font, Ui.fit(font, path == null ? "-" : "Not checked yet", w), x, y, Ui.FAINT, false);
		} else if (materials.isEmpty()) {
			g.text(font, "Asking the bots...", x, y, Ui.FAINT, false);
		} else {
			for (int i = 0; i < materials.size() && i < materialsRoom; i++) {
				boolean last = i == materialsRoom - 1 && materials.size() > materialsRoom;
				String line = last ? "+" + (materials.size() - i) + " more lines in the Log" : materials.get(i);
				g.text(font, Ui.fit(font, line, w), x, y + i * 10, last ? Ui.FAINT : Ui.TEXT, false);
			}
		}

		Upload upload = Swarm.upload;
		if (upload == null || progressY < 0) return;
		boolean running = upload.state == Upload.State.RUNNING;
		int barW = cw - (running ? 64 + gap : 0);
		String text;
		int color = Ui.MUTED;
		switch (upload.state) {
			case RUNNING -> text = upload.waitingForBot() ? "Waiting for " + upload.bot + "..." :
				upload.name + "  \u00b7  " + upload.sent() + " / " + upload.chunks + " chunks";
			case DONE -> {
				text = upload.name + " is on the bots";
				color = Ui.OK;
			}
			case FAILED -> {
				text = "Upload failed: " + upload.error;
				color = Ui.BAD;
			}
			default -> text = "Upload cancelled";
		}
		g.text(font, Ui.fit(font, text, barW), cx, progressY + 1, color, false);
		float fraction = upload.state == Upload.State.DONE ? 1 : upload.chunks == 0 ? 0 : upload.sent() / (float) upload.chunks;
		Ui.bar(g, cx, progressY + 14, barW, 3, fraction, upload.state == Upload.State.FAILED ? Ui.BAD : Ui.ACCENT);
	}

	private void drawAccess(GuiGraphicsExtractor g) {
		List<String> names = Swarm.authorized;
		if (names == null) {
			g.text(font, "Loading the list...", cx, listY + 6, Ui.FAINT, false);
			return;
		}
		if (names.isEmpty()) {
			g.text(font, "Only you can give orders.", cx, listY + 6, Ui.MUTED, false);
			return;
		}
		for (int i = 0; i < names.size(); i++) {
			int y = listY + i * 24;
			Ui.round(g, cx, y, cw, 22, Ui.CARD);
			g.text(font, Ui.fit(font, names.get(i), cw - 88), cx + 10, y + 7, Ui.TEXT, false);
		}
	}

	private record LogLine(Swarm.@Nullable Entry entry, FormattedCharSequence text, int color) {}

	private void drawLog(GuiGraphicsExtractor g) {
		int timeW = font.width("00:00:00") + 8, nameW = cw < WIDE ? 56 : 72;
		int textX = listX + timeW + nameW, textW = listW - timeW - nameW - 6;
		List<LogLine> lines = new ArrayList<>();
		for (Swarm.Entry entry : Swarm.log) {
			boolean first = true;
			for (FormattedCharSequence part : font.split(Component.literal(entry.text()), textW)) {
				lines.add(new LogLine(first ? entry : null, part, color(entry.kind())));
				first = false;
			}
		}
		if (lines.isEmpty()) {
			int y = listY;
			for (FormattedCharSequence line : font.split(Component.literal("Nothing yet. Bot replies and errors show up here."), listW)) {
				g.text(font, line, listX, y, Ui.FAINT, false);
				y += LOG_LINE;
			}
			return;
		}
		int visible = listH / LOG_LINE;
		logScroll = Math.clamp(logScroll, 0, Math.max(0, lines.size() - visible));
		int start = Math.max(0, lines.size() - visible - logScroll);
		for (int i = 0; i < visible && start + i < lines.size(); i++) {
			LogLine line = lines.get(start + i);
			int y = listY + i * LOG_LINE;
			if (line.entry() != null) {
				g.text(font, line.entry().time().format(TIME), listX, y, Ui.FAINT, false);
				if (line.entry().bot() != null) g.text(font, Ui.fit(font, line.entry().bot(), nameW - 6), listX + timeW, y, Ui.MUTED, false);
			}
			g.text(font, line.text(), textX, y, line.color(), false);
		}
		scrollbar(g, listX + listW - 2, listY, listH, start, visible, lines.size());
	}

	private void drawFooter(GuiGraphicsExtractor g) {
		int y = footerY();
		g.fill(cx, y - 5, cx + cw, y - 4, Ui.CONTROL);
		Swarm.Entry entry = Swarm.log.peekLast();
		if (entry == null) return;
		String time = entry.time().format(TIME);
		g.text(font, time, cx, y, Ui.FAINT, false);
		int x = cx + font.width(time) + 8;
		if (entry.bot() != null) {
			String bot = Ui.fit(font, entry.bot(), Math.max(0, cx + cw - x) / 3);
			g.text(font, bot, x, y, Ui.MUTED, false);
			x += font.width(bot) + 8;
		}
		g.text(font, Ui.fit(font, entry.text(), Math.max(0, cx + cw - x)), x, y, color(entry.kind()), false);
	}

	/** A 2px scrollbar; nothing when everything fits. Offsets and sizes in the same unit (rows or pixels). */
	private static void scrollbar(GuiGraphicsExtractor g, int x, int y, int h, int first, int visible, int total) {
		if (total <= visible || h <= 0) return;
		int thumb = Math.max(12, h * visible / total);
		int top = y + (int) ((long) (h - thumb) * Math.clamp(first, 0, total - visible) / (total - visible));
		g.fill(x, y, x + 2, y + h, Ui.CARD);
		g.fill(x, top, x + 2, top + thumb, Ui.CONTROL_HOVER);
	}

	private static int color(Swarm.Kind kind) {
		return switch (kind) {
			case ERROR -> Ui.BAD;
			case WARN -> Ui.BUSY;
			case SUCCESS -> Ui.OK;
			case INFO -> Ui.MUTED;
			case BOT -> Ui.TEXT;
		};
	}

	private static String size(long bytes) {
		if (bytes < 1024) return bytes + " bytes";
		if (bytes < 1024 * 1024) return String.format(Locale.ROOT, "%.1f KB", bytes / 1024.0);
		return String.format(Locale.ROOT, "%.2f MB", bytes / (1024.0 * 1024.0));
	}

	// ---- input ----

	private boolean inViewport(double x, double y) {
		return x >= cx - 2 && x < cx + cw + 2 && y >= viewTop && y < viewBottom;
	}

	/** Content widgets scrolled out of the viewport must not take clicks. */
	@Override
	public Optional<GuiEventListener> getChildAt(double x, double y) {
		boolean inside = inViewport(x, y);
		for (GuiEventListener child : children()) {
			boolean clipped = child instanceof AbstractWidget w && content.contains(w);
			if ((inside || !clipped) && child.isMouseOver(x, y)) return Optional.of(child);
		}
		return Optional.empty();
	}

	@Override
	public boolean mouseScrolled(double mouseX, double mouseY, double scrollX, double scrollY) {
		if (scrollY == 0 || !inViewport(mouseX, mouseY)) return super.mouseScrolled(mouseX, mouseY, scrollX, scrollY);
		int step = scrollY > 0 ? -1 : 1;
		if (tab == Tab.LOG) {
			logScroll -= step * 2;
		} else if (tab == Tab.BUILD && mouseX >= listX && mouseX < listX + listW && mouseY >= listY && mouseY < listY + listH) {
			fileScroll += step * 2;
			refresh();
		} else {
			int i = tab.ordinal();
			int next = Math.clamp(scroll[i] + step * SCROLL_STEP, 0, maxScroll());
			if (next != scroll[i]) {
				scroll[i] = next;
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
