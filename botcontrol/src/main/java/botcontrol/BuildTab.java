package botcontrol;

import net.fabricmc.loader.api.FabricLoader;
import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.core.BlockPos;
import org.jspecify.annotations.Nullable;

import java.io.IOException;
import java.io.UncheckedIOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;
import java.util.function.Consumer;
import java.util.stream.Stream;

import static botcontrol.Layout.ROW;
import static botcontrol.Layout.isInt;
import static botcontrol.Layout.primary;
import static botcontrol.Layout.spec;
import static botcontrol.Layout.value;
import static botcontrol.Layout.warn;

/** The schematic list, its details and materials, placement, uploads and builds. */
final class BuildTab extends PanelTab {
	private static final int FILE_ROW = 14;

	private @Nullable List<String> files;
	private @Nullable String file;
	private int fileScroll, rotation;
	private String mirror = "none";

	/** The file list box and the details column, from the last init. */
	private int listX, listY, listW, listH, detailsX, detailsY, detailsW, materialsRoom, progressY = -1;
	private long fileSize = -1;
	/** What the widgets were built for, so tick can tell when they need rebuilding. */
	private @Nullable Upload seenUpload;
	private Upload.@Nullable State seenState;
	private int seenMaterials;

	BuildTab() {
		super("Build");
	}

	@Override
	int init(int y) {
		int cx = l.x, cw = l.w;
		if (files == null) files = scan();
		if (file != null && !files.contains(file)) file = null;
		Path path = selectedPath();
		try {
			fileSize = path != null ? Files.size(path) : -1;
		} catch (IOException e) {
			fileSize = -1;
		}
		seenUpload = Swarm.upload;
		seenState = seenUpload == null ? null : seenUpload.state;
		seenMaterials = materialLines();
		boolean twoColumns = l.wide();

		// File list: a fixed-height box with its own scroll.
		listX = cx;
		listW = twoColumns ? 200 : cw;
		l.heading("Schematics", cx, y);
		l.add(new FlatButton(listX + listW - 56, y - 3, 56, 14, "Rescan", FlatButton.Style.NORMAL, () -> {
			files = scan();
			l.refresh();
		}));
		listY = y + 16;
		int rows = twoColumns ? 9 : 5;
		listH = rows * FILE_ROW + 4;
		fileScroll = Math.clamp(fileScroll, 0, Math.max(0, files.size() - rows));
		for (int i = 0; i < rows && fileScroll + i < files.size(); i++) {
			String rel = files.get(fileScroll + i);
			l.add(new FlatButton(listX + 2, listY + 2 + i * FILE_ROW, listW - 10, FILE_ROW, rel, FlatButton.Style.ROW, () -> {
				file = rel;
				l.refresh();
			}).selected(rel.equals(file)));
		}

		// Details: beside the list when wide, under it when narrow.
		detailsX = twoColumns ? cx + listW + 16 : cx;
		detailsW = twoColumns ? cw - listW - 16 : cw;
		detailsY = twoColumns ? y : listY + listH + 12;
		boolean b64 = "b64".equals(Swarm.config.encoding);
		int ex = detailsX + 56;
		l.add(new FlatButton(ex, detailsY + 52, 40, 16, "c14", FlatButton.Style.NORMAL, () -> setEncoding("c14")).selected(!b64)
			.tooltip("Packs 392 bytes into each message as CJK characters. Fastest."));
		l.add(new FlatButton(ex + 44, detailsY + 52, 40, 16, "b64", FlatButton.Style.NORMAL, () -> setEncoding("b64")).selected(b64)
			.tooltip("Plain base64, 168 bytes per message. For servers whose chat filter mangles CJK characters."));
		int materialsY = detailsY + 90;
		int lines = Math.max(1, seenMaterials);
		materialsRoom = twoColumns ? Math.max(1, (listY + listH - materialsY) / 10) : Math.min(lines, 12);
		int detailsBottom = materialsY + Math.max(1, Math.min(lines, materialsRoom)) * 10;
		y = Math.max(listY + listH, detailsBottom) + 12;

		l.heading("Placement", cx, y);
		y = l.coords("build", y + 14, "Origin", "~", null) + 4;
		y = rotateAndMirror(y) + 8;

		boolean picked = path != null;
		y = l.buttonRow(List.of(
			spec("Upload", () -> withFile(p -> Swarm.startUpload(p, null))).enabled(picked)
				.tip("Send the file to the bots (skipped if they already have it)"),
			primary("Build", this::buildHere).enabled(picked)
				.tip("Upload if needed, then build at the origin (blank: your feet)"),
			spec("Preview", this::preview).enabled(picked)
				.tip("Upload if needed, then have the bots check the build with this rotation and mirror without placing anything"),
			spec("Litematica", this::buildPlacement).enabled(Litematica.installed())
				.tip(Litematica.installed() ? "Upload and build Litematica's selected placement, with its origin, rotation and mirror" : "Litematica is not installed"),
			spec("Materials", () -> withFile(p -> Swarm.requestMaterials(Upload.fileName(p)))).enabled(picked)
				.tip("Ask the bots what the schematic needs"),
			spec("Bot files", () -> Swarm.ask("schematics")).tip("List the schematics the bots have, in the Log"),
			spec("Resume", () -> Swarm.order("resume")).tip("Carry on with the builds the bots saved when they stopped"),
			spec("Build info", () -> Swarm.order("buildinfo")).tip("Build progress and the reasons blocks failed, in the Log")), cx, y, cw);

		progressY = -1;
		Upload upload = Swarm.upload;
		if (upload == null) return y;
		progressY = y + 10;
		if (upload.state == Upload.State.RUNNING) {
			l.add(new FlatButton(cx + cw - 64, progressY, 64, ROW, "Cancel", FlatButton.Style.NORMAL, Swarm::cancelUpload));
		}
		return progressY + ROW;
	}

	/** Rotation and mirror segments: one row when wide, two when narrow. Returns the y below them. */
	private int rotateAndMirror(int y) {
		List<Layout.Spec> rotations = new ArrayList<>();
		for (int r : new int[] {0, 90, 180, 270}) {
			rotations.add(spec(r + "\u00b0", () -> {
				rotation = r;
				l.refresh();
			}).selected(rotation == r).tip("Clockwise, applied after the mirror"));
		}
		int x = l.segments("Rotate", 40, rotations, 36, 12, l.x, y);

		String[][] mirrors = {{"none", "None"}, {"lr", "Left-right"}, {"fb", "Front-back"}};
		List<Layout.Spec> specs = new ArrayList<>();
		int mirrorW = 40;
		for (String[] m : mirrors) {
			mirrorW += l.font.width(m[1]) + 16 + 4;
			specs.add(spec(m[1], () -> {
				mirror = m[0];
				l.refresh();
			}).selected(mirror.equals(m[0])));
		}
		if (x + 12 + mirrorW <= l.x + l.w) {
			x += 12;
		} else {
			y += ROW + 4;
			x = l.x;
		}
		l.segments("Mirror", 40, specs, 0, 16, x, y);
		return y + ROW;
	}

	@Override
	boolean tick() {
		Upload upload = Swarm.upload;
		return upload != seenUpload || (upload == null ? null : upload.state) != seenState || materialLines() != seenMaterials;
	}

	@Override
	boolean mouseScrolled(double x, double y, int step) {
		if (x < listX || x >= listX + listW || y < listY || y >= listY + listH) return false;
		fileScroll += step * 2;
		l.refresh();
		return true;
	}

	// ---- actions ----

	private void withFile(Consumer<Path> action) {
		Path path = selectedPath();
		if (path == null) warn("Pick a schematic first.");
		else action.accept(path);
	}

	private void buildHere() {
		withFile(path -> {
			String x = value("build.x"), y = value("build.y"), z = value("build.z");
			int ox, oy, oz;
			if (x.isEmpty() && y.isEmpty() && z.isEmpty()) {
				BlockPos p = Minecraft.getInstance().player.blockPosition();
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

	/** {@code build preview}: the selected file with the rotation and mirror; a preview has no origin. */
	private void preview() {
		withFile(path -> {
			String command = "build preview " + Upload.fileName(path) + (rotation != 0 ? " rot=" + rotation : "")
				+ ("none".equals(mirror) ? "" : " mirror=" + mirror);
			Swarm.startUpload(path, () -> Swarm.order(command));
		});
	}

	private static String buildCommand(String name, int x, int y, int z, int rotation, String mirror) {
		return "build " + name + " " + x + " " + y + " " + z + (rotation != 0 ? " rot=" + rotation : "") + ("none".equals(mirror) ? "" : " mirror=" + mirror);
	}

	private void setEncoding(String encoding) {
		Swarm.config.encoding = encoding;
		Swarm.config.save();
		l.refresh();
	}

	// ---- files ----

	private static Path schematicsDir() {
		return FabricLoader.getInstance().getGameDir().resolve("schematics");
	}

	private @Nullable Path selectedPath() {
		return file == null ? null : schematicsDir().resolve(file);
	}

	/** The selected file's material lines: -1 before asking, 0 while waiting for the answer. */
	private int materialLines() {
		Path path = selectedPath();
		List<String> materials = path == null ? null : Swarm.materials.get(Upload.fileName(path));
		return materials == null ? -1 : materials.size();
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

	private static String size(long bytes) {
		if (bytes < 1024) return bytes + " bytes";
		if (bytes < 1024 * 1024) return String.format(Locale.ROOT, "%.1f KB", bytes / 1024.0);
		return String.format(Locale.ROOT, "%.2f MB", bytes / (1024.0 * 1024.0));
	}

	// ---- drawing ----

	@Override
	void extract(GuiGraphicsExtractor g) {
		Font font = l.font;
		List<String> list = files == null ? List.of() : files;
		Ui.framed(g, listX, listY, listW, listH, Ui.FIELD, Ui.CONTROL);
		if (list.isEmpty()) {
			g.text(font, Ui.fit(font, "No .litematic files", listW - 16), listX + 8, listY + 8, Ui.MUTED, false);
			g.text(font, Ui.fit(font, "Add them to .minecraft/schematics", listW - 16), listX + 8, listY + 20, Ui.FAINT, false);
		} else {
			int rows = (listH - 4) / FILE_ROW;
			Layout.scrollbar(g, listX + listW - 5, listY + 2, listH - 4, fileScroll, rows, list.size());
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
		extractUpload(g);
	}

	private void extractUpload(GuiGraphicsExtractor g) {
		Upload upload = Swarm.upload;
		if (upload == null || progressY < 0) return;
		boolean running = upload.state == Upload.State.RUNNING;
		int barW = l.w - (running ? 64 + l.gap : 0);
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
		g.text(l.font, Ui.fit(l.font, text, barW), l.x, progressY + 1, color, false);
		float fraction = upload.state == Upload.State.DONE ? 1 : upload.chunks == 0 ? 0 : upload.sent() / (float) upload.chunks;
		Ui.bar(g, l.x, progressY + 14, barW, 3, fraction, upload.state == Upload.State.FAILED ? Ui.BAD : Ui.ACCENT);
	}
}
