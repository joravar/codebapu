//! Rates each model against the hardware and picks the best one to use.
//!
//! The memory a model needs is estimated as its file size plus 5%, plus
//! 0.5 GB for the context (KV) cache and the runtime. Measured on Ollama with
//! the default context, this is within a few percent of what `ollama ps`
//! reports. Then:
//!
//! * Good:    fits in 90% of GPU memory, or uses at most half the RAM.
//! * Tight:   uses 50–80% of the RAM; other programs may slow down.
//! * Too big: over 80% of the RAM; likely to swap heavily or fail to load.

use std::fmt::Write as _;

use serde::Serialize;

use crate::{Hardware, ModelInfo, RunningModel};

const GIB: f64 = (1u64 << 30) as f64;
const OVERHEAD_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FitTier {
    Good,
    Tight,
    TooBig,
    /// The server did not report a size.
    Unknown,
    /// Embedding-only model: cannot chat.
    NotChat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Placement {
    Gpu,
    /// Partly in GPU memory, the rest in system RAM.
    Split,
    Cpu,
    Unknown,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelFit {
    #[serde(flatten)]
    pub model: ModelInfo,
    pub tier: FitTier,
    pub placement: Placement,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub need_bytes: Option<u64>,
    /// One line a person can read, e.g. "needs ~4.9 GB of 31.6 GB RAM (15%), runs on the CPU".
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemReport {
    pub hardware: Hardware,
    pub models: Vec<ModelFit>,
    pub running: Vec<RunningModel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_reason: Option<String>,
    /// The model for inline completions, which must be fast and fill in the middle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_recommended: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_reason: Option<String>,
    /// A suggestion that would make completions better, such as a model to pull.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_tip: Option<String>,
    /// The embedding model for workspace search, if one is installed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding_recommended: Option<String>,
    /// The whole report as Markdown, for display.
    pub markdown: String,
}

fn gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / GIB)
}

/// Memory to run a model: the weights, the runtime, and the attention cache
/// for its context when that is known (else a 5% allowance for it).
pub fn estimate_need(model: &ModelInfo) -> Option<u64> {
    let size = model.size_bytes?;
    Some(match (model.kv_bytes_per_token, model.context_length) {
        (Some(kv), Some(ctx)) => size + kv * ctx + OVERHEAD_BYTES,
        _ => (size as f64 * 1.05) as u64 + OVERHEAD_BYTES,
    })
}

/// " (4K context)", when the estimate counted one.
fn context_note(model: &ModelInfo) -> String {
    match (model.kv_bytes_per_token, model.context_length) {
        (Some(_), Some(ctx)) if ctx >= 1024 => format!(" ({}K context)", ctx / 1024),
        (Some(_), Some(ctx)) => format!(" ({ctx}-token context)"),
        _ => String::new(),
    }
}

pub fn assess(model: &ModelInfo, hw: &Hardware) -> ModelFit {
    let fit = |tier, placement, need_bytes, reason: String| ModelFit {
        model: model.clone(),
        tier,
        placement,
        need_bytes,
        reason,
    };
    if model.embedding_only {
        return fit(FitTier::NotChat, Placement::Unknown, None, "embedding model, cannot chat".into());
    }
    let Some(need) = estimate_need(model) else {
        return fit(FitTier::Unknown, Placement::Unknown, None, "the server does not report its size".into());
    };
    let ctx = context_note(model);
    let ram = hw.ram_total_bytes.max(1);

    let gpu = hw.best_gpu();
    let gpu_room = gpu.map_or(0, |g| (g.memory_bytes as f64 * 0.9) as u64);
    if let Some(g) = gpu
        && need <= gpu_room
    {
        let reason = format!("needs ~{}{ctx} of {} GPU memory, runs on the GPU", gb(need), gb(g.memory_bytes));
        return fit(FitTier::Good, Placement::Gpu, Some(need), reason);
    }

    // Does not fit on the GPU. A separate GPU still takes part of it; the
    // rest goes to RAM. With unified memory or no GPU, all of it is RAM.
    let (placement, in_ram) = match gpu {
        Some(g) if !g.unified && gpu_room > 0 => (Placement::Split, need - gpu_room),
        _ => (Placement::Cpu, need),
    };
    let share = in_ram as f64 / ram as f64;
    let tier = if share <= 0.5 {
        FitTier::Good
    } else if share <= 0.8 {
        FitTier::Tight
    } else {
        FitTier::TooBig
    };
    let runs_on = match placement {
        Placement::Split => "split between GPU and CPU",
        _ => "runs on the CPU",
    };
    let reason = format!(
        "needs ~{}{ctx} of {} RAM ({:.0}%), {}",
        gb(in_ram),
        gb(hw.ram_total_bytes),
        share * 100.0,
        runs_on
    );
    fit(tier, placement, Some(need), reason)
}

fn is_coding_model(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("code") || n.contains("devstral")
}

/// The model to use when the person has not chosen one, and why.
pub fn recommend(fits: &[ModelFit]) -> Option<(&ModelFit, &'static str)> {
    let size = |f: &&ModelFit| f.model.size_bytes.unwrap_or(0);
    let good = || fits.iter().filter(|f| f.tier == FitTier::Good);
    if let Some(best) = good().filter(|f| is_coding_model(&f.model.name)).max_by_key(size) {
        return Some((best, "the largest coding model that fits comfortably"));
    }
    if let Some(best) = good().max_by_key(size) {
        return Some((best, "the largest model that fits comfortably (no coding model does)"));
    }
    if let Some(best) = fits.iter().filter(|f| f.tier == FitTier::Tight).min_by_key(size) {
        return Some((best, "nothing fits comfortably; this is the smallest model that fits at all"));
    }
    // Sizes unknown (e.g. an OpenAI-compatible server): take the first chat model.
    fits.iter()
        .find(|f| f.tier == FitTier::Unknown)
        .map(|f| (f, "the server does not report sizes, so this is the first model it lists"))
}

/// A small coding model that fills in the middle well and runs fast on a CPU.
pub const SMALL_COMPLETION_MODEL: &str = "qwen2.5-coder:1.5b";
const FAST_ON_CPU_BYTES: u64 = 2_500_000_000;

/// The model for inline completions, why, and an optional tip.
///
/// Completions run on every pause in typing, so speed matters more than
/// size: this picks the smallest model rated good that can fill in the
/// middle. When the server does not say which models can, it falls back to
/// the chat recommendation.
pub fn recommend_completion(
    fits: &[ModelFit],
    chat: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let size = |f: &&ModelFit| f.model.size_bytes.unwrap_or(u64::MAX);
    let fim = fits
        .iter()
        .filter(|f| f.tier == FitTier::Good && f.model.supports_fim == Some(true))
        .min_by_key(size);
    let pull_tip = format!("pull a small fill-in-the-middle model: `ollama pull {SMALL_COMPLETION_MODEL}`");
    match fim {
        Some(f) => {
            let slow = f.placement != Placement::Gpu && f.model.size_bytes.unwrap_or(0) > FAST_ON_CPU_BYTES;
            let tip = slow.then(|| {
                format!("completions on the CPU are several times faster with a smaller model: `ollama pull {SMALL_COMPLETION_MODEL}`")
            });
            let why = format!("the smallest model that fills in the middle and fits comfortably: {}", f.reason);
            (Some(f.model.name.clone()), Some(why), tip)
        }
        None if fits.iter().all(|f| f.model.supports_fim.is_none()) => (
            chat.map(str::to_owned),
            chat.map(|_| "the server does not say which models fill in the middle, so this is the chat model".to_owned()),
            None,
        ),
        None => (None, Some("no installed model that fits can fill in the middle".to_owned()), Some(pull_tip)),
    }
}

fn tier_mark(t: FitTier) -> &'static str {
    match t {
        FitTier::Good => "✓ good",
        FitTier::Tight => "⚠ tight",
        FitTier::TooBig => "✕ too big",
        FitTier::Unknown => "? unknown",
        FitTier::NotChat => "– not for chat",
    }
}

pub fn build_report(hardware: Hardware, models: Vec<ModelInfo>, running: Vec<RunningModel>) -> SystemReport {
    let mut fits: Vec<ModelFit> = models.iter().map(|m| assess(m, &hardware)).collect();
    fits.sort_by_key(|f| std::cmp::Reverse(f.model.size_bytes.unwrap_or(0)));
    let rec = recommend(&fits).map(|(f, why)| {
        let why = match f.tier {
            FitTier::Unknown => why.to_owned(),
            _ => format!("{why}: {}", f.reason),
        };
        (f.model.name.clone(), why)
    });

    let hw = &hardware;
    let mut md = String::from("# CodeBapu hardware report\n\n## This machine\n\n| | |\n|---|---|\n");
    let _ = writeln!(md, "| CPU | {} ({} threads) |", hw.cpu, hw.cpu_threads);
    let _ = writeln!(md, "| RAM | {} total, {} free now |", gb(hw.ram_total_bytes), gb(hw.ram_available_bytes));
    if hw.gpus.is_empty() {
        md.push_str("| GPU | none that local runtimes accelerate on, so models run on the CPU |\n");
    } else {
        for g in &hw.gpus {
            let _ = writeln!(md, "| GPU | {} ({}) |", g.name, gb(g.memory_bytes));
        }
    }
    let _ = writeln!(md, "| System | {} {} |\n", hw.os, hw.arch);

    md.push_str("## Recommended model\n\n");
    match &rec {
        Some((name, why)) => {
            let _ = writeln!(md, "**{name}**: {why}.\n");
        }
        None => md.push_str("No installed model can run here. Pull a smaller one, e.g. `ollama pull qwen2.5-coder:3b`.\n\n"),
    }

    let (completion_recommended, completion_reason, completion_tip) =
        recommend_completion(&fits, rec.as_ref().map(|(name, _)| name.as_str()));
    md.push_str("## Inline completion model\n\n");
    match (&completion_recommended, &completion_reason) {
        (Some(name), Some(why)) => {
            let _ = writeln!(md, "**{name}**: {why}.\n");
        }
        (_, why) => {
            let _ = writeln!(md, "None: {}.\n", why.as_deref().unwrap_or("no model available"));
        }
    }
    if let Some(tip) = &completion_tip {
        let _ = writeln!(md, "Tip: {tip}.\n");
    }

    // Embedding models are small; the smallest one is plenty for search.
    let embedding_recommended = fits
        .iter()
        .filter(|f| f.model.embedding_only)
        .min_by_key(|f| f.model.size_bytes.unwrap_or(u64::MAX))
        .map(|f| f.model.name.clone());
    md.push_str("## Workspace search model\n\n");
    match &embedding_recommended {
        Some(name) => {
            let _ = writeln!(md, "**{name}**: embeds code so chat and the agent can search the workspace by meaning.\n");
        }
        None => md.push_str(
            "None installed, so workspace search matches keywords only. \
             For search by meaning: `ollama pull embeddinggemma`.\n\n",
        ),
    }

    md.push_str("## Installed models\n\n| Model | Parameters | Quantization | File | Fit | Good for | Details |\n|---|---|---|---|---|---|---|\n");
    for f in &fits {
        let m = &f.model;
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} | {} |",
            m.name,
            m.parameter_size.as_deref().unwrap_or("–"),
            m.quantization.as_deref().unwrap_or("–"),
            m.size_bytes.map(gb).unwrap_or_else(|| "–".into()),
            tier_mark(f.tier),
            uses(m),
            f.reason
        );
    }

    md.push_str("\n## Loaded right now\n\n");
    if running.is_empty() {
        md.push_str("Nothing is loaded, or this server does not report it.\n");
    } else {
        md.push_str("| Model | Memory | On the GPU |\n|---|---|---|\n");
        for r in &running {
            let pct = if r.size_bytes == 0 { 0.0 } else { r.gpu_bytes as f64 / r.size_bytes as f64 * 100.0 };
            let place = match pct {
                p if p >= 99.5 => "100%: fully on the GPU".to_owned(),
                p if p < 0.5 => "0%: fully on the CPU".to_owned(),
                p => format!("{p:.0}%: split, the rest on the CPU"),
            };
            let _ = writeln!(md, "| {} | {} | {} |", r.name, gb(r.size_bytes), place);
        }
    }

    md.push_str(
        "\n## How the rating works\n\n\
         A model needs about its file size plus 5%, plus 0.5 GB for the context cache and runtime.\n\n\
         - ✓ **good**: fits in GPU memory, or uses at most half the RAM.\n\
         - ⚠ **tight**: uses 50–80% of the RAM. It runs, but other programs may slow down.\n\
         - ✕ **too big**: over 80% of the RAM. Likely to swap heavily or fail to load.\n\n\
         *Good for*: **completions** needs fill-in-the-middle support; **agent** needs native tool calls \
         and about 14B parameters or more, or Agent mode tends to loop.\n\n\
         With no model set, CodeBapu uses the largest coding model rated good. \
         Larger contexts than the default need more memory than this estimate.\n",
    );

    let (recommended, recommended_reason) = rec.unzip();
    SystemReport {
        hardware,
        models: fits,
        running,
        recommended,
        recommended_reason,
        completion_recommended,
        completion_reason,
        completion_tip,
        embedding_recommended,
        markdown: md,
    }
}

/// Billions of parameters, from a size such as "7.6B" or "494M".
pub fn parameters_billions(model: &ModelInfo) -> Option<f64> {
    let p = model.parameter_size.as_deref()?.trim();
    let (num, scale) = match p.chars().last()? {
        'B' | 'b' => (&p[..p.len() - 1], 1.0),
        'M' | 'm' => (&p[..p.len() - 1], 0.001),
        _ => (p, 1.0),
    };
    num.trim().parse::<f64>().ok().map(|n| n * scale)
}

/// Agent mode below this size tends to loop or describe changes instead of making them.
pub const AGENT_MIN_BILLIONS: f64 = 14.0;

/// The context an Agent-mode run should use when the person has not set one:
/// the agent's instructions, tool definitions and file contents overflow
/// Ollama's 4K default, which then cuts the prompt silently. Picks the
/// largest of 32K, 16K and 8K that keeps the model rated good on this
/// machine and that the model was trained for.
pub fn agent_context(model: &ModelInfo, hw: &Hardware) -> u64 {
    let base = model.context_length.unwrap_or(crate::ollama::DEFAULT_CONTEXT);
    if model.kv_bytes_per_token.is_none() {
        // Cannot estimate the cache: a moderate step up only.
        return base.max(8192).min(model.trained_context.unwrap_or(8192));
    }
    let trained = model.trained_context.unwrap_or(u64::MAX);
    for ctx in [32_768u64, 16_384, 8_192] {
        if ctx > trained || ctx <= base {
            continue;
        }
        let sized = ModelInfo { context_length: Some(ctx), ..model.clone() };
        if assess(&sized, hw).tier == FitTier::Good {
            return ctx;
        }
    }
    base
}

/// Why Agent mode may not work well with this model, if it may not.
pub fn agent_advice(model: &ModelInfo) -> Option<String> {
    if model.embedding_only {
        return Some(format!("{} is an embedding model and cannot run Agent mode", model.name));
    }
    if model.supports_tools == Some(false) {
        return Some(format!(
            "{} does not call tools natively, so Agent mode has to read tool calls from its text and often fails",
            model.name
        ));
    }
    let b = parameters_billions(model)?;
    (b < AGENT_MIN_BILLIONS).then(|| {
        format!(
            "{} has {b:.1}B parameters; models under {AGENT_MIN_BILLIONS:.0}B often loop or describe changes instead of making them in Agent mode",
            model.name
        )
    })
}

/// What a model can be used for, for the report.
fn uses(m: &ModelInfo) -> String {
    if m.embedding_only {
        return "search".into();
    }
    let mut u = vec!["chat"];
    if m.supports_fim == Some(true) {
        u.push("completions");
    }
    if agent_advice(m).is_none() && m.supports_tools != Some(false) && m.parameter_size.is_some() {
        u.push("agent");
    }
    u.join(", ")
}

// ------------------------------------------------------------------ setup

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CatalogEntry {
    model: String,
    size_gb: f64,
    #[serde(default)]
    agent: bool,
    #[serde(default)]
    gpu_only: bool,
    note: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Catalog {
    chat: Vec<CatalogEntry>,
    completion: Vec<CatalogEntry>,
    embedding: Vec<CatalogEntry>,
}

fn catalog() -> Catalog {
    serde_json::from_str(include_str!("catalog.json")).expect("catalog.json is valid")
}

/// One model the setup suggests downloading.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pull {
    pub model: String,
    /// "chat", "completion" or "embedding".
    pub role: &'static str,
    pub size_bytes: u64,
    pub installed: bool,
    pub why: String,
}

/// What to download so CodeBapu works well on this machine.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupPlan {
    pub pulls: Vec<Pull>,
    /// The chat model can run Agent mode well.
    pub agent_ok: bool,
    /// When it cannot: what to do instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_note: Option<String>,
    /// One line about the machine, e.g. "32 GB RAM, no GPU".
    pub machine: String,
}

/// Memory a model may use and still be rated good: most of the GPU, or half the RAM.
fn budget(hw: &Hardware) -> (u64, bool) {
    match hw.best_gpu() {
        Some(g) if !g.unified => ((g.memory_bytes as f64 * 0.9) as u64, true),
        Some(g) => (((g.memory_bytes.max(hw.ram_total_bytes)) as f64 * 0.5) as u64, true),
        None => (hw.ram_total_bytes / 2, false),
    }
}

fn need_for(size_gb: f64) -> u64 {
    // Weights plus 5%, about 0.75 GB of cache for an 8K context, and the runtime.
    (size_gb * 1.05 * GIB) as u64 + (768 << 20) + OVERHEAD_BYTES
}

/// The models to download for chat, completions and search on this machine,
/// marking the ones already installed (`installed` holds model names).
pub fn setup_plan(hw: &Hardware, installed: &[String]) -> SetupPlan {
    let cat = catalog();
    let (room, gpu) = budget(hw);
    let has = |m: &str| {
        installed.iter().any(|i| i == m || i.strip_suffix(":latest") == Some(m) || m.strip_suffix(":latest") == Some(i))
    };
    let pick = |list: &[CatalogEntry], gpu_ok: bool| -> Option<CatalogEntry> {
        list.iter()
            .find(|e| (!e.gpu_only || gpu_ok) && need_for(e.size_gb) <= room)
            .or_else(|| list.last())
            .cloned()
    };
    let mut pulls = vec![];
    let mut add = |e: &CatalogEntry, role: &'static str| {
        pulls.push(Pull {
            model: e.model.clone(),
            role,
            size_bytes: (e.size_gb * 1e9) as u64,
            installed: has(&e.model),
            why: e.note.clone(),
        });
    };
    let chat = pick(&cat.chat, gpu);
    if let Some(e) = &chat {
        add(e, "chat");
    }
    let small_ram = hw.ram_total_bytes < 8 * (1 << 30);
    let completion = if small_ram { cat.completion.last().cloned() } else { pick(&cat.completion, gpu) };
    if let Some(e) = completion.filter(|c| Some(&c.model) != chat.as_ref().map(|c| &c.model)) {
        add(&e, "completion");
    }
    if let Some(e) = cat.embedding.first() {
        add(e, "embedding");
    }
    let agent_ok = chat.as_ref().is_some_and(|c| c.agent);
    let agent_note = (!agent_ok).then(|| {
        let best = cat.chat.iter().rev().find(|e| e.agent).map(|e| e.model.as_str()).unwrap_or("a 14B+ coder");
        format!(
            "Agent mode needs a bigger model than fits comfortably here (at least {best}). \
             Use it for chat, completions and single edits, and switch Agent mode to NVIDIA's cloud models with your own key."
        )
    });
    let gpu_text = match hw.best_gpu() {
        Some(g) => format!("{} ({})", g.name, gb(g.memory_bytes)),
        None => "no GPU".into(),
    };
    SetupPlan { pulls, agent_ok, agent_note, machine: format!("{} RAM, {gpu_text}", gb(hw.ram_total_bytes)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::Gpu;

    const G: u64 = 1 << 30;

    fn hw(ram_gb: u64, gpus: Vec<Gpu>) -> Hardware {
        Hardware {
            os: "test".into(),
            arch: "test".into(),
            cpu: "cpu".into(),
            cpu_threads: 8,
            ram_total_bytes: ram_gb * G,
            ram_available_bytes: ram_gb * G / 2,
            gpus,
        }
    }

    fn model(name: &str, size_gb: f64) -> ModelInfo {
        ModelInfo { name: name.into(), size_bytes: Some((size_gb * G as f64) as u64), ..Default::default() }
    }

    #[test]
    fn rates_cpu_only_machine() {
        // The developer's laptop: 32 GB RAM, no usable GPU.
        let h = hw(32, vec![]);
        assert_eq!(assess(&model("a", 4.4), &h).tier, FitTier::Good);
        assert_eq!(assess(&model("b", 17.3), &h).tier, FitTier::Tight);
        assert_eq!(assess(&model("c", 40.0), &h).tier, FitTier::TooBig);
        assert_eq!(assess(&model("a", 4.4), &h).placement, Placement::Cpu);
    }

    #[test]
    fn prefers_gpu_then_split() {
        let gpu = Gpu { name: "RTX".into(), memory_bytes: 12 * G, unified: false };
        let h = hw(32, vec![gpu]);
        let small = assess(&model("small", 4.4), &h);
        assert_eq!((small.tier, small.placement), (FitTier::Good, Placement::Gpu));
        let big = assess(&model("big", 17.3), &h);
        assert_eq!((big.tier, big.placement), (FitTier::Good, Placement::Split));
    }

    #[test]
    fn recommends_largest_comfortable_coder() {
        let h = hw(32, vec![]);
        let fits: Vec<_> = [
            model("qwen3-coder:30b", 17.3),
            model("gpt-oss:20b", 12.8),
            model("qwen2.5-coder:7b", 4.4),
            model("gemma2:2b", 1.6),
        ]
        .iter()
        .map(|m| assess(m, &h))
        .collect();
        let (best, _) = recommend(&fits).unwrap();
        assert_eq!(best.model.name, "qwen2.5-coder:7b");
    }

    #[test]
    fn counts_the_context_cache_when_known() {
        let hw = hw(32, vec![]);
        let mut m = model("qwen3-coder:30b", 18.0);
        let plain = assess(&m, &hw).need_bytes.unwrap();
        m.kv_bytes_per_token = Some(98_304);
        m.context_length = Some(4096);
        let with_ctx = assess(&m, &hw);
        assert_eq!(with_ctx.need_bytes.unwrap(), m.size_bytes.unwrap() + 98_304 * 4096 + OVERHEAD_BYTES);
        assert!(with_ctx.reason.contains("(4K context)"), "{}", with_ctx.reason);
        m.context_length = Some(131_072);
        assert!(assess(&m, &hw).need_bytes.unwrap() > plain + (10 << 30));
    }

    fn fim(name: &str, size_gb: f64, supports: Option<bool>) -> ModelInfo {
        ModelInfo { supports_fim: supports, ..model(name, size_gb) }
    }

    #[test]
    fn completion_prefers_smallest_fim_model() {
        let h = hw(32, vec![]);
        let fits: Vec<_> = [
            fim("qwen3-coder:30b", 17.3, Some(false)),
            fim("qwen2.5-coder:7b", 4.4, Some(true)),
            fim("qwen2.5-coder:1.5b", 0.9, Some(true)),
            fim("gemma2:2b", 1.6, Some(false)),
        ]
        .iter()
        .map(|m| assess(m, &h))
        .collect();
        let (name, _, tip) = recommend_completion(&fits, Some("qwen2.5-coder:7b"));
        assert_eq!(name.as_deref(), Some("qwen2.5-coder:1.5b"));
        assert!(tip.is_none());
    }

    #[test]
    fn completion_tips_and_fallbacks() {
        let h = hw(32, vec![]);
        // Only a 7B can fill in the middle, on a CPU: use it, suggest a smaller one.
        let fits: Vec<_> = [fim("qwen2.5-coder:7b", 4.4, Some(true))].iter().map(|m| assess(m, &h)).collect();
        let (name, _, tip) = recommend_completion(&fits, None);
        assert_eq!(name.as_deref(), Some("qwen2.5-coder:7b"));
        assert!(tip.unwrap().contains(SMALL_COMPLETION_MODEL));
        // No model can: none, with a tip.
        let fits: Vec<_> = [fim("gemma2:2b", 1.6, Some(false))].iter().map(|m| assess(m, &h)).collect();
        let (name, _, tip) = recommend_completion(&fits, Some("gemma2:2b"));
        assert!(name.is_none() && tip.is_some());
        // Server does not say (OpenAI-compatible): the chat model.
        let fits: Vec<_> = [fim("local", 4.0, None)].iter().map(|m| assess(m, &h)).collect();
        assert_eq!(recommend_completion(&fits, Some("local")).0.as_deref(), Some("local"));
    }

    #[test]
    fn falls_back_when_nothing_is_comfortable() {
        let h = hw(8, vec![]);
        let fits: Vec<_> = [model("big-coder", 5.0), model("mid", 4.0)].iter().map(|m| assess(m, &h)).collect();
        assert_eq!(recommend(&fits).unwrap().0.model.name, "mid");
        let none: Vec<_> = [model("huge", 30.0)].iter().map(|m| assess(m, &h)).collect();
        assert!(recommend(&none).is_none());
    }

    #[test]
    fn agent_context_grows_while_it_fits() {
        let mut m = model("qwen2.5-coder:7b", 4.4);
        m.kv_bytes_per_token = Some(57_344); // qwen2.5 7B: 28 layers, 4 KV heads, 128+128 dims
        m.context_length = Some(4096);
        m.trained_context = Some(32_768);
        // 32 GB of RAM: a 32K cache (~1.8 GB) still uses under half.
        assert_eq!(agent_context(&m, &hw(32, vec![])), 32_768);
        // 12 GB: 32K would pass half the RAM, 16K does not.
        assert_eq!(agent_context(&m, &hw(12, vec![])), 16_384);
        // Trained for 8K only.
        m.trained_context = Some(8192);
        assert_eq!(agent_context(&m, &hw(32, vec![])), 8192);
        // Already set higher by the person: keep theirs.
        m.trained_context = Some(131_072);
        m.context_length = Some(65_536);
        assert_eq!(agent_context(&m, &hw(32, vec![])), 65_536);
    }

    #[test]
    fn advises_against_small_agent_models() {
        let mut m = model("qwen2.5-coder:7b", 4.4);
        m.parameter_size = Some("7.6B".into());
        assert!(agent_advice(&m).unwrap().contains("7.6B"));
        m.parameter_size = Some("30.5B".into());
        assert!(agent_advice(&m).is_none());
        m.supports_tools = Some(false);
        assert!(agent_advice(&m).unwrap().contains("tools"));
        m.parameter_size = Some("494M".into());
        assert_eq!(parameters_billions(&m), Some(0.494));
    }

    #[test]
    fn plans_downloads_for_the_machine() {
        // CPU-only laptop with 32 GB: 7B chat, 1.5B completions, embeddings; no agent.
        let plan = setup_plan(&hw(32, vec![]), &["qwen2.5-coder:7b".into(), "embeddinggemma:latest".into()]);
        let names: Vec<_> = plan.pulls.iter().map(|p| (p.model.as_str(), p.role, p.installed)).collect();
        assert_eq!(
            names,
            [("qwen2.5-coder:7b", "chat", true), ("qwen2.5-coder:1.5b", "completion", false), ("embeddinggemma", "embedding", true)]
        );
        assert!(!plan.agent_ok && plan.agent_note.is_some());
        // 24 GB GPU: the 30B agent model and the 3B completion model.
        let gpu = Gpu { name: "RTX 4090".into(), memory_bytes: 24 * G, unified: false };
        let plan = setup_plan(&hw(64, vec![gpu]), &[]);
        assert_eq!(plan.pulls[0].model, "qwen3-coder:30b");
        assert_eq!(plan.pulls[1].model, "qwen2.5-coder:3b");
        assert!(plan.agent_ok);
        // 4 GB of RAM: the smallest of each.
        let plan = setup_plan(&hw(4, vec![]), &[]);
        assert_eq!(plan.pulls[0].model, "qwen2.5-coder:1.5b");
        assert_eq!(plan.pulls[1].model, "qwen2.5-coder:0.5b");
    }

    #[test]
    fn skips_embedding_and_reports() {
        let h = hw(32, vec![]);
        let mut e = model("nomic-embed-text", 0.3);
        e.embedding_only = true;
        let report = build_report(h, vec![e, model("qwen2.5-coder:7b", 4.4)], vec![]);
        assert_eq!(report.recommended.as_deref(), Some("qwen2.5-coder:7b"));
        assert!(report.markdown.contains("not for chat"));
    }
}
