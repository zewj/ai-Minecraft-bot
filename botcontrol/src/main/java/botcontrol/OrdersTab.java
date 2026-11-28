package botcontrol;

import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.components.Tooltip;
import net.minecraft.core.BlockPos;
import net.minecraft.network.chat.Component;
import net.minecraft.world.level.block.ChestBlock;
import net.minecraft.world.phys.BlockHitResult;
import net.minecraft.world.phys.HitResult;

import java.util.List;

import static botcontrol.Layout.ROW;
import static botcontrol.Layout.isInt;
import static botcontrol.Layout.primary;
import static botcontrol.Layout.spec;
import static botcontrol.Layout.value;
import static botcontrol.Layout.warn;
import static botcontrol.Layout.withName;

/** A button for every command: movement, creative mode, go to, gathering and farming, clearing, supply chests. */
final class OrdersTab extends PanelTab {
	/** The creative setting last sent: auto, on or off. The bots start on auto. */
	private String creative = "auto";

	OrdersTab() {
		super("Orders");
	}

	@Override
	int init(int y) {
		int cx = l.x, cw = l.w, gap = l.gap;
		l.heading("Movement", cx, y);
		y = l.buttonRow(List.of(
			spec("Follow me", () -> Swarm.order("follow")),
			spec("Come here", () -> {
				BlockPos p = Minecraft.getInstance().player.blockPosition();
				Swarm.order("come " + p.getX() + " " + p.getY() + " " + p.getZ());
			}).tip("Walk to your exact position, even from far away"),
			spec("Give items", () -> Swarm.order("give")).tip("Bring you everything that isn't gear or food"),
			spec("Status", () -> Swarm.order("status")),
			spec("Stop", () -> Swarm.order("stop", true)).tip("Cancel the current job"),
			spec("Help", () -> Swarm.ask("help")).tip("The bots' command list, in the Log")), cx, y + 14, cw) + 4;
		y = l.fieldThenButtons("player", "player name", 100, List.of(
			spec("Follow player", () -> withName("player", name -> Swarm.order("follow " + name))),
			spec("Give to player", () -> withName("player", name -> Swarm.order("give " + name)))), y) + 12;

		l.heading("Mode", cx, y);
		l.segments("Creative", l.font.width("Creative") + 8, List.of(
			creative("auto", "Auto", "Use creative abilities only when the server puts the bot in creative mode"),
			creative("on", "On", "Always use creative abilities"),
			creative("off", "Off", "Never use creative abilities, even in creative mode")), 40, 16, cx, y + 14);
		y += 14 + ROW + 12;

		l.heading("Go to", cx, y);
		y = l.coords("goto", y + 14, "Point", "", primary("Go", this::sendGoto)
			.tip("Fill X Y Z, only X and Z, or only Y. Digs, pillars and bridges if needed.")) + 12;

		l.heading("Gather", cx, y);
		y += 14;
		Layout.Spec mine = primary("Mine", this::sendMine)
			.tip("Block ids separated by commas, or an alias: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone");
		Layout.Spec chop = spec("Chop trees", () -> Swarm.order("chop"));
		int countW = 80;
		int buttonsW = 64 + gap + 80;
		if (l.wide()) {
			int blocksW = cw - buttonsW - countW - 2 * gap;
			l.field("mine.blocks", cx, y, blocksW, "", "diamonds, logs, iron_ore...");
			smallField("mine.count", "", "count", "How many blocks. Blank: until the inventory is full", cx + blocksW + gap, y, countW);
			l.buttonRow(List.of(mine, chop), cx + blocksW + countW + 2 * gap, y, buttonsW);
			y += ROW;
		} else {
			l.field("mine.blocks", cx, y, cw, "", "diamonds, logs, iron_ore...");
			y += ROW + 4;
			smallField("mine.count", "", "count", "How many blocks. Blank: until the inventory is full", cx, y, countW);
			y = l.buttonRow(List.of(mine, chop), cx + countW + gap, y, cw - countW - gap);
		}
		y += 4;
		Layout.preset("farm.radius", "16");
		smallField("farm.radius", "R", "radius", "Farm radius in blocks around the bot", cx, y, countW);
		y = l.buttonRow(List.of(spec("Farm", this::sendFarm).tip("Harvest and replant the crops within the radius")),
			cx + countW + gap, y, l.wide() ? buttonsW : cw - countW - gap) + 12;

		l.heading("Clear area", cx, y);
		y = l.coords("clear1", y + 14, "From", "", null) + 4;
		y = l.coords("clear2", y, "To", "", primary("Clear", this::sendClear).tip("Dig out everything in the box between the two corners")) + 12;

		l.heading("Supply chests", cx, y);
		return l.buttonRow(List.of(
			spec("Add chest", () -> supply("add")).tip("The chest you are looking at, or where you stand"),
			spec("Remove chest", () -> supply("remove")).tip("The chest you are looking at, or where you stand"),
			spec("List", () -> Swarm.order("supply list")),
			spec("Clear all", () -> Swarm.order("supply clear"))), cx, y + 14, cw);
	}

	private Layout.Spec creative(String value, String label, String tooltip) {
		return spec(label, () -> {
			creative = value;
			Swarm.order("creative " + value);
			l.refresh();
		}).selected(creative.equals(value)).tip(tooltip);
	}

	private void smallField(String key, String prefix, String hint, String tooltip, int x, int y, int w) {
		l.field(key, x, y, w, prefix, hint).setTooltip(Tooltip.create(Component.literal(tooltip)));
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

	private void sendFarm() {
		String radius = value("farm.radius");
		if (radius.isEmpty()) Swarm.order("farm");
		else if (radius.matches("0*[1-9]\\d{0,2}")) Swarm.order("farm " + Integer.parseInt(radius));
		else warn("The farm radius must be a whole number from 1 to 999, or blank for the bots' default.");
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
	private static void supply(String verb) {
		Minecraft mc = Minecraft.getInstance();
		BlockPos pos = mc.player.blockPosition();
		if (mc.hitResult instanceof BlockHitResult hit && hit.getType() == HitResult.Type.BLOCK && mc.level != null
			&& mc.level.getBlockState(hit.getBlockPos()).getBlock() instanceof ChestBlock) {
			pos = hit.getBlockPos();
		}
		Swarm.order("supply " + verb + " " + pos.getX() + " " + pos.getY() + " " + pos.getZ());
	}
}
