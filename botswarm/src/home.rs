//! `sethome` / `home`: one saved spot the bots go back to, kept in home.txt.

use std::fs;

use azalea::BlockPos;

const FILE: &str = "home.txt";

/// The saved home, if any.
pub fn get() -> Option<BlockPos> {
    parse(&fs::read_to_string(FILE).ok()?)
}

pub fn set(pos: BlockPos) -> eyre::Result<()> {
    fs::write(FILE, format!("{} {} {}\n", pos.x, pos.y, pos.z))?;
    Ok(())
}

fn parse(text: &str) -> Option<BlockPos> {
    let n: Vec<i32> = text.split_whitespace().map(str::parse).collect::<Result<_, _>>().ok()?;
    match n[..] {
        [x, y, z] => Some(BlockPos::new(x, y, z)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_file_parses() {
        assert_eq!(parse("10 64 -3\n"), Some(BlockPos::new(10, 64, -3)));
        assert_eq!(parse(""), None);
        assert_eq!(parse("1 2"), None);
        assert_eq!(parse("a b c"), None);
    }
}
