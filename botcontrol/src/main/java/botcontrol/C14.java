package botcontrol;

/**
 * The {@code c14} chunk encoding from PROTOCOL.md. The bytes are read as one bit stream, most significant bit first,
 * and every 14 bits become the character {@code U+4E00 + value}. The last group is padded with zero bits.
 * 392 bytes become exactly 224 characters.
 */
final class C14 {
	private C14() {}

	static String encode(byte[] data, int off, int len) {
		StringBuilder out = new StringBuilder((len * 8 + 13) / 14);
		int acc = 0, bits = 0; // acc holds the `bits` not yet written, never more than 21
		for (int i = off; i < off + len; i++) {
			acc = (acc << 8) | (data[i] & 0xFF);
			bits += 8;
			if (bits >= 14) {
				bits -= 14;
				out.append((char) (0x4E00 + ((acc >>> bits) & 0x3FFF)));
				acc &= (1 << bits) - 1;
			}
		}
		if (bits > 0) out.append((char) (0x4E00 + ((acc << (14 - bits)) & 0x3FFF)));
		return out.toString();
	}
}
