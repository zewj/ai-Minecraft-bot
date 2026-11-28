package botcontrol;

import net.minecraft.client.gui.GuiGraphicsExtractor;

/**
 * One page of the panel. The screen keeps one instance of each for the whole session, so a tab's fields are kept
 * between openings. On every init the screen hands it a fresh {@link Layout} and calls {@link #init}.
 */
abstract class PanelTab {
	final String label;
	/** The content's scroll offset in pixels. */
	int scroll;
	/** The layout of the current init. */
	Layout l;

	PanelTab(String label) {
		this.label = label;
	}

	/** Whether the sidebar lists this tab for the current player. */
	boolean available() {
		return true;
	}

	/** Called when the player picks this tab in the sidebar. */
	void opened() {}

	/** False for a tab that fills the whole viewport and scrolls on its own: no footer, no target line, no content scrollbar. */
	boolean scrollsContent() {
		return true;
	}

	/** Adds the widgets, starting at {@code y} (already shifted by the scroll). Returns the y below the content. */
	abstract int init(int y);

	/** Draws the tab's own content inside the clipped viewport, under the widgets. */
	void extract(GuiGraphicsExtractor g) {}

	/** Called every client tick; true asks the screen to rebuild the widgets. */
	boolean tick() {
		return false;
	}

	/** A wheel step (-1 up, 1 down) over the viewport. True when the tab handled it; else the content scrolls. */
	boolean mouseScrolled(double x, double y, int step) {
		return false;
	}
}
