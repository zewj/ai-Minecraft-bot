package botcontrol;

import com.mojang.authlib.GameProfile;
import net.minecraft.client.Minecraft;
import net.minecraft.client.multiplayer.ClientPacketListener;
import net.minecraft.client.multiplayer.ServerData;
import net.minecraft.network.chat.Component;
import net.minecraft.network.chat.PlayerChatMessage;
import org.jspecify.annotations.Nullable;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.io.IOException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.LocalTime;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Everything the mod knows about the bots, the paced outgoing message queue, and the parser for the bots' replies.
 * Used from the client thread only.
 */
final class Swarm {
	static final Logger LOG = LoggerFactory.getLogger("botcontrol");
	static final String TAG = "@bc ";
	/** Vanilla kicks for more than about one message a second; stay just under that. */
	private static final long GAP_MS = 1050;
	private static final int LOG_SIZE = 50;
	static final long TOAST_MS = 5000;
	private static final Pattern NAME = Pattern.compile("[A-Za-z0-9_]{1,16}");
	private static final Pattern PROGRESS = Pattern.compile("(\\d+)\\s*/\\s*(\\d+)");
	private static final Pattern PERCENT = Pattern.compile("(\\d+(?:\\.\\d+)?)\\s*%");
	/** "<Bot1> text": public chat that a server plugin re-sends as a system message. */
	private static final Pattern CHAT_LINE = Pattern.compile("^<([A-Za-z0-9_]{1,16})> (.*)$", Pattern.DOTALL);
	/** Words in whisper headers ("From Bot1:", "Bot1 whispers to you:") that are not the sender. */
	private static final Set<String> NOT_NAMES = Set.of("from", "to", "whisper", "whispers", "whispered", "you", "me", "msg", "pm", "dm", "tell", "says", "said", "private", "message");
	private static final List<String> TROUBLE = List.of("stuck", "missing", "not enough", "can't", "cannot", "failed", "no path", "unreachable", "error", "out of");
	private static final List<String> SUCCESS = List.of("done", "finished", "complete", "built");

	enum Kind { INFO, BOT, SUCCESS, WARN, ERROR }

	/** A log line; {@code count} is how many identical lines in a row it stands for. */
	record Entry(LocalTime time, @Nullable String bot, String text, Kind kind, int count) {
		/** The text with its repeat count, "stuck  x3". */
		String display() {
			return count > 1 ? text + "  x" + count : text;
		}
	}

	record Toast(long start, @Nullable String bot, String text, Kind kind) {}

	private record Out(@Nullable String bot, String text, @Nullable Runnable onSent) {}

	/** A bot and its latest {@code st} line. */
	static final class Bot {
		final String name;
		String mode = "";
		/** Game mode (survival, creative, ...) and navigation state (ok, stuck, flying); empty when the line has none. */
		String gm = "", nav = "";
		/** The behaviour the bot uses (creative or survival); differs from {@code gm} when forced with "creative on|off". */
		String beh = "";
		/** Blocks per minute and seconds left of the current job, or -1 while the job can't measure them. */
		int bpm = -1, eta = -1;
		int hp = -1, food = -1;
		String pos = "", activity = "";
		/** Job progress from 0 to 1, or -1 when the status line has none. */
		float progress = -1;
		/** The progress as the status line wrote it ("12/400" or "30%"), or empty. */
		String progressText = "";
		long lastStatus;

		Bot(String name) {
			this.name = name;
		}

		boolean busy() {
			return !mode.isEmpty() && !mode.equals("idle");
		}

		/** Creative behaviour: what {@code beh} says, else the game mode (older bots send no {@code beh}). */
		boolean creative() {
			return beh.isEmpty() ? gm.equals("creative") : beh.equals("creative");
		}

		/** Whether the status line says anything about creative or survival. */
		boolean knowsBehaviour() {
			return !beh.isEmpty() || !gm.isEmpty();
		}

		/** True when the behaviour was forced against the game mode ("creative on" in survival, "creative off" in creative). */
		boolean forced() {
			return !beh.isEmpty() && !gm.isEmpty() && beh.equals("creative") != gm.equals("creative");
		}

		boolean stuck() {
			return nav.equals("stuck");
		}

		boolean flying() {
			return nav.equals("flying");
		}

		boolean inTrouble() {
			String lower = activity.toLowerCase(Locale.ROOT);
			return (hp >= 0 && hp <= 6) || mode.equals("flee") || stuck() || TROUBLE.stream().anyMatch(lower::contains);
		}
	}

	static final Map<String, Bot> bots = new LinkedHashMap<>();
	static @Nullable String role, leader;
	static @Nullable List<String> authorized, botFiles;
	/** Material lists by schematic name, gathered from the {@code msg} replies to {@code materials}. */
	static final Map<String, List<String>> materials = new HashMap<>();
	static final ArrayDeque<Entry> log = new ArrayDeque<>();
	static final List<Toast> toasts = new ArrayList<>();
	/** True: commands go to every bot. False: to {@link #selected}, which is then never empty. */
	static boolean allBots = true;
	static final Set<String> selected = new LinkedHashSet<>();
	/** Bumped when the bot list or the role changes, so open screens rebuild. */
	static int version;
	static @Nullable Upload upload;
	static Config config = new Config();

	private static final ArrayDeque<Out> queue = new ArrayDeque<>();
	/** Status polls; only sent when nothing else is waiting. */
	private static final ArrayDeque<Out> background = new ArrayDeque<>();
	/** Public messages we sent recently, so their echo can be hidden. */
	private static final Map<String, Long> recentPublic = new HashMap<>();
	private static long lastSent, lastPanelPoll, lastFallbackPoll;
	private static String server = "";
	private static @Nullable String materialsFile, materialsBot;
	private static long materialsUntil;

	private Swarm() {}

	static void init() {
		config = Config.load();
	}

	// ---- session ----

	static void join(Minecraft mc) {
		reset();
		ServerData data = mc.getCurrentServer();
		server = data != null ? data.ip.toLowerCase(Locale.ROOT) : "singleplayer";
		for (String name : config.bots(server)) bots.put(name, new Bot(name));
		version++;
	}

	static void reset() {
		queue.clear();
		background.clear();
		recentPublic.clear();
		if (upload != null) upload.cancel();
		upload = null;
		bots.clear();
		role = leader = null;
		authorized = botFiles = null;
		materials.clear();
		materialsFile = materialsBot = null;
		toasts.clear();
		allBots = true;
		selected.clear();
		lastPanelPoll = lastFallbackPoll = 0;
		version++;
	}

	static boolean isOwner() {
		return "owner".equals(role);
	}

	static List<String> names() {
		return new ArrayList<>(bots.keySet());
	}

	static @Nullable Bot find(@Nullable String name) {
		if (name == null) return null;
		Bot bot = bots.get(name);
		if (bot != null) return bot;
		for (Bot b : bots.values()) if (b.name.equalsIgnoreCase(name)) return b;
		return null;
	}

	private static void saveBots() {
		config.servers.put(server, names());
		config.save();
	}

	// ---- selection ----

	static void selectAll() {
		allBots = true;
		selected.clear();
	}

	static void toggle(String name) {
		if (allBots) {
			allBots = false;
			selected.clear();
			selected.add(name);
		} else if (!selected.remove(name)) {
			selected.add(name);
		} else if (selected.isEmpty()) {
			allBots = true;
		}
	}

	static boolean isSelected(String name) {
		return !allBots && selected.contains(name);
	}

	/** Where commands go, for the panel's header. */
	static String targetLabel() {
		if (!allBots) return String.join(", ", selected);
		int n = bots.size();
		if (n == 0) return "All bots (public chat)";
		return n <= 4 ? "All " + n + " bots" : "All " + n + " bots (public chat)";
	}

	/** The bot for one-bot jobs (uploads, schematics, auth): the first selected one, else the leader, else any. */
	static @Nullable String primaryBot() {
		if (!allBots && !selected.isEmpty()) return selected.iterator().next();
		if (find(leader) != null) return find(leader).name;
		return bots.isEmpty() ? null : bots.keySet().iterator().next();
	}

	// ---- sending ----

	/**
	 * Sends a command to the picked bots. "All bots" whispers each known bot when there are at most four (so the
	 * replies come back as {@code @bc} lines), else uses one public {@code !command}.
	 */
	static void order(String command) {
		order(command, false);
	}

	/** {@code urgent}: jump the queue (Stop). */
	static void order(String command, boolean urgent) {
		List<Out> out = new ArrayList<>();
		if (!allBots) {
			for (String name : bots.keySet()) if (selected.contains(name)) out.add(new Out(name, TAG + command, null));
		} else if (!bots.isEmpty() && bots.size() <= 4) {
			for (String name : bots.keySet()) out.add(new Out(name, TAG + command, null));
		} else {
			out.add(new Out(null, "!" + command, null));
		}
		if (urgent) {
			for (int i = out.size() - 1; i >= 0; i--) queue.addFirst(out.get(i));
		} else {
			queue.addAll(out);
		}
		log(null, command + "  \u2192  " + targetLabel(), Kind.INFO);
	}

	/** Sends a command that one bot answers for the whole swarm. */
	static void ask(String command) {
		String bot = primaryBot();
		queue.add(bot == null ? new Out(null, "!" + command, null) : new Out(bot, TAG + command, null));
		log(null, command + "  \u2192  " + (bot == null ? "all bots (public chat)" : bot), Kind.INFO);
	}

	/** Public {@code !bots}: the leader whispers back the names and our role. */
	static void findBots() {
		queue.add(new Out(null, "!bots", null));
	}

	static void requestMaterials(String file) {
		String bot = primaryBot();
		if (bot == null) {
			queue.add(new Out(null, "!materials " + file, null));
			return;
		}
		queue.add(new Out(bot, TAG + "materials " + file, () -> {
			materialsFile = file;
			materialsBot = bot;
			materialsUntil = System.currentTimeMillis() + 10_000;
			materials.put(file, new ArrayList<>());
		}));
	}

	/** Messages still waiting to go out, for the panel. */
	static int pending() {
		return queue.size();
	}

	/** Called for every chat message or command the client sends, ours or the player's, to keep the pace. */
	static void noteSent() {
		lastSent = System.currentTimeMillis();
	}

	/** Asks every bot for a status line when the panel opens (at most every 20 s). */
	static void pollOnOpen() {
		long now = System.currentTimeMillis();
		if (now - lastPanelPoll < 20_000) return;
		lastPanelPoll = now;
		background.clear();
		for (String name : bots.keySet()) background.add(new Out(name, TAG + "status", null));
	}

	/** Bots push their status while they work; poll the ones that went quiet. */
	private static void fallbackPoll(long now) {
		if (now - lastFallbackPoll < 60_000) return;
		lastFallbackPoll = now;
		for (Bot bot : bots.values()) {
			if (bot.busy() && now - bot.lastStatus > 60_000) background.add(new Out(bot.name, TAG + "status", null));
		}
	}

	static void tick(Minecraft mc) {
		ClientPacketListener connection = mc.getConnection();
		if (connection == null || mc.player == null) return;
		long now = System.currentTimeMillis();
		toasts.removeIf(t -> now - t.start() > TOAST_MS);
		recentPublic.values().removeIf(t -> now - t > 15_000);
		if (upload != null && upload.timedOut(now)) {
			upload.fail("no answer from " + upload.bot);
			log(null, "Upload of " + upload.name + " failed: no answer from " + upload.bot, Kind.ERROR);
			toast(null, "Upload failed: " + upload.name, Kind.ERROR);
		}
		fallbackPoll(now);
		if (now - lastSent < GAP_MS) return;

		Out out = queue.poll();
		if (out == null && upload != null) {
			String message = upload.next(now);
			if (message != null) out = new Out(upload.bot, TAG + message, null);
		}
		if (out == null) out = background.poll();
		if (out == null) return;
		lastSent = now;
		if (out.bot() == null) {
			recentPublic.put(out.text(), now);
			connection.sendChat(out.text());
		} else {
			connection.sendCommand("msg " + out.bot() + " " + out.text());
		}
		if (out.onSent() != null) out.onSent().run();
	}

	// ---- uploads ----

	/** Starts uploading a .litematic to the first picked bot; {@code then} runs once the bot has the file. */
	static void startUpload(Path file, @Nullable Runnable then) {
		if (upload != null && upload.state == Upload.State.RUNNING) {
			log(null, "An upload is already running. Cancel it first.", Kind.WARN);
			return;
		}
		String bot = primaryBot();
		if (bot == null) {
			log(null, "No bots known yet. Use Find bots on the Bots page.", Kind.WARN);
			return;
		}
		byte[] data;
		try {
			if (Files.size(file) > Upload.MAX_SIZE) {
				log(null, file.getFileName() + " is larger than 4 MiB.", Kind.ERROR);
				return;
			}
			data = Files.readAllBytes(file);
		} catch (IOException e) {
			log(null, "Could not read " + file.getFileName() + ": " + e.getMessage(), Kind.ERROR);
			return;
		}
		if (data.length == 0) {
			log(null, file.getFileName() + " is empty.", Kind.ERROR);
			return;
		}
		upload = new Upload(bot, Upload.fileName(file), data, !"b64".equals(config.encoding), then);
		log(null, "Uploading " + upload.name + " to " + bot + " (" + upload.chunks + " chunks)", Kind.INFO);
	}

	static void cancelUpload() {
		if (upload != null && upload.state == Upload.State.RUNNING) {
			upload.cancel();
			log(null, "Upload of " + upload.name + " cancelled", Kind.INFO);
		}
	}

	// ---- log ----

	static void log(@Nullable String bot, String text, Kind kind) {
		log.addLast(new Entry(LocalTime.now(), bot, text, kind, 1));
		while (log.size() > LOG_SIZE) log.removeFirst();
	}

	static void toast(@Nullable String bot, String text, Kind kind) {
		toasts.add(new Toast(System.currentTimeMillis(), bot, text, kind));
		while (toasts.size() > 4) toasts.removeFirst();
	}

	/** Whether a bot's message deserves a toast: trouble, or a finished job. */
	private static @Nullable Kind classify(String text) {
		String lower = text.toLowerCase(Locale.ROOT);
		if (TROUBLE.stream().anyMatch(lower::contains)) return Kind.WARN;
		if (SUCCESS.stream().anyMatch(lower::contains)) return Kind.SUCCESS;
		return null;
	}

	// ---- receiving ----

	private static String selfName() {
		Minecraft mc = Minecraft.getInstance();
		return mc.player != null ? mc.player.getGameProfile().name() : "";
	}

	/** ClientReceiveMessageEvents.ALLOW_CHAT: false hides the message. */
	static boolean allowChat(Component message, @Nullable PlayerChatMessage signed, @Nullable GameProfile sender) {
		if (sender == null) return allowGame(message, false);
		String text = signed != null ? signed.signedContent() : message.getString();
		if (!text.contains(TAG) && message.getString().contains(TAG)) text = message.getString();
		int at = text.indexOf(TAG);
		String from = sender.name();
		if (from.equalsIgnoreCase(selfName())) {
			// Our own whisper echoed back ("You whisper to Bot1: @bc ..."), or our own public !command.
			return at < 0 && !recentPublic.containsKey(text.strip());
		}
		if (at >= 0) {
			reply(from, text.substring(at));
			return false;
		}
		Bot bot = find(from);
		if (bot != null) {
			botSaid(bot.name, text);
			return false;
		}
		return true;
	}

	/** ClientReceiveMessageEvents.ALLOW_GAME: whispers from server plugins arrive as system messages. */
	static boolean allowGame(Component message, boolean overlay) {
		if (overlay) return true;
		String text = message.getString();
		int at = text.indexOf(TAG);
		if (at < 0) {
			Matcher line = CHAT_LINE.matcher(text);
			if (!line.matches()) return true;
			Bot bot = find(line.group(1));
			if (bot != null) {
				botSaid(bot.name, line.group(2));
				return false;
			}
			return !(line.group(1).equalsIgnoreCase(selfName()) && recentPublic.containsKey(line.group(2).strip()));
		}
		String head = text.substring(0, at);
		if (!outgoing(head)) reply(sender(head), text.substring(at));
		return false;
	}

	/** A bot's plain chat line or {@code msg} reply. The same line again right after it only bumps that entry's count. */
	private static void botSaid(@Nullable String bot, String text) {
		Entry last = log.peekLast();
		if (last != null && last.kind() == Kind.BOT && Objects.equals(last.bot(), bot) && last.text().equals(text)) {
			log.removeLast();
			log.addLast(new Entry(LocalTime.now(), bot, text, Kind.BOT, last.count() + 1));
		} else {
			log(bot, text, Kind.BOT);
		}
		Kind kind = classify(text);
		if (kind != null && toasts.stream().noneMatch(t -> Objects.equals(t.bot(), bot) && t.text().equals(text))) toast(bot, text, kind);
	}

	/** True for our own whisper echoed by a plugin: "[me -> Bot1] ...", "You whisper to Bot1: ...", "To Bot1: ...". */
	private static boolean outgoing(String head) {
		int arrow = head.indexOf("->");
		if (arrow >= 0) {
			List<String> left = names(head.substring(0, arrow));
			if (left.isEmpty()) return false;
			String name = left.getLast();
			return name.equalsIgnoreCase("me") || name.equalsIgnoreCase("you") || name.equalsIgnoreCase(selfName());
		}
		String lower = head.strip().toLowerCase(Locale.ROOT);
		return lower.startsWith("you ") || lower.startsWith("to ") || lower.startsWith("[to ") || lower.startsWith("(to ");
	}

	/** The sender named in a whisper header, preferring a known bot. */
	private static @Nullable String sender(String head) {
		int arrow = head.indexOf("->");
		List<String> names = names(arrow >= 0 ? head.substring(0, arrow) : head);
		for (String name : names) {
			Bot bot = find(name);
			if (bot != null) return bot.name;
		}
		if (arrow >= 0) return names.isEmpty() ? null : names.getLast();
		for (String name : names) if (!NOT_NAMES.contains(name.toLowerCase(Locale.ROOT))) return name;
		return null;
	}

	private static List<String> names(String text) {
		List<String> out = new ArrayList<>();
		Matcher m = NAME.matcher(text);
		while (m.find()) out.add(m.group());
		return out;
	}

	private static List<String> list(String csv) {
		return Arrays.stream(csv.split(",")).map(String::strip).filter(s -> !s.isEmpty()).toList();
	}

	/** Handles one {@code @bc ...} reply from a bot. */
	private static void reply(@Nullable String from, String payload) {
		String[] words = payload.substring(TAG.length()).strip().split("\\s+", 2);
		String rest = words.length > 1 ? words[1].strip() : "";
		switch (words[0]) {
			case "bots" -> bots(from, rest);
			case "st" -> status(rest);
			case "msg" -> message(from, rest);
			case "schem" -> {
				botFiles = list(rest);
				log(from, botFiles.isEmpty() ? "The bots have no schematics" : "Schematics: " + String.join(", ", botFiles), Kind.BOT);
			}
			case "auth" -> {
				authorized = list(rest);
				log(from, authorized.isEmpty() ? "Nobody else is authorized" : "Authorized: " + String.join(", ", authorized), Kind.BOT);
			}
			case "up" -> upload(rest);
			default -> { } // unknown reply types stay hidden
		}
	}

	private static void bots(@Nullable String from, String rest) {
		Map<String, String> fields = new HashMap<>();
		for (String word : rest.split("\\s+")) {
			int eq = word.indexOf('=');
			if (eq > 0) fields.put(word.substring(0, eq), word.substring(eq + 1));
		}
		if (!fields.containsKey("role")) return;
		String oldRole = role;
		role = fields.get("role");
		Map<String, Bot> old = new HashMap<>(bots);
		bots.clear();
		for (String name : list(fields.getOrDefault("names", ""))) {
			if (NAME.matcher(name).matches()) bots.put(name, old.getOrDefault(name, new Bot(name)));
		}
		if (from != null && find(from) != null) leader = find(from).name;
		selected.retainAll(bots.keySet());
		if (selected.isEmpty()) allBots = true;
		saveBots();
		version++;
		if (!old.keySet().equals(bots.keySet()) || !role.equals(oldRole)) {
			log(from, bots.size() + (bots.size() == 1 ? " bot: " : " bots: ") + String.join(", ", bots.keySet()) + " (you are " + role + ")", Kind.INFO);
		}
	}

	private static void status(String rest) {
		int bar = rest.indexOf(" | ");
		String head = bar >= 0 ? rest.substring(0, bar) : rest;
		String activity = bar >= 0 ? rest.substring(bar + 3).strip() : "";
		String[] words = head.strip().split("\\s+");
		if (words.length == 0 || !NAME.matcher(words[0]).matches()) return;
		Bot bot = find(words[0]);
		if (bot == null) {
			bot = new Bot(words[0]);
			bots.put(bot.name, bot);
			saveBots();
			version++;
		}
		// gm, beh, nav, bpm and eta are optional, and older bots send none of them: a line without them clears them.
		bot.gm = "";
		bot.beh = "";
		bot.nav = "";
		bot.bpm = -1;
		bot.eta = -1;
		for (int i = 1; i < words.length; i++) {
			int eq = words[i].indexOf('=');
			if (eq <= 0) continue;
			String value = words[i].substring(eq + 1);
			switch (words[i].substring(0, eq)) {
				case "mode" -> bot.mode = value;
				case "gm" -> bot.gm = value.toLowerCase(Locale.ROOT);
				case "nav" -> bot.nav = value.toLowerCase(Locale.ROOT);
				case "beh" -> bot.beh = value.toLowerCase(Locale.ROOT);
				case "bpm" -> bot.bpm = Math.max(-1, parseInt(value));
				case "eta" -> bot.eta = Math.max(-1, parseInt(value));
				case "hp" -> bot.hp = parseInt(value);
				case "food" -> bot.food = parseInt(value);
				case "pos" -> bot.pos = value.replace(",", ", ");
				default -> { }
			}
		}
		bot.activity = activity;
		progress(bot, activity);
		bot.lastStatus = System.currentTimeMillis();
	}

	/** The first "N/M" in a status text as a fraction, else the first "N%", else -1 and no text. */
	private static void progress(Bot bot, String text) {
		bot.progress = -1;
		bot.progressText = "";
		Matcher m = PROGRESS.matcher(text);
		if (m.find()) {
			try {
				double total = Double.parseDouble(m.group(2));
				if (total > 0) {
					bot.progress = (float) Math.clamp(Double.parseDouble(m.group(1)) / total, 0, 1);
					bot.progressText = m.group(1) + "/" + m.group(2);
					return;
				}
			} catch (NumberFormatException ignored) {
				// too many digits; fall through
			}
		}
		m = PERCENT.matcher(text);
		if (m.find()) {
			bot.progress = (float) Math.clamp(Double.parseDouble(m.group(1)) / 100, 0, 1);
			bot.progressText = m.group(1) + "%";
		}
	}

	private static int parseInt(String value) {
		try {
			return (int) Math.round(Double.parseDouble(value));
		} catch (NumberFormatException e) {
			return -1;
		}
	}

	private static void message(@Nullable String from, String text) {
		long now = System.currentTimeMillis();
		if (materialsFile != null && now < materialsUntil && (from == null || from.equalsIgnoreCase(materialsBot))) {
			materials.computeIfAbsent(materialsFile, k -> new ArrayList<>()).add(text);
		}
		botSaid(from, text);
	}

	private static void upload(String rest) {
		String[] words = rest.split("\\s+", 3);
		Upload current = upload;
		if (words.length < 2 || current == null || current.state != Upload.State.RUNNING || !current.id.equals(words[1])) return;
		String detail = words.length > 2 ? words[2] : "";
		switch (words[0]) {
			case "ok" -> {
				Runnable then = current.ok();
				log(current.bot, "Uploaded " + current.name, Kind.SUCCESS);
				toast(current.bot, "Uploaded " + current.name, Kind.SUCCESS);
				if (then != null) then.run();
			}
			case "need" -> current.need(detail);
			case "err" -> {
				current.fail(detail.isEmpty() ? "rejected" : detail);
				log(current.bot, "Upload of " + current.name + " failed: " + current.error, Kind.ERROR);
				toast(current.bot, "Upload failed: " + current.error, Kind.ERROR);
			}
			default -> { }
		}
	}
}
