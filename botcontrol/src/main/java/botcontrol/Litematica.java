package botcontrol;

import net.fabricmc.loader.api.FabricLoader;
import net.minecraft.core.Vec3i;

import java.io.File;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.file.Path;

/** Reads Litematica's selected placement by reflection, so the mod neither needs nor ships Litematica. */
final class Litematica {
	private Litematica() {}

	/** A placement in the form the {@code build} command takes. */
	record Placement(Path file, int x, int y, int z, int rotation, String mirror) {}

	static boolean installed() {
		return FabricLoader.getInstance().isModLoaded("litematica");
	}

	/** The selected placement. Throws with a message fit for the log when there is none or Litematica changed. */
	static Placement selected() throws Exception {
		if (!installed()) throw new IllegalStateException("Litematica is not installed");
		Object manager;
		try {
			manager = Class.forName("fi.dy.masa.litematica.data.DataManager").getMethod("getSchematicPlacementManager").invoke(null);
		} catch (ClassNotFoundException | NoSuchMethodException e) {
			throw new IllegalStateException("this Litematica version is not supported (" + e.getMessage() + ")");
		}
		if (manager == null) throw new IllegalStateException("Litematica has no placements loaded");
		Object placement = call(manager, "getSelectedSchematicPlacement");
		if (placement == null) throw new IllegalStateException("no placement is selected in Litematica");

		Object origin = call(placement, "getOrigin");
		int x, y, z;
		if (origin instanceof Vec3i pos) {
			x = pos.getX();
			y = pos.getY();
			z = pos.getZ();
		} else if (origin != null) {
			x = (Integer) call(origin, "getX");
			y = (Integer) call(origin, "getY");
			z = (Integer) call(origin, "getZ");
		} else {
			throw new IllegalStateException("the placement has no origin");
		}

		int rotation = switch (enumName(call(placement, "getRotation"))) {
			case "NONE" -> 0;
			case "CLOCKWISE_90" -> 90;
			case "CLOCKWISE_180" -> 180;
			case "COUNTERCLOCKWISE_90" -> 270;
			default -> throw new IllegalStateException("unknown rotation");
		};
		String mirror = switch (enumName(call(placement, "getMirror"))) {
			case "NONE" -> "none";
			case "LEFT_RIGHT" -> "lr";
			case "FRONT_BACK" -> "fb";
			default -> throw new IllegalStateException("unknown mirror");
		};

		Path file = switch (call(placement, "getSchematicFile")) {
			case Path path -> path;
			case File f -> f.toPath();
			case null -> throw new IllegalStateException("the placement's schematic is not saved to a file");
			default -> throw new IllegalStateException("unexpected schematic file type");
		};
		if (!file.getFileName().toString().toLowerCase(java.util.Locale.ROOT).endsWith(".litematic")) {
			throw new IllegalStateException(file.getFileName() + " is not a .litematic file");
		}
		return new Placement(file, x, y, z, rotation, mirror);
	}

	private static String enumName(Object value) {
		return value instanceof Enum<?> e ? e.name() : String.valueOf(value);
	}

	private static Object call(Object target, String name) throws Exception {
		Method method = target.getClass().getMethod(name);
		method.trySetAccessible();
		try {
			return method.invoke(target);
		} catch (InvocationTargetException e) {
			Throwable cause = e.getCause() != null ? e.getCause() : e;
			throw new IllegalStateException(name + " failed: " + cause, cause);
		}
	}
}
