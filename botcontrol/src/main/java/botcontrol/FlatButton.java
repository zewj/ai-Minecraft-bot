package botcontrol;

import net.minecraft.client.Minecraft;
import net.minecraft.client.gui.Font;
import net.minecraft.client.gui.GuiGraphicsExtractor;
import net.minecraft.client.gui.components.AbstractButton;
import net.minecraft.client.gui.components.Tooltip;
import net.minecraft.client.gui.narration.NarrationElementOutput;
import net.minecraft.client.input.InputWithModifiers;
import net.minecraft.network.chat.Component;

/** A flat button drawn with the panel's palette instead of the vanilla stone texture. */
class FlatButton extends AbstractButton {
	enum Style {
		/** Neutral grey. */
		NORMAL,
		/** The accent color, for a page's main action. */
		PRIMARY,
		/** A sidebar entry: no background until hovered, an accent bar when selected. */
		TAB,
		/** A list row: left aligned, no background until hovered or selected. */
		ROW
	}

	private final Style style;
	private final Runnable action;
	/** Toggle buttons and tabs show their state with this. */
	boolean selected;

	FlatButton(int x, int y, int width, int height, String label, Style style, Runnable action) {
		super(x, y, width, height, Component.literal(label));
		this.style = style;
		this.action = action;
	}

	FlatButton tooltip(String text) {
		setTooltip(Tooltip.create(Component.literal(text)));
		return this;
	}

	FlatButton selected(boolean selected) {
		this.selected = selected;
		return this;
	}

	FlatButton enabled(boolean enabled) {
		this.active = enabled;
		return this;
	}

	@Override
	public void onPress(InputWithModifiers input) {
		action.run();
	}

	@Override
	protected void extractContents(GuiGraphicsExtractor g, int mouseX, int mouseY, float partialTick) {
		Font font = Minecraft.getInstance().font;
		boolean hover = active && isHovered();
		boolean down = hover && Minecraft.getInstance().mouseHandler.isLeftPressed();
		int x = getX(), y = getY(), w = getWidth(), h = getHeight();
		String label = getMessage().getString();
		int textY = y + (h - 8) / 2;

		switch (style) {
			case NORMAL, PRIMARY -> {
				int bg, fg;
				if (!active) {
					bg = Ui.CARD;
					fg = Ui.FAINT;
				} else if (style == Style.PRIMARY) {
					bg = down ? Ui.ACCENT_DOWN : hover ? Ui.ACCENT_HOVER : Ui.ACCENT;
					fg = Ui.ON_ACCENT;
				} else if (selected) {
					bg = hover ? Ui.CONTROL_HOVER : Ui.SELECTED;
					fg = Ui.ACCENT;
				} else {
					bg = down ? Ui.CONTROL_DOWN : hover ? Ui.CONTROL_HOVER : Ui.CONTROL;
					fg = Ui.TEXT;
				}
				Ui.round(g, x, y, w, h, bg);
				if (isFocused() && !hover && active) g.fill(x + 2, y + h - 1, x + w - 2, y + h, Ui.ACCENT);
				String text = Ui.fit(font, label, w - 8);
				g.text(font, text, x + (w - font.width(text)) / 2, textY + (down ? 1 : 0), fg, false);
			}
			case TAB, ROW -> {
				if (selected) {
					Ui.round(g, x, y, w, h, style == Style.TAB ? Ui.CARD : Ui.CONTROL);
					g.fill(x, y + 3, x + 2, y + h - 3, Ui.ACCENT);
				} else if (hover) {
					Ui.round(g, x, y, w, h, Ui.CARD_HOVER);
				}
				int fg = selected ? Ui.TEXT : style == Style.TAB ? Ui.MUTED : (hover ? Ui.TEXT : Ui.MUTED);
				int pad = style == Style.TAB ? 12 : 8;
				g.text(font, Ui.fit(font, label, w - pad - 4), x + pad, textY, fg, false);
			}
		}
	}

	@Override
	public void updateWidgetNarration(NarrationElementOutput output) {
		defaultButtonNarrationText(output);
	}
}
