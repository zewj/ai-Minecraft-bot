package botcontrol;

import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.components.Tooltip;
import net.minecraft.core.BlockPos;
import net.minecraft.network.chat.Component;
import net.minecraft.world.level.block.ChestBlock;
import net.minecraft.world.phys.BlockHitResult;
import net.minecraft.world.phys.HitResult;

import java.util.List;
import java.util.Locale;

import static botcontrol.Layout.ROW;
import static botcontrol.Layout.isInt;
import static botcontrol.Layout.primary;
import static botcontrol.Layout.spec;
import static botcontrol.Layout.value;
import static botcontrol.Layout.warn;
import static botcontrol.Layout.withName;

/**
 * A button for every command, grouped: movement and home, creative mode, go to, mining, gathering and farming, items
 * and supply chests, combat, clearing.
 */
final class OrdersTab extends PanelTab {
	private static final String GUARD_TIP = "Guard your spot (or the bot's, if it can't see you): fight mobs that come within the radius, until the next order";
	private static final String CRAFT_TIP = "Craft the item, making intermediates and fetching ingredients from the supply chests. Blank count: one";
	private static final String SMELT_TIP = "Smelt everything smeltable the bots carry, in a nearby furnace (placed if there is none)";

	/** The creative setting last sent: auto, on or off. The bots start on auto. */
	private String creative = "auto";
	/** The mine pattern for Mine here: branch or strip. */
	private String pattern = "branch";

	OrdersTab() {
		super("Orders");
	}

	@Override
	int init(int y) {
		int cx = l.x, cw = l.w, gap = l.gap;
		l.heading("Movement", cx, y);
		y = l.buttonRow(List.of(
			spec("Follow me", () -> Swarm.order("follow")),
			spec("Come here", () -> Swarm.order("come " + here())).tip("Walk to your exact position, even from far away"),
			spec("Home", () -> Swarm.order("home")).tip("Walk to the home set with Set home"),
			spec("Set home", () -> Swarm.order("sethome " + here())).tip("Make your position the bots' home"),
			spec("Status", () -> Swarm.order("status")),
			spec("Stop", () -> Swarm.order("stop", true)).tip("Cancel the current job"),
			spec("Help", () -> Swarm.ask("help")).tip("The bots' command list, in the Log")), cx, y + 14, cw) + 4;
		y = l.fieldThenButtons("player", "player name", 100, List.of(
			spec("Follow", () -> withName("player", name -> Swarm.order("follow " + name))).tip("Follow the player"),
			spec("Go to", () -> withName("player", name -> Swarm.order("goto player " + name)))
				.tip("Walk to where the player is now, without following them"),
			spec("Give to", () -> withName("player", name -> Swarm.order("give " + name)))
				.tip("Bring the player everything that isn't gear or food")), y) + 12;

		l.heading("Mode", cx, y);
		l.segments("Creative", l.font.width("Creative") + 8, List.of(
			creative("auto", "Auto", "Use creative abilities only when the server puts the bot in creative mode"),
			creative("on", "On", "Always use creative abilities"),
			creative("off", "Off", "Never use creative abilities, even in creative mode")), 40, 16, cx, y + 14);
		y += 14 + ROW + 12;

		l.heading("Go to", cx, y);
		y = l.coords("goto", y + 14, "Point", "", primary("Go", this::sendGoto)
			.tip("Fill X Y Z, only X and Z, or only Y. Digs, pillars and bridges if needed.")) + 12;

		int countW = 80;
		// Buttons beside a count or radius field: two buttons wide when the column is wide, else the rest of the row.
		int sideW = l.wide() ? 64 + gap + 80 : cw - countW - gap;
		y = mining(y, countW, sideW) + 12;

		l.heading("Gather", cx, y);
		y += 14;
		Layout.preset("farm.radius", "16");
		smallField("farm.radius", "R", "radius", "Farm radius in blocks around the bot", cx, y, countW);
		y = l.buttonRow(List.of(
			spec("Farm", this::sendFarm).tip("Harvest and replant the crops within the radius"),
			spec("Chop trees", () -> Swarm.order("chop"))), cx + countW + gap, y, sideW) + 12;

		y = items(y, countW) + 12;

		l.heading("Supply chests", cx, y);
		y = l.buttonRow(List.of(
			spec("Add chest", () -> supply("add")).tip("The chest you are looking at, or where you stand"),
			spec("Remove chest", () -> supply("remove")).tip("The chest you are looking at, or where you stand"),
			spec("List", () -> Swarm.order("supply list")),
			spec("Clear all", () -> Swarm.order("supply clear"))), cx, y + 14, cw) + 12;

		l.heading("Combat", cx, y);
		y += 14;
		smallField("guard.radius", "R", "radius", "Guard radius in blocks, 2 to 32. Blank: the bots' default (12)", cx, y, countW);
		y = l.buttonRow(List.of(spec("Guard", this::sendGuard).tip(GUARD_TIP)), cx + countW + gap, y, sideW) + 12;

		l.heading("Clear area", cx, y);
		y = l.coords("clear1", y + 14, "From", "", null) + 4;
		return l.coords("clear2", y, "To", "", primary("Clear", this::sendClear).tip("Dig out everything in the box between the two corners"));
	}

	/** Mine by block; a branch or strip mine from the player's spot; a staircase to a Y level. Returns the y below it. */
	private int mining(int y, int countW, int sideW) {
		int cx = l.x, cw = l.w, gap = l.gap;
		l.heading("Mining", cx, y);
		y += 14;
		Layout.Spec mine = primary("Mine", this::sendMine)
			.tip("Block ids separated by commas, or an alias: logs, ores, diamonds, iron, coal, gold, redstone, lapis, emerald, copper, quartz, debris, stone");
		if (l.wide()) {
			int blocksW = cw - 64 - countW - 2 * gap;
			l.field("mine.blocks", cx, y, blocksW, "", "diamonds, logs, iron_ore...");
			smallField("mine.count", "", "count", "How many blocks. Blank: until the inventory is full", cx + blocksW + gap, y, countW);
			l.place(mine, cx + blocksW + countW + 2 * gap, y, 64);
			y += ROW;
		} else {
			l.field("mine.blocks", cx, y, cw, "", "diamonds, logs, iron_ore...");
			y += ROW + 4;
			smallField("mine.count", "", "count", "How many blocks. Blank: until the inventory is full", cx, y, countW);
			y = l.buttonRow(List.of(mine), cx + countW + gap, y, sideW);
		}
		y += 4;

		Layout.Spec here = spec("Mine here", this::sendMineHere)
			.tip("Start a " + pattern + " mine at your position, heading the way you face");
		Layout.Spec stairs = spec("Dig stairs", this::sendStairs).tip("Dig a staircase from the bot to this Y level");
		int hereW = l.natural(List.of(here));
		int stairsW = countW + gap + l.natural(List.of(stairs));
		int hereX = l.segments("Pattern", l.font.width("Pattern") + 8, List.of(
			pattern("branch", "Branch", "A main tunnel with side branches every few blocks"),
			pattern("strip", "Strip", "Parallel tunnels closer together: finds more ores, digs more stone")), 40, 16, cx, y) - 4 + gap;
		if (hereX + hereW > cx + cw) {
			// Too narrow for the button after the toggles: it gets its own row.
			y = l.buttonRow(List.of(here), cx, y + ROW + 4, cw);
		} else {
			l.place(here, hereX, y, hereW);
			if (hereX + hereW + 2 * gap + stairsW <= cx + cw) {
				stairsRow(stairs, cx + cw - stairsW, y, countW, stairsW);
				return y + ROW;
			}
			y += ROW;
		}
		stairsRow(stairs, cx, y + 4, countW, l.wide() ? stairsW : cw);
		return y + 4 + ROW;
	}

	private void stairsRow(Layout.Spec stairs, int x, int y, int countW, int w) {
		smallField("stairs.y", "Y", "level", "The Y level the staircase ends at, -64 to 320", x, y, countW);
		l.place(stairs, x + countW + l.gap, y, w - countW - l.gap);
	}

	/** Deposits, sorting, smelting and giving, then an item and a count for withdraw and craft. Returns the y below it. */
	private int items(int y, int countW) {
		int cx = l.x, cw = l.w, gap = l.gap;
		l.heading("Items", cx, y);
		y = l.buttonRow(List.of(
			spec("Deposit loot", () -> Swarm.order("deposit")).tip("Put everything that isn't gear or food in the supply chests"),
			spec("Deposit all", () -> Swarm.order("deposit all")).tip("Put everything in the supply chests, gear and food too"),
			spec("Keep gear, food", () -> Swarm.order("deposit all except gear,food"))
				.tip("Deposit everything except tools, weapons, armor and food"),
			spec("Sort", () -> Swarm.order("sort")).tip("Tidy the bots' inventories"),
			spec("Smelt all", () -> Swarm.order("smelt")).tip(SMELT_TIP),
			spec("Give items", () -> Swarm.order("give")).tip("Bring you everything that isn't gear or food")), cx, y + 14, cw) + 4;

		List<Layout.Spec> buttons = List.of(
			spec("Withdraw", () -> sendItem("withdraw")).tip("Take the item from the supply chests. Blank count: as much as fits"),
			spec("Craft", () -> sendItem("craft")).tip(CRAFT_TIP),
			spec("Smelt", () -> sendItem("smelt")).tip("Smelt this item in a nearby furnace, smoker or blast furnace. Blank count: all of it"));
		int buttonsW = buttons.size() * l.natural(buttons) + (buttons.size() - 1) * gap;
		String hint = "item, e.g. torch";
		String countTip = "How many. Blank: as much as fits for Withdraw, one for Craft, all for Smelt";
		if (l.wide()) {
			int itemW = cw - countW - buttonsW - 2 * gap;
			l.field("item.name", cx, y, itemW, "", hint);
			smallField("item.count", "", "count", countTip, cx + itemW + gap, y, countW);
			return l.buttonRow(buttons, cx + itemW + countW + 2 * gap, y, buttonsW);
		}
		l.field("item.name", cx, y, cw, "", hint);
		y += ROW + 4;
		smallField("item.count", "", "count", countTip, cx, y, countW);
		return l.buttonRow(buttons, cx + countW + gap, y, cw - countW - gap);
	}

	private Layout.Spec creative(String value, String label, String tooltip) {
		return spec(label, () -> {
			creative = value;
			Swarm.order("creative " + value);
			l.refresh();
		}).selected(creative.equals(value)).tip(tooltip);
	}

	private Layout.Spec pattern(String value, String label, String tooltip) {
		return spec(label, () -> {
			pattern = value;
			l.refresh();
		}).selected(pattern.equals(value)).tip(tooltip);
	}

	private void smallField(String key, String prefix, String hint, String tooltip, int x, int y, int w) {
		l.field(key, x, y, w, prefix, hint).setTooltip(Tooltip.create(Component.literal(tooltip)));
	}

	/** The player's block position as "x y z". */
	private static String here() {
		BlockPos p = Minecraft.getInstance().player.blockPosition();
		return p.getX() + " " + p.getY() + " " + p.getZ();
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

	/** The player's spot and facing, so the mine starts where they stand rather than where the bot happens to be. */
	private void sendMineHere() {
		String facing = Minecraft.getInstance().player.getDirection().getName().toLowerCase(Locale.ROOT);
		Swarm.order("mine here " + pattern + " " + here() + " " + facing);
	}

	private void sendStairs() {
		String level = value("stairs.y");
		if (isInt(level) && Integer.parseInt(level) >= -64 && Integer.parseInt(level) <= 320) {
			Swarm.order("mine stairs y=" + Integer.parseInt(level));
		} else {
			warn("Type the Y level the stairs end at, from -64 to 320.");
		}
	}

	private void sendFarm() {
		String radius = value("farm.radius");
		if (radius.isEmpty()) Swarm.order("farm");
		else if (radius.matches("0*[1-9]\\d{0,2}")) Swarm.order("farm " + Integer.parseInt(radius));
		else warn("The farm radius must be a whole number from 1 to 999, or blank for the bots' default.");
	}

	private void sendGuard() {
		String radius = value("guard.radius");
		if (radius.isEmpty()) {
			Swarm.order("guard");
		} else if (radius.matches("\\d{1,2}") && Integer.parseInt(radius) >= 2 && Integer.parseInt(radius) <= 32) {
			Swarm.order("guard " + Integer.parseInt(radius));
		} else {
			warn("The guard radius must be a whole number from 2 to 32, or blank for the bots' default.");
		}
	}

	/** withdraw or craft with the item and count fields. */
	private void sendItem(String verb) {
		String item = value("item.name").toLowerCase(Locale.ROOT).replace(' ', '_');
		String count = value("item.count");
		if (!item.matches("(minecraft:)?[a-z0-9_]{1,64}")) {
			warn("Type an item id, for example torch or oak_planks.");
		} else if (!count.isEmpty() && !count.matches("0*[1-9]\\d{0,3}")) {
			warn("The count must be a whole number, or blank.");
		} else {
			Swarm.order(verb + " " + item + (count.isEmpty() ? "" : " " + Integer.parseInt(count)));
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
