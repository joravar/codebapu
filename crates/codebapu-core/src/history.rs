//! Saved chat conversations: one JSON file each, in a folder the editor
//! chooses (VS Code uses its per-workspace storage, never the repository).

use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::Role;

const TITLE_CHARS: usize = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredMessage {
    pub role: Role,
    /// Exactly what the model saw, including any attached file.
    pub content: String,
    /// What the person typed, when it differs from `content`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The attached file or selection, e.g. `src/main.rs:10-20`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    /// Empty for a conversation not saved yet; the store assigns one.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default)]
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub messages: Vec<StoredMessage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub updated_ms: u64,
    pub message_count: usize,
}

pub struct ConversationStore {
    dir: PathBuf,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The current time, but always later than the last stamp handed out, so
/// two saves in the same millisecond still list in the order they happened.
fn next_stamp() -> u64 {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = now_ms();
    let prev = LAST.fetch_max(now, Ordering::Relaxed);
    if prev >= now { LAST.fetch_add(1, Ordering::Relaxed) + 1 } else { now }
}

fn new_id() -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.subsec_nanos()) & 0xffff;
    format!("{:x}-{:04x}{:04x}", now_ms(), nanos, n)
}

/// Ids come from the editor: allow only what [`new_id`] makes, so an id can
/// never name a file outside the store.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// The first line of the first thing the person asked, shortened.
pub fn make_title(messages: &[StoredMessage]) -> String {
    let first = messages
        .iter()
        .find(|m| m.role == Role::User)
        .map(|m| m.text.as_deref().unwrap_or(&m.content))
        .unwrap_or("");
    let line = first.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("New chat");
    if line.chars().count() <= TITLE_CHARS {
        line.to_owned()
    } else {
        let cut: String = line.chars().take(TITLE_CHARS - 1).collect();
        format!("{}…", cut.trim_end())
    }
}

impl ConversationStore {
    pub fn open(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
        if !valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid conversation id {id:?}")));
        }
        Ok(self.dir.join(format!("{id}.json")))
    }

    /// Saves a conversation, assigning an id, timestamps and a title as needed.
    pub fn save(&self, mut c: Conversation) -> io::Result<Conversation> {
        let now = next_stamp();
        if c.id.is_empty() {
            c.id = new_id();
            c.created_ms = now;
        }
        c.updated_ms = now;
        if c.title.is_empty() {
            c.title = make_title(&c.messages);
        }
        let path = self.path(&c.id)?;
        // Write a temporary file, then rename: a crash never leaves half a file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&c)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(c)
    }

    pub fn get(&self, id: &str) -> io::Result<Conversation> {
        let bytes = std::fs::read(self.path(id)?)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// All conversations, most recently updated first. Unreadable files are skipped.
    pub fn list(&self) -> io::Result<Vec<ConversationSummary>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            let Ok(c) = serde_json::from_slice::<Conversation>(&bytes) else { continue };
            out.push(ConversationSummary {
                id: c.id,
                title: c.title,
                updated_ms: c.updated_ms,
                message_count: c.messages.len(),
            });
        }
        out.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        Ok(out)
    }

    pub fn delete(&self, id: &str) -> io::Result<()> {
        match std::fs::remove_file(self.path(id)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Deletes every conversation. Returns how many were removed.
    pub fn clear(&self) -> io::Result<usize> {
        let mut n = 0;
        for s in self.list()? {
            self.delete(&s.id)?;
            n += 1;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> ConversationStore {
        let dir = std::env::temp_dir().join(format!("codebapu-test-{name}-{}", new_id()));
        ConversationStore::open(dir).unwrap()
    }

    fn msg(role: Role, content: &str) -> StoredMessage {
        StoredMessage { role, content: content.into(), text: None, context_label: None }
    }

    fn conv(messages: Vec<StoredMessage>) -> Conversation {
        Conversation { id: String::new(), title: String::new(), created_ms: 0, updated_ms: 0, model: None, messages }
    }

    #[test]
    fn saves_lists_gets_and_deletes() {
        let store = temp_store("crud");
        let first = store.save(conv(vec![msg(Role::User, "How do I parse JSON in Rust?")])).unwrap();
        assert!(valid_id(&first.id));
        assert_eq!(first.title, "How do I parse JSON in Rust?");

        let mut again = store.get(&first.id).unwrap();
        again.messages.push(msg(Role::Assistant, "Use serde_json."));
        let again = store.save(again).unwrap();
        assert_eq!(again.id, first.id, "saving again updates the same file");
        assert_eq!(again.created_ms, first.created_ms);

        let second = store.save(conv(vec![msg(Role::User, "Second")])).unwrap();
        let list = store.list().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, second.id, "newest first");
        assert_eq!(list[1].message_count, 2);

        store.delete(&first.id).unwrap();
        store.delete(&first.id).unwrap(); // deleting twice is fine
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.clear().unwrap(), 1);
        assert!(store.list().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(store.dir());
    }

    #[test]
    fn rejects_ids_that_could_escape_the_folder() {
        let store = temp_store("ids");
        for bad in ["../secret", "..\\x", "a/b", "", "C:x"] {
            assert!(store.get(bad).is_err(), "{bad}");
            assert!(store.delete(bad).is_err(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(store.dir());
    }

    #[test]
    fn titles_use_what_the_person_typed() {
        let typed = StoredMessage {
            role: Role::User,
            content: "explain\n\nContext from `a.rs`:\n```rust\nfn x() {}\n```".into(),
            text: Some("explain".into()),
            context_label: Some("a.rs".into()),
        };
        assert_eq!(make_title(&[typed]), "explain");
        let long = "x".repeat(100);
        let t = make_title(&[msg(Role::User, &long)]);
        assert_eq!(t.chars().count(), TITLE_CHARS);
        assert!(t.ends_with('…'));
        assert_eq!(make_title(&[]), "New chat");
    }

    #[test]
    fn skips_unreadable_files() {
        let store = temp_store("junk");
        std::fs::write(store.dir().join("broken.json"), b"{not json").unwrap();
        store.save(conv(vec![msg(Role::User, "ok")])).unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(store.dir());
    }
}
