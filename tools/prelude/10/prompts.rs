//! Prompts are files, compiled into the binary and versioned by content.
use sha2::{Digest, Sha256};

pub struct Prompt {
    pub name: &'static str,
    raw: &'static str,
}

impl Prompt {
    pub const fn new(name: &'static str, raw: &'static str) -> Self {
        Prompt { name, raw }
    }

    pub fn text(&self) -> &'static str {
        self.raw.trim()
    }

    /// A short content hash: changes whenever the text changes, and only then.
    pub fn version(&self) -> String {
        let digest = Sha256::digest(self.text().as_bytes());
        digest[..6].iter().map(|b| format!("{b:02x}")).collect()
    }
}

pub static ASK: Prompt = Prompt::new("ask", include_str!("../prompts/ask.md"));
