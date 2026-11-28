//! Who may give the bots orders: the owner (from the command line) plus players the owner
//! authorized, saved in `authorized.txt` (one name per line).

use std::{collections::BTreeSet, fs};

const FILE: &str = "authorized.txt";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Owner,
    User,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::User => "user",
        }
    }
}

pub struct Auth {
    owner: String,
    /// Lowercase names.
    users: BTreeSet<String>,
}

impl Auth {
    pub fn load(owner: &str) -> Self {
        let users = fs::read_to_string(FILE)
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        Auth { owner: owner.to_string(), users }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn role(&self, name: &str) -> Option<Role> {
        if name.eq_ignore_ascii_case(&self.owner) {
            Some(Role::Owner)
        } else if self.users.contains(&name.to_ascii_lowercase()) {
            Some(Role::User)
        } else {
            None
        }
    }

    /// Returns false if the name isn't a valid player name.
    pub fn add(&mut self, name: &str) -> eyre::Result<bool> {
        if !valid_player_name(name) {
            return Ok(false);
        }
        self.users.insert(name.to_ascii_lowercase());
        self.save()?;
        Ok(true)
    }

    /// Returns whether they were on the list.
    pub fn remove(&mut self, name: &str) -> eyre::Result<bool> {
        let removed = self.users.remove(&name.to_ascii_lowercase());
        self.save()?;
        Ok(removed)
    }

    pub fn users(&self) -> impl Iterator<Item = &str> {
        self.users.iter().map(String::as_str)
    }

    fn save(&self) -> eyre::Result<()> {
        let mut text = String::from("# Players allowed to command the bots (the owner always is). One per line.\n");
        for u in &self.users {
            text.push_str(u);
            text.push('\n');
        }
        fs::write(FILE, text)?;
        Ok(())
    }
}

pub fn valid_player_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
