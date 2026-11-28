package botcontrol;

import com.google.gson.Gson;
import com.google.gson.GsonBuilder;
import com.google.gson.JsonParseException;
import net.fabricmc.loader.api.FabricLoader;

import java.io.IOException;
import java.io.Reader;
import java.nio.file.Files;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

/** config/botcontrol.json: the bot names seen on each server, and a few settings. */
final class Config {
	private static final Gson GSON = new GsonBuilder().setPrettyPrinting().create();

	/** Upload encoding, "c14" or "b64". */
	String encoding = "c14";
	boolean hud = true;
	/** Server address (lowercase) to bot names. */
	Map<String, List<String>> servers = new TreeMap<>();

	private static Path path() {
		return FabricLoader.getInstance().getConfigDir().resolve("botcontrol.json");
	}

	static Config load() {
		try (Reader reader = Files.newBufferedReader(path())) {
			Config config = GSON.fromJson(reader, Config.class);
			if (config != null) {
				if (config.servers == null) config.servers = new TreeMap<>();
				if (!"b64".equals(config.encoding)) config.encoding = "c14";
				return config;
			}
		} catch (NoSuchFileException e) {
			// first start
		} catch (IOException | JsonParseException e) {
			Swarm.LOG.warn("Could not read {}, starting fresh", path(), e);
		}
		return new Config();
	}

	void save() {
		try {
			Files.createDirectories(path().getParent());
			Files.writeString(path(), GSON.toJson(this));
		} catch (IOException e) {
			Swarm.LOG.warn("Could not write {}", path(), e);
		}
	}

	List<String> bots(String server) {
		return new ArrayList<>(servers.getOrDefault(server, List.of()));
	}
}
