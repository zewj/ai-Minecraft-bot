//! Receiving .litematic files over chat, in chunks (see PROTOCOL.md, "Uploading").

use std::{
    collections::HashMap,
    fs,
    path::Path,
    time::{Duration, Instant},
};

/// Bytes carried by one chunk in each encoding.
pub const C14_CHUNK: usize = 392;
pub const B64_CHUNK: usize = 168;
pub const MAX_SIZE: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    C14,
    B64,
}

impl Encoding {
    fn chunk_bytes(self) -> usize {
        match self {
            Encoding::C14 => C14_CHUNK,
            Encoding::B64 => B64_CHUNK,
        }
    }
}

struct Upload {
    name: String,
    size: usize,
    crc: u32,
    enc: Encoding,
    /// One entry per chunk; `None` until it arrives.
    chunks: Vec<Option<Vec<u8>>>,
    last_activity: Instant,
}

/// What to tell the sender.
#[derive(Debug, PartialEq)]
pub enum Answer {
    /// Nothing to say (a chunk arrived fine).
    Quiet,
    Ok,
    Need(Vec<usize>),
    Err(String),
}

/// All uploads in progress, keyed by upload id. Shared by every bot, since they share one folder.
#[derive(Default)]
pub struct Uploads {
    active: HashMap<String, Upload>,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && !name.contains("..")
}

/// The file an upload is saved as: the name as sent if it ends in a schematic extension the
/// bots read (`.schem`, `.schematic`, `.litematic`), else `<name>.litematic` (what the mod sends).
fn file_name(name: &str) -> String {
    let has_ext = crate::schematic::EXTENSIONS.iter().any(|e| name.strip_suffix(e).is_some_and(|n| n.ends_with('.') && n.len() > 1));
    if has_ext { name.to_string() } else { format!("{name}.litematic") }
}

impl Uploads {
    /// `ub <id> <name> <size> <chunks> <crc32> <enc>`
    pub fn begin(&mut self, args: &[&str], dir: &Path) -> Answer {
        self.expire();
        let [id, name, size, chunks, crc, enc] = args else {
            return Answer::Err("bad ub".into());
        };
        if id.is_empty() || id.len() > 8 || !id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
            return Answer::Err("bad id".into());
        }
        if !valid_name(name) {
            return Answer::Err("bad file name; use letters, digits, _ . - only".into());
        }
        let (Ok(size), Ok(chunks), Ok(crc)) = (size.parse::<usize>(), chunks.parse::<usize>(), u32::from_str_radix(crc, 16))
        else {
            return Answer::Err("bad numbers in ub".into());
        };
        let enc = match *enc {
            "c14" => Encoding::C14,
            "b64" => Encoding::B64,
            _ => return Answer::Err("unknown encoding".into()),
        };
        if size == 0 || size > MAX_SIZE {
            return Answer::Err(format!("file must be 1 byte to {} MiB", MAX_SIZE >> 20));
        }
        if chunks != size.div_ceil(enc.chunk_bytes()) {
            return Answer::Err("chunk count doesn't match size".into());
        }
        // Same file already here: nothing to send.
        if fs::read(dir.join(file_name(name))).is_ok_and(|data| crc32(&data) == crc) {
            return Answer::Ok;
        }
        self.active.insert(
            id.to_string(),
            Upload { name: name.to_string(), size, crc, enc, chunks: vec![None; chunks], last_activity: Instant::now() },
        );
        Answer::Quiet
    }

    /// `uc <id> <index> <data>`. Chunks are never answered individually; problems show up at `ue`.
    pub fn chunk(&mut self, id: &str, index: &str, data: &str) {
        let Some(up) = self.active.get_mut(id) else { return };
        let Ok(index) = index.parse::<usize>() else { return };
        if index >= up.chunks.len() {
            return;
        }
        let per = up.enc.chunk_bytes();
        let expected = per.min(up.size - index * per);
        let decoded = match up.enc {
            Encoding::C14 => decode_c14(data, expected),
            Encoding::B64 => decode_b64(data),
        };
        if let Some(bytes) = decoded.filter(|b| b.len() == expected) {
            up.chunks[index] = Some(bytes);
        }
        up.last_activity = Instant::now();
    }

    /// `ue <id>`: save the file if complete, otherwise list (up to 30) missing chunks.
    pub fn end(&mut self, id: &str, dir: &Path) -> Answer {
        let Some(up) = self.active.get_mut(id) else {
            return Answer::Err("no such upload (it may have timed out); start again".into());
        };
        up.last_activity = Instant::now();
        let missing: Vec<usize> = up.chunks.iter().enumerate().filter(|(_, c)| c.is_none()).map(|(i, _)| i).take(30).collect();
        if !missing.is_empty() {
            return Answer::Need(missing);
        }
        let up = self.active.remove(id).expect("checked above");
        let data: Vec<u8> = up.chunks.into_iter().flatten().flatten().collect();
        if crc32(&data) != up.crc {
            return Answer::Err("checksum mismatch; the file got damaged on the way, try again".into());
        }
        if let Err(e) = fs::create_dir_all(dir).and_then(|_| fs::write(dir.join(file_name(&up.name)), &data)) {
            return Answer::Err(format!("couldn't save: {e}"));
        }
        Answer::Ok
    }

    fn expire(&mut self) {
        self.active.retain(|_, u| u.last_activity.elapsed() < TIMEOUT);
    }
}

/// U+4E00 + 14-bit value per character, bits most-significant first; `len` real bytes.
pub fn decode_c14(data: &str, len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in data.chars() {
        let v = (c as u32).checked_sub(0x4E00).filter(|v| *v < 1 << 14)?;
        acc = (acc << 14) | v;
        bits += 14;
        while bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if out.len() < len {
        return None;
    }
    out.truncate(len);
    Some(out)
}

/// The mod's encoder, here to test the decoder against.
#[cfg(test)]
pub fn encode_c14(data: &[u8]) -> String {
    let mut out = String::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for &b in data {
        acc = (acc << 8) | b as u32;
        bits += 8;
        while bits >= 14 {
            bits -= 14;
            out.push(char::from_u32(0x4E00 + (acc >> bits)).expect("valid CJK"));
            acc &= (1 << bits) - 1;
        }
    }
    if bits > 0 {
        out.push(char::from_u32(0x4E00 + (acc << (14 - bits))).expect("valid CJK"));
    }
    out
}

pub fn decode_b64(data: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let bytes = data.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for &c in bytes {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// IEEE CRC-32, the same as java.util.zip.CRC32.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(data);
    crc.sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c14_round_trips_every_length() {
        let data: Vec<u8> = (0..C14_CHUNK as u32).map(|i| (i * 37 + 11) as u8).collect();
        for len in [1, 2, 7, 8, 13, 100, C14_CHUNK] {
            let encoded = encode_c14(&data[..len]);
            assert!(encoded.chars().count() <= 224, "{len} bytes must fit one message");
            assert_eq!(decode_c14(&encoded, len).unwrap(), &data[..len], "len={len}");
        }
    }

    #[test]
    fn c14_rejects_foreign_characters() {
        assert!(decode_c14("abc", 1).is_none());
    }

    #[test]
    fn b64_matches_standard_alphabet() {
        assert_eq!(decode_b64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_b64("+/8=").unwrap(), [0xfb, 0xff]);
        assert!(decode_b64("a*b").is_none());
    }

    #[test]
    fn crc_matches_java() {
        // java.util.zip.CRC32 of "123456789" is cbf43926.
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
    }

    #[test]
    fn upload_reports_missing_chunks_then_saves() {
        let dir = std::env::temp_dir().join(format!("botswarm-upload-test-{}", std::process::id()));
        let data: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        let chunks = data.len().div_ceil(C14_CHUNK);
        let crc = format!("{:08x}", crc32(&data));
        let mut ups = Uploads::default();
        let chunks_s = chunks.to_string();
        let size_s = data.len().to_string();
        assert_eq!(ups.begin(&["ab1", "house", &size_s, &chunks_s, &crc, "c14"], &dir), Answer::Quiet);
        for i in [0, 2] {
            let part = &data[i * C14_CHUNK..data.len().min((i + 1) * C14_CHUNK)];
            ups.chunk("ab1", &i.to_string(), &encode_c14(part));
        }
        assert_eq!(ups.end("ab1", &dir), Answer::Need(vec![1]));
        ups.chunk("ab1", "1", &encode_c14(&data[C14_CHUNK..2 * C14_CHUNK]));
        assert_eq!(ups.end("ab1", &dir), Answer::Ok);
        assert_eq!(fs::read(dir.join("house.litematic")).unwrap(), data);
        // Sending the same file again is answered at once.
        assert_eq!(ups.begin(&["ab2", "house", &size_s, &chunks_s, &crc, "c14"], &dir), Answer::Ok);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_stay_inside_the_folder() {
        assert!(valid_name("my_house-v2.1"));
        assert!(!valid_name("../evil"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(""));
    }
}
