//! A searchable index of the workspace, kept on this machine.
//!
//! Files are split along their syntax (functions, classes, blocks) with
//! tree-sitter for common languages, and by paragraphs for other text. Each
//! chunk is embedded with a local embedding model; a search ranks chunks by
//! cosine similarity plus a keyword bonus. Without an embedding model the
//! index still works, ranking by keywords alone. Updates re-read only files
//! whose size or modification time changed.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use text_splitter::{ChunkConfig, CodeSplitter, TextSplitter};

use crate::{Provider, Workspace};

const FORMAT_VERSION: u32 = 1;
const CHUNK_MIN: usize = 300;
const CHUNK_MAX: usize = 1_500;
const EMBED_CHARS: usize = 2_000;
/// Small batches, so interactive work waits at most one batch for the CPU.
const EMBED_BATCH: usize = 8;
/// How often a long embedding pass saves, and publishes, what it has.
const CHECKPOINT_EVERY: std::time::Duration = std::time::Duration::from_secs(20);
const MAX_FILES: usize = 20_000;
const KEYWORD_WEIGHT: f32 = 0.25;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Chunk {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileStamp {
    modified_ms: u64,
    size: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Meta {
    version: u32,
    /// The embedding model, or None for a keyword-only index.
    model: Option<String>,
    dims: usize,
    files: HashMap<String, FileStamp>,
    chunks: Vec<Chunk>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    #[serde(flatten)]
    pub chunk: Chunk,
    pub score: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub files: usize,
    pub chunks: usize,
    pub model: Option<String>,
    /// True when chunks have embeddings, false for keyword-only.
    pub semantic: bool,
}

#[derive(Debug, Clone)]
pub struct Index {
    dir: PathBuf,
    meta: Meta,
    /// `chunks.len() * dims` floats, row by row, unit length.
    vectors: Vec<f32>,
}

pub fn normalized(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
    v
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Embedding models score better when told whether text is a query or a
/// document, each in its own way.
pub fn query_text(model: &str, query: &str) -> String {
    let m = model.to_ascii_lowercase();
    if m.contains("embeddinggemma") {
        format!("task: code retrieval | query: {query}")
    } else if m.contains("nomic") {
        format!("search_query: {query}")
    } else if m.contains("qwen3-embedding") {
        format!("Instruct: Given a question about a codebase, retrieve the code that answers it\nQuery: {query}")
    } else {
        query.to_owned()
    }
}

fn document_text(model: &str, path: &str, chunk: &str) -> String {
    let body = truncate_chars(chunk, EMBED_CHARS);
    let m = model.to_ascii_lowercase();
    if m.contains("embeddinggemma") {
        format!("title: {path} | text: {body}")
    } else if m.contains("nomic") {
        format!("search_document: {path}\n{body}")
    } else {
        format!("{path}\n{body}")
    }
}

fn extension(path: &str) -> String {
    Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

const TEXT_EXTENSIONS: &[&str] = &[
    "md", "txt", "rst", "toml", "yaml", "yml", "json", "html", "htm", "css", "scss", "less", "sh", "bash", "ps1",
    "sql", "rb", "php", "kt", "kts", "swift", "lua", "vue", "svelte", "scala", "dart", "ex", "exs", "erl", "hs",
    "ml", "r", "jl", "zig", "nim", "proto", "graphql", "xml", "gradle", "cmake", "dockerfile", "tf", "ini", "cfg",
];

const SKIPPED_NAMES: &[&str] = &["package-lock.json", "yarn.lock", "pnpm-lock.yaml", "Cargo.lock", "poetry.lock"];

/// Whether a file is worth indexing: source code and prose, not lock files
/// or minified bundles.
pub fn indexable(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    if SKIPPED_NAMES.contains(&name) || name.contains(".min.") {
        return false;
    }
    let ext = extension(path);
    code_language(&ext) || TEXT_EXTENSIONS.contains(&ext.as_str()) || name.eq_ignore_ascii_case("dockerfile")
}

fn code_language(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "py" | "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "go" | "java" | "c" | "h" | "cpp"
            | "cc" | "cxx" | "hpp" | "hh" | "cs"
    )
}

/// Splits a file into (byte offset, text) chunks along its syntax when the
/// language is known, else along blank lines and sentences.
fn split(path: &str, text: &str) -> Vec<(usize, String)> {
    let config = || ChunkConfig::new(CHUNK_MIN..CHUNK_MAX);
    macro_rules! code {
        ($lang:expr) => {
            CodeSplitter::new($lang, config())
                .ok()
                .map(|s| s.chunk_indices(text).map(|(i, c)| (i, c.to_owned())).collect::<Vec<_>>())
        };
    }
    let by_syntax = match extension(path).as_str() {
        "rs" => code!(tree_sitter_rust::LANGUAGE),
        "py" => code!(tree_sitter_python::LANGUAGE),
        "js" | "mjs" | "cjs" | "jsx" => code!(tree_sitter_javascript::LANGUAGE),
        "ts" | "mts" | "cts" => code!(tree_sitter_typescript::LANGUAGE_TYPESCRIPT),
        "tsx" => code!(tree_sitter_typescript::LANGUAGE_TSX),
        "go" => code!(tree_sitter_go::LANGUAGE),
        "java" => code!(tree_sitter_java::LANGUAGE),
        "c" | "h" => code!(tree_sitter_c::LANGUAGE),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => code!(tree_sitter_cpp::LANGUAGE),
        "cs" => code!(tree_sitter_c_sharp::LANGUAGE),
        _ => None,
    };
    by_syntax.unwrap_or_else(|| {
        TextSplitter::new(config()).chunk_indices(text).map(|(i, c)| (i, c.to_owned())).collect()
    })
}

pub fn chunk_file(path: &str, text: &str) -> Vec<Chunk> {
    split(path, text)
        .into_iter()
        .filter(|(_, c)| !c.trim().is_empty())
        .map(|(offset, c)| {
            let start_line = text[..offset].matches('\n').count() + 1;
            let end_line = start_line + c.trim_end().matches('\n').count();
            Chunk { path: path.to_owned(), start_line, end_line, text: c }
        })
        .collect()
}

const STOPWORDS: &[&str] = &[
    "the", "a", "an", "is", "are", "in", "of", "to", "and", "or", "how", "what", "where", "when", "why", "does", "do",
    "for", "with", "we", "i", "it", "this", "that", "be", "on", "by", "from", "which", "can", "my", "our", "me",
];

fn terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    query
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map(str::to_lowercase)
        .filter(|t| t.len() >= 2 && !STOPWORDS.contains(&t.as_str()))
        .filter(|t| seen.insert(t.clone()))
        .collect()
}

/// The share of query terms found in the chunk or its path.
fn keyword_score(terms: &[String], chunk: &Chunk) -> f32 {
    if terms.is_empty() {
        return 0.0;
    }
    let text = chunk.text.to_lowercase();
    let path = chunk.path.to_lowercase();
    let hits = terms.iter().filter(|t| text.contains(t.as_str()) || path.contains(t.as_str())).count();
    hits as f32 / terms.len() as f32
}

fn stamp(abs: &Path) -> Option<FileStamp> {
    let m = std::fs::metadata(abs).ok()?;
    let modified_ms = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    Some(FileStamp { modified_ms, size: m.len() })
}

/// What an index update reports, and what it waits for. All optional.
#[async_trait::async_trait]
pub trait UpdateHooks: Send + Sync {
    /// Files processed so far, of the total.
    fn progress(&self, _done: usize, _total: usize) {}
    /// A consistent, already saved, partial index during a long update.
    fn checkpoint(&self, _index: &Index) {}
    /// Returns when the machine is free for background work.
    async fn idle(&self) {}
}

#[async_trait::async_trait]
impl UpdateHooks for () {}

impl Index {
    /// Loads the index saved in `dir`, or starts an empty one.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        let empty = || Index { dir: dir.clone(), meta: Meta { version: FORMAT_VERSION, ..Meta::default() }, vectors: Vec::new() };
        let Ok(bytes) = std::fs::read(dir.join("index.json")) else { return empty() };
        let Ok(meta) = serde_json::from_slice::<Meta>(&bytes) else { return empty() };
        if meta.version != FORMAT_VERSION {
            return empty();
        }
        let vectors = if meta.dims > 0 {
            match std::fs::read(dir.join("vectors.f32")) {
                Ok(raw) => raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect(),
                Err(_) => return empty(),
            }
        } else {
            Vec::new()
        };
        if meta.dims > 0 && vectors.len() != meta.chunks.len() * meta.dims {
            return empty(); // torn write: rebuild
        }
        Index { dir, meta, vectors }
    }

    pub fn status(&self) -> IndexStatus {
        IndexStatus {
            files: self.meta.files.len(),
            chunks: self.meta.chunks.len(),
            model: self.meta.model.clone(),
            semantic: self.meta.dims > 0,
        }
    }

    pub fn model(&self) -> Option<&str> {
        self.meta.model.as_deref()
    }

    fn save(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let mut raw = Vec::with_capacity(self.vectors.len() * 4);
        for v in &self.vectors {
            raw.extend_from_slice(&v.to_le_bytes());
        }
        // Vectors first, then the metadata that describes them, each written
        // whole and renamed into place.
        let tmp = self.dir.join("vectors.f32.tmp");
        std::fs::write(&tmp, raw)?;
        std::fs::rename(&tmp, self.dir.join("vectors.f32"))?;
        let tmp = self.dir.join("index.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&self.meta)?)?;
        std::fs::rename(&tmp, self.dir.join("index.json"))
    }

    fn remove_paths(&mut self, gone: &HashSet<String>) {
        if gone.is_empty() {
            return;
        }
        let dims = self.meta.dims;
        let mut chunks = Vec::with_capacity(self.meta.chunks.len());
        let mut vectors = Vec::with_capacity(self.vectors.len());
        for (i, c) in std::mem::take(&mut self.meta.chunks).into_iter().enumerate() {
            if !gone.contains(&c.path) {
                if dims > 0 {
                    vectors.extend_from_slice(&self.vectors[i * dims..(i + 1) * dims]);
                }
                chunks.push(c);
            }
        }
        self.meta.chunks = chunks;
        self.vectors = vectors;
        for p in gone {
            self.meta.files.remove(p);
        }
    }

    /// Brings the index up to date with the workspace (see [`Index::update_with`]).
    pub async fn update(
        &mut self,
        ws: &Workspace,
        embedder: Option<(&dyn Provider, &str)>,
        only: Option<Vec<String>>,
        progress: impl Fn(usize, usize) + Send + Sync,
    ) -> Result<IndexStatus, String> {
        struct Progress<F>(F);
        #[async_trait::async_trait]
        impl<F: Fn(usize, usize) + Send + Sync> UpdateHooks for Progress<F> {
            fn progress(&self, done: usize, total: usize) {
                (self.0)(done, total)
            }
        }
        self.update_with(ws, embedder, only, &Progress(progress)).await
    }

    /// Brings the index up to date with the workspace.
    ///
    /// `only` limits the work to some paths (after a save); None rescans
    /// everything. `embedder` is the provider and embedding model, or None
    /// for keyword-only. `progress(done, total)` reports files processed.
    ///
    /// Embedding a large project on a CPU takes a while, so along the way it
    /// waits for `hooks.idle()` before each batch, and every so often saves
    /// a consistent partial index and hands it to `hooks.checkpoint`.
    pub async fn update_with(
        &mut self,
        ws: &Workspace,
        embedder: Option<(&dyn Provider, &str)>,
        only: Option<Vec<String>>,
        hooks: &dyn UpdateHooks,
    ) -> Result<IndexStatus, String> {
        let model = embedder.map(|(_, m)| m.to_owned());
        if model != self.meta.model {
            // A different embedding model's vectors cannot be compared: start over.
            self.meta = Meta { version: FORMAT_VERSION, model: model.clone(), ..Meta::default() };
            self.vectors.clear();
        }

        let candidates: Vec<String> = match &only {
            Some(paths) => paths.iter().map(|p| p.replace('\\', "/")).collect(),
            None => ws.files("", MAX_FILES)?,
        };
        let mut seen = HashSet::new();
        let mut changed = Vec::new();
        for rel in candidates.into_iter().filter(|p| indexable(p)) {
            let Ok(abs) = ws.resolve(&rel) else { continue };
            let Some(st) = stamp(&abs) else { continue };
            seen.insert(rel.clone());
            if self.meta.files.get(&rel) != Some(&st) {
                changed.push((rel, st));
            }
        }
        let mut gone: HashSet<String> = match &only {
            // A listed path that no longer exists was deleted.
            Some(paths) => paths.iter().map(|p| p.replace('\\', "/")).filter(|p| !seen.contains(p)).collect(),
            None => self.meta.files.keys().filter(|p| !seen.contains(*p)).cloned().collect(),
        };
        gone.extend(changed.iter().map(|(p, _)| p.clone()));
        self.remove_paths(&gone);

        let total = changed.len();
        hooks.progress(0, total);
        // A file is recorded as indexed only once its chunks are in, so a
        // checkpoint never claims a file it does not hold.
        let mut pending: Vec<Chunk> = Vec::new();
        let mut pending_files = Vec::new();
        let mut checkpointed = std::time::Instant::now();
        // Embedding is slow, so flush (and so checkpoint) at every batch.
        let flush_at = if embedder.is_some() { EMBED_BATCH } else { EMBED_BATCH * 4 };
        for (done, (rel, st)) in changed.into_iter().enumerate() {
            if let Ok(text) = ws.read_text(&rel) {
                pending.extend(chunk_file(&rel, &text));
            }
            pending_files.push((rel, st));
            if pending.len() >= flush_at {
                self.add_chunks(std::mem::take(&mut pending), embedder, hooks).await?;
                self.meta.files.extend(std::mem::take(&mut pending_files));
                if embedder.is_some() && checkpointed.elapsed() >= CHECKPOINT_EVERY {
                    self.save().map_err(|e| format!("cannot save the index: {e}"))?;
                    hooks.checkpoint(self);
                    checkpointed = std::time::Instant::now();
                }
            }
            if done % 10 == 9 || embedder.is_some() {
                hooks.progress(done + 1, total);
            }
        }
        self.add_chunks(pending, embedder, hooks).await?;
        self.meta.files.extend(pending_files);
        hooks.progress(total, total);
        self.save().map_err(|e| format!("cannot save the index: {e}"))?;
        Ok(self.status())
    }

    async fn add_chunks(
        &mut self,
        chunks: Vec<Chunk>,
        embedder: Option<(&dyn Provider, &str)>,
        hooks: &dyn UpdateHooks,
    ) -> Result<(), String> {
        if let Some((provider, model)) = embedder {
            for batch in chunks.chunks(EMBED_BATCH) {
                hooks.idle().await;
                let inputs: Vec<String> = batch.iter().map(|c| document_text(model, &c.path, &c.text)).collect();
                let vectors = provider.embed(model, &inputs).await.map_err(|e| format!("embedding failed: {e}"))?;
                if vectors.len() != batch.len() {
                    return Err("the embedding model returned the wrong number of vectors".into());
                }
                for v in vectors {
                    if self.meta.dims == 0 {
                        self.meta.dims = v.len();
                    }
                    if v.len() != self.meta.dims {
                        return Err("the embedding model changed its vector size".into());
                    }
                    self.vectors.extend(normalized(v));
                }
            }
        }
        self.meta.chunks.extend(chunks);
        Ok(())
    }

    /// The `k` best chunks for a query. `query_vector` comes from the same
    /// embedding model as the index (see [`query_text`]); without it the
    /// ranking is by keywords only.
    pub fn search(&self, query: &str, query_vector: Option<&[f32]>, k: usize) -> Vec<Hit> {
        let terms = terms(query);
        let dims = self.meta.dims;
        let semantic = query_vector.filter(|q| dims > 0 && q.len() == dims);
        let mut hits: Vec<Hit> = self
            .meta
            .chunks
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let kw = keyword_score(&terms, c);
                let score = match semantic {
                    Some(q) => dot(&self.vectors[i * dims..(i + 1) * dims], q) + KEYWORD_WEIGHT * kw,
                    None if kw > 0.0 => kw,
                    None => return None,
                };
                Some(Hit { chunk: c.clone(), score })
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(k);
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::tests::temp_workspace;

    #[test]
    fn chunks_code_along_syntax_with_line_numbers() {
        let mut src = String::new();
        for i in 0..30 {
            src.push_str(&format!("/// Doc for f{i}\nfn f{i}(x: i32) -> i32 {{\n    let y = x * {i};\n    y + 1\n}}\n\n"));
        }
        let chunks = chunk_file("src/f.rs", &src);
        assert!(chunks.len() > 2, "{}", chunks.len());
        for c in &chunks {
            assert!(c.text.len() <= CHUNK_MAX);
            // Line numbers point at the chunk's text in the file.
            let first = src.lines().nth(c.start_line - 1).unwrap();
            assert_eq!(first.trim(), c.text.lines().next().unwrap().trim());
            // Syntax-aware: no chunk starts inside a function body.
            assert!(c.text.starts_with("///") || c.text.starts_with("fn"), "{:?}", &c.text[..20]);
        }
    }

    #[test]
    fn decides_what_to_index() {
        assert!(indexable("src/main.rs"));
        assert!(indexable("docs/guide.md"));
        assert!(!indexable("Cargo.lock"));
        assert!(!indexable("web/app.min.js"));
        assert!(!indexable("assets/logo.png"));
    }

    #[test]
    fn keyword_index_updates_incrementally() {
        let (ws, dir) = temp_workspace("index");
        let index_dir = dir.join(".index");
        let mut index = Index::open(&index_dir);
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let status = rt.block_on(index.update(&ws, None, None, |_, _| {})).unwrap();
        assert_eq!(status.files, 2, "target/ is ignored");
        assert!(!status.semantic);

        let hits = index.search("println hello", None, 5);
        assert_eq!(hits[0].chunk.path, "src/main.rs");

        // Reopening reads what was saved.
        let reopened = Index::open(&index_dir);
        assert_eq!(reopened.status().chunks, index.status().chunks);

        // Delete a file and update just that path.
        std::fs::remove_file(dir.join("src/lib.rs")).unwrap();
        let status = rt.block_on(index.update(&ws, None, Some(vec!["src/lib.rs".into()]), |_, _| {})).unwrap();
        assert_eq!(status.files, 1);
        assert!(index.search("add", None, 5).iter().all(|h| h.chunk.path != "src/lib.rs"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ranks_by_vectors_plus_keywords() {
        let mut index = Index::open(std::env::temp_dir().join("codebapu-unused"));
        index.meta.dims = 2;
        index.meta.model = Some("m".into());
        for (path, text) in [("a.rs", "fn alpha() {}"), ("b.rs", "fn beta() {}")] {
            index.meta.chunks.push(Chunk { path: path.into(), start_line: 1, end_line: 1, text: text.into() });
        }
        index.vectors = vec![1.0, 0.0, 0.0, 1.0];
        let hits = index.search("anything", Some(&[0.0, 1.0]), 2);
        assert_eq!(hits[0].chunk.path, "b.rs");
        // A keyword match lifts a chunk that is semantically close to tied.
        let hits = index.search("alpha", Some(&[0.7, 0.71]), 2);
        assert_eq!(hits[0].chunk.path, "a.rs");
    }
}
