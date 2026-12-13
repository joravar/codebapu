//! The project folder: safe paths, file listing that respects `.gitignore`,
//! text search, and reads that see unsaved editor changes.

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    sync::RwLock,
};

use serde::Serialize;

/// Files larger than this are not read, searched or indexed.
pub const MAX_FILE_BYTES: u64 = 1 << 20;

pub struct Workspace {
    root: PathBuf,
    /// Unsaved editor contents by workspace-relative path; they win over disk.
    overlays: RwLock<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TextMatch {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// Resolves `.` and `..` without touching the disk, so paths to files that
/// do not exist yet can be checked too.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

impl Workspace {
    pub fn open(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = dunce_canonical(root.as_ref())?;
        Ok(Self { root, overlays: RwLock::new(HashMap::new()) })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A workspace-relative path (or an absolute one inside the workspace) to
    /// an absolute path. Anything outside the workspace is refused.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        let trimmed = path.trim().trim_start_matches("./");
        if trimmed.is_empty() {
            return Ok(self.root.clone());
        }
        let p = Path::new(trimmed);
        let joined = if p.is_absolute() { p.to_path_buf() } else { self.root.join(p) };
        let normal = normalize(&joined);
        if normal.starts_with(&self.root) {
            Ok(normal)
        } else {
            Err(format!("{path} is outside the workspace"))
        }
    }

    /// An absolute path to the workspace-relative form, with `/` separators.
    pub fn relative(&self, abs: &Path) -> String {
        abs.strip_prefix(&self.root).unwrap_or(abs).to_string_lossy().replace('\\', "/")
    }

    pub fn set_overlays(&self, overlays: HashMap<String, String>) {
        let normal = overlays.into_iter().map(|(k, v)| (k.replace('\\', "/"), v)).collect();
        *self.overlays.write().unwrap() = normal;
    }

    pub fn set_overlay(&self, rel: &str, text: String) {
        self.overlays.write().unwrap().insert(rel.replace('\\', "/"), text);
    }

    /// The project's own instructions for CodeBapu: `.codebapu/rules.md`,
    /// else `AGENTS.md`, if either exists. Capped, so it cannot crowd out the code.
    pub fn rules(&self) -> Option<String> {
        const MAX: usize = 8_000;
        [".codebapu/rules.md", "AGENTS.md"].iter().find_map(|p| {
            let text = self.read_text(p).ok()?;
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            let mut end = text.len().min(MAX);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            Some(text[..end].to_owned())
        })
    }

    /// The file's text: the unsaved editor version if there is one, else disk.
    pub fn read_text(&self, path: &str) -> Result<String, String> {
        let abs = self.resolve(path)?;
        let rel = self.relative(&abs);
        if let Some(text) = self.overlays.read().unwrap().get(&rel) {
            return Ok(text.clone());
        }
        let meta = std::fs::metadata(&abs).map_err(|e| format!("{rel}: {e}"))?;
        if meta.is_dir() {
            return Err(format!("{rel} is a folder"));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(format!("{rel} is larger than 1 MB"));
        }
        let bytes = std::fs::read(&abs).map_err(|e| format!("{rel}: {e}"))?;
        if looks_binary(&bytes) {
            return Err(format!("{rel} is a binary file"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Text files under `dir` (workspace-relative), skipping what `.gitignore`
    /// and hidden-file rules exclude. Sorted, at most `limit`.
    pub fn files(&self, dir: &str, limit: usize) -> Result<Vec<String>, String> {
        let start = self.resolve(dir)?;
        let mut out = Vec::new();
        let walker = ignore::WalkBuilder::new(&start).hidden(true).git_ignore(true).require_git(false).build();
        for entry in walker.flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if entry.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES) {
                continue;
            }
            out.push(self.relative(entry.path()));
            if out.len() >= limit {
                break;
            }
        }
        out.sort();
        Ok(out)
    }

    /// Lines matching `pattern` (a regular expression, case-insensitive) in
    /// text files under `dir`.
    pub fn search_text(&self, pattern: &str, dir: &str, limit: usize) -> Result<Vec<TextMatch>, String> {
        let re = regex::RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .or_else(|_| regex::RegexBuilder::new(&regex::escape(pattern)).case_insensitive(true).build())
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for rel in self.files(dir, 20_000)? {
            let Ok(text) = self.read_text(&rel) else { continue };
            for (i, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    let mut shown: String = line.trim().chars().take(200).collect();
                    if line.trim().chars().count() > 200 {
                        shown.push('…');
                    }
                    out.push(TextMatch { path: rel.clone(), line: i + 1, text: shown });
                    if out.len() >= limit {
                        return Ok(out);
                    }
                }
            }
        }
        Ok(out)
    }
}

/// Canonicalizes without Windows' `\\?\` prefix, so `starts_with` checks work
/// against paths built by joining.
fn dunce_canonical(p: &Path) -> std::io::Result<PathBuf> {
    let c = std::fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && !rest.starts_with("UNC\\")
        {
            return Ok(PathBuf::from(rest));
        }
    }
    Ok(c)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn temp_workspace(name: &str) -> (Workspace, PathBuf) {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("codebapu-ws-{name}-{n}"));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {\n    println!(\"hello\");\n}\n").unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("target/junk.rs"), "fn junk() {}").unwrap();
        (Workspace::open(&dir).unwrap(), dir)
    }

    #[test]
    fn reads_project_rules() {
        let (ws, dir) = temp_workspace("rules");
        assert_eq!(ws.rules(), None);
        std::fs::write(dir.join("AGENTS.md"), "Use tabs.\n").unwrap();
        assert_eq!(ws.rules().as_deref(), Some("Use tabs."));
        std::fs::create_dir_all(dir.join(".codebapu")).unwrap();
        std::fs::write(dir.join(".codebapu/rules.md"), "Tests go in tests/.\n").unwrap();
        assert_eq!(ws.rules().as_deref(), Some("Tests go in tests/."));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keeps_paths_inside() {
        let (ws, dir) = temp_workspace("paths");
        assert!(ws.resolve("src/main.rs").is_ok());
        assert!(ws.resolve("src/../src/new.rs").is_ok());
        assert!(ws.resolve("../outside.txt").is_err());
        assert!(ws.resolve("src/../../outside.txt").is_err());
        let abs_outside = std::env::temp_dir().join("elsewhere.txt");
        assert!(ws.resolve(&abs_outside.to_string_lossy()).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lists_files_respecting_gitignore() {
        let (ws, dir) = temp_workspace("list");
        let files = ws.files("", 100).unwrap();
        assert!(files.contains(&"src/main.rs".to_owned()));
        assert!(!files.iter().any(|f| f.starts_with("target/")), "{files:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn searches_and_prefers_overlays() {
        let (ws, dir) = temp_workspace("search");
        let hits = ws.search_text("println", "", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].path.as_str(), hits[0].line), ("src/main.rs", 2));
        ws.set_overlay("src/lib.rs", "pub fn add_unsaved() {}".into());
        assert!(ws.read_text("src/lib.rs").unwrap().contains("unsaved"));
        // An invalid regex falls back to a literal search.
        assert!(ws.search_text("add(", "", 10).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }
}
