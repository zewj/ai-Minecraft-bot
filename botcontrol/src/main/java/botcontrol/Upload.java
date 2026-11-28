package botcontrol;

import org.jspecify.annotations.Nullable;

import java.nio.file.Path;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.Base64;
import java.util.Locale;
import java.util.zip.CRC32;

/** One .litematic upload to one bot: {@code ub}, the chunks, then {@code ue} until the bot answers {@code up ok}. */
final class Upload {
	static final int MAX_SIZE = 4 << 20;
	/** How long to wait for an answer to {@code ub} (the bot answers {@code up ok} at once if it already has the file). */
	private static final long BEGIN_HOLD_MS = 2500;
	/** How long to wait for an answer to {@code ue} before giving up. */
	private static final long END_TIMEOUT_MS = 30_000;

	enum State { RUNNING, DONE, FAILED, CANCELLED }

	final String id, name, bot;
	final int size, chunks;
	private final byte[] data;
	private final boolean c14;
	private final int chunkSize;
	private final String crc;
	private final @Nullable Runnable then;
	private final ArrayDeque<Integer> pending = new ArrayDeque<>();
	private boolean begun, endDue = true;
	private long holdUntil, waitingSince;
	State state = State.RUNNING;
	String error = "";

	Upload(String bot, String name, byte[] data, boolean c14, @Nullable Runnable then) {
		this.id = newId();
		this.bot = bot;
		this.name = name;
		this.data = data;
		this.c14 = c14;
		this.then = then;
		this.size = data.length;
		this.chunkSize = c14 ? 392 : 168;
		this.chunks = (size + chunkSize - 1) / chunkSize;
		CRC32 crc32 = new CRC32();
		crc32.update(data);
		this.crc = String.format(Locale.ROOT, "%08x", crc32.getValue());
		for (int i = 0; i < chunks; i++) pending.add(i);
	}

	/** The name the bots store the file under: the base name without .litematic, only [A-Za-z0-9_.-], at most 48 characters. */
	static String fileName(Path file) {
		String base = file.getFileName().toString();
		if (base.toLowerCase(Locale.ROOT).endsWith(".litematic")) base = base.substring(0, base.length() - ".litematic".length());
		String clean = base.replaceAll("[^A-Za-z0-9_.-]", "_");
		if (clean.length() > 48) clean = clean.substring(0, 48);
		return clean.isEmpty() ? "schematic" : clean;
	}

	private static String newId() {
		SecureRandom random = new SecureRandom();
		String alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";
		StringBuilder id = new StringBuilder(6);
		for (int i = 0; i < 6; i++) id.append(alphabet.charAt(random.nextInt(alphabet.length())));
		return id.toString();
	}

	/** The next message to whisper (without the {@code @bc } prefix), or null if there is nothing to send right now. */
	@Nullable String next(long now) {
		if (state != State.RUNNING) return null;
		if (!begun) {
			begun = true;
			holdUntil = now + BEGIN_HOLD_MS;
			return "ub " + id + " " + name + " " + size + " " + chunks + " " + crc + " " + (c14 ? "c14" : "b64");
		}
		if (now < holdUntil) return null;
		Integer index = pending.poll();
		if (index != null) return "uc " + id + " " + index + " " + chunk(index);
		if (endDue) {
			endDue = false;
			waitingSince = now;
			return "ue " + id;
		}
		return null;
	}

	private String chunk(int index) {
		int off = index * chunkSize, len = Math.min(chunkSize, size - off);
		return c14 ? C14.encode(data, off, len) : Base64.getEncoder().encodeToString(Arrays.copyOfRange(data, off, off + len));
	}

	/** {@code up ok}: the bot saved the file. Returns the follow-up action (the build), if any. */
	@Nullable Runnable ok() {
		if (state != State.RUNNING) return null;
		state = State.DONE;
		pending.clear();
		return then;
	}

	/** {@code up need}: re-send the listed chunks, then {@code ue} again. */
	void need(String indices) {
		if (state != State.RUNNING) return;
		for (String part : indices.split("[,\\s]+")) {
			try {
				int index = Integer.parseInt(part);
				if (index >= 0 && index < chunks && !pending.contains(index)) pending.add(index);
			} catch (NumberFormatException ignored) {
				// a stray token, the bot asks again after the next ue
			}
		}
		endDue = true;
		waitingSince = 0;
	}

	void fail(String reason) {
		if (state != State.RUNNING) return;
		state = State.FAILED;
		error = reason;
	}

	void cancel() {
		if (state == State.RUNNING) state = State.CANCELLED;
	}

	/** True once {@code ue} went out and the bot has been quiet for too long. */
	boolean timedOut(long now) {
		return state == State.RUNNING && !endDue && waitingSince > 0 && pending.isEmpty() && now - waitingSince > END_TIMEOUT_MS;
	}

	/** Chunks the bot has been sent at least once, for the progress bar. */
	int sent() {
		return begun ? chunks - pending.size() : 0;
	}

	boolean waitingForBot() {
		return state == State.RUNNING && begun && pending.isEmpty() && !endDue;
	}
}
