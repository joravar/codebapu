//! Inline code completion: shapes the request and cleans the model's answer
//! so it fits between the text before and after the cursor.
//!
//! Models asked to fill in the middle often keep going past the gap: they
//! repeat the closing brace that already follows the cursor, then invent more
//! code. [`clean`] cuts the answer where it starts to repeat the suffix.

use serde::Deserialize;

use crate::{FimRequest, RelatedFile};

const MAX_LINES: usize = 16;
/// Context from other files is kept small: on a CPU every token of prompt
/// costs time on each keystroke pause.
const RELATED_FILE_CHARS: usize = 2_000;
const RELATED_TOTAL_CHARS: usize = 5_000;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionRequest {
    pub model: String,
    /// Text before the cursor (the caller sends a bounded window).
    pub prefix: String,
    /// Text after the cursor.
    pub suffix: String,
    /// Workspace-relative path of the file being edited.
    #[serde(default)]
    pub path: Option<String>,
    /// Other open files, most relevant first.
    #[serde(default)]
    pub related: Vec<RelatedFile>,
}

/// Trims related files to a budget: the start of each file (imports, types
/// and signatures say the most), most relevant first, and returns them with
/// the most relevant last, nearest the cursor.
fn budget_related(related: Vec<RelatedFile>) -> Vec<RelatedFile> {
    let mut left = RELATED_TOTAL_CHARS;
    let mut kept = Vec::new();
    for mut f in related {
        if left < 200 {
            break;
        }
        let cap = RELATED_FILE_CHARS.min(left);
        if f.text.len() > cap {
            let mut end = cap;
            while !f.text.is_char_boundary(end) {
                end -= 1;
            }
            // End on a whole line.
            end = f.text[..end].rfind('\n').map_or(end, |i| i + 1);
            f.text.truncate(end);
        }
        left -= f.text.len().min(left);
        kept.push(f);
    }
    kept.reverse();
    kept
}

/// How to ask for a completion at this cursor position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The cursor has code after it on the same line: complete that line only.
    pub single_line: bool,
    pub max_tokens: u32,
    pub stop: Vec<String>,
}

fn rest_of_line(suffix: &str) -> &str {
    suffix.split('\n').next().unwrap_or("").trim_end_matches('\r')
}

fn has_brackets(s: &str) -> bool {
    s.chars().any(|c| "()[]{}".contains(c))
}

/// True when `s` closes a bracket it never opened.
fn closes_unopened(s: &str) -> bool {
    let mut depth = [0i32; 3];
    for c in s.chars() {
        let (i, d) = match c {
            '(' => (0, 1),
            ')' => (0, -1),
            '[' => (1, 1),
            ']' => (1, -1),
            '{' => (2, 1),
            '}' => (2, -1),
            _ => continue,
        };
        depth[i] += d;
        if depth[i] < 0 {
            return true;
        }
    }
    false
}

pub fn plan(suffix: &str) -> Plan {
    if rest_of_line(suffix).trim().is_empty() {
        Plan { single_line: false, max_tokens: 96, stop: vec!["\n\n\n".into()] }
    } else {
        Plan { single_line: true, max_tokens: 32, stop: vec!["\n".into()] }
    }
}

pub fn fim_request(req: CompletionRequest, plan: &Plan) -> FimRequest {
    FimRequest {
        model: req.model,
        prefix: req.prefix,
        suffix: req.suffix,
        max_tokens: plan.max_tokens,
        stop: plan.stop.clone(),
        path: req.path,
        related: budget_related(req.related),
    }
}

/// The repository-level fill-in-the-middle prompt Qwen coder models were
/// trained on: other files first, then the file being edited around the gap.
pub fn qwen_repo_prompt(req: &FimRequest) -> String {
    let mut p = String::from("<|repo_name|>workspace\n");
    for f in &req.related {
        p.push_str("<|file_sep|>");
        p.push_str(&f.path);
        p.push('\n');
        p.push_str(&f.text);
        if !f.text.ends_with('\n') {
            p.push('\n');
        }
    }
    p.push_str("<|file_sep|>");
    p.push_str(req.path.as_deref().unwrap_or("current_file"));
    p.push('\n');
    p.push_str("<|fim_prefix|>");
    p.push_str(&req.prefix);
    p.push_str("<|fim_suffix|>");
    p.push_str(&req.suffix);
    p.push_str("<|fim_middle|>");
    p
}

/// Whether a model understands [`qwen_repo_prompt`].
pub fn uses_qwen_fim(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("qwen") && m.contains("coder")
}

/// Trims a raw model answer so that inserting it at the cursor reads well.
pub fn clean(raw: &str, suffix: &str, plan: &Plan) -> String {
    let raw = raw.replace("\r\n", "\n");
    let line_rest = rest_of_line(suffix);

    if plan.single_line {
        let mut text = raw.split('\n').next().unwrap_or("").trim_end().to_owned();
        // `foo(|)`: models often write the `)` that is already there.
        let rest = line_rest.trim();
        if !rest.is_empty() {
            if has_brackets(rest) {
                // Cut at the first copy of `rest` that closes more than the
                // answer opened: that one belongs to the existing code.
                let cut = text
                    .match_indices(rest)
                    .map(|(pos, _)| pos)
                    .find(|&pos| closes_unopened(&text[..pos + rest.len()]));
                if let Some(pos) = cut {
                    text.truncate(pos);
                }
            } else if let Some(stripped) = text.strip_suffix(rest) {
                // `let x = |;` answered with `5;`
                text = stripped.to_owned();
            }
        }
        return text.trim_end().to_owned();
    }

    // Multi-line: stop at the first line that repeats the next non-blank line
    // after the cursor, matched with its indentation so an inner `}` is kept.
    let next_suffix_line = suffix
        .split('\n')
        .skip(1)
        .map(|l| l.trim_end_matches('\r').trim_end())
        .find(|l| !l.trim().is_empty());
    let mut kept: Vec<&str> = Vec::new();
    for (i, line) in raw.split('\n').enumerate() {
        if i > 0 && Some(line.trim_end()) == next_suffix_line {
            break;
        }
        // A closing code fence: the model has left the code and starts explaining.
        if line.trim_start().starts_with("```") {
            break;
        }
        if kept.len() == MAX_LINES {
            break;
        }
        kept.push(line);
    }
    kept.join("\n").trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_single_or_multi_line() {
        assert!(!plan("\n}\n").single_line);
        assert!(!plan("").single_line);
        assert!(!plan("   \n}").single_line);
        assert!(plan(")\n}").single_line);
    }

    #[test]
    fn stops_where_the_model_starts_explaining() {
        // Measured from qwen2.5-coder:1.5b at the end of a Python file.
        let raw = "if n < 2:
        return n
    return fib(n-1)
```

This Python code defines";
        let p = plan("
");
        assert_eq!(clean(raw, "
", &p), "if n < 2:
        return n
    return fib(n-1)");
    }

    #[test]
    fn cuts_where_the_answer_repeats_the_suffix() {
        // Measured from qwen2.5-coder:7b on `fn add(a: i32, b: i32) -> i32 {\n    |\n}\n`.
        let raw = "a + b\n}\n\nfn main() {\n    let result = add(5, 3);\n";
        let p = plan("\n}\n");
        assert_eq!(clean(raw, "\n}\n", &p), "a + b");
    }

    #[test]
    fn keeps_inner_closing_braces() {
        let suffix = "\n}\n";
        let raw = "if x {\n        y();\n    }\n    z()\n}\nfn extra() {}";
        assert_eq!(clean(raw, suffix, &plan(suffix)), "if x {\n        y();\n    }\n    z()");
    }

    #[test]
    fn single_line_drops_existing_closer() {
        let suffix = ")\n";
        let p = plan(suffix);
        assert_eq!(clean("a, b)", suffix, &p), "a, b");
        assert_eq!(clean("a, b); more\nnext", suffix, &p), "a, b");
        assert_eq!(clean("x + 1", suffix, &p), "x + 1");
        // The answer's own parentheses stay.
        assert_eq!(clean("foo(x)", suffix, &p), "foo(x)");
        assert_eq!(clean("foo(x))", suffix, &p), "foo(x)");
        assert_eq!(clean("foo(x) + 1", suffix, &p), "foo(x) + 1");
        let semi = ";\n";
        assert_eq!(clean("5;", semi, &plan(semi)), "5");
    }

    #[test]
    fn limits_length_and_handles_crlf() {
        let raw = (0..40).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\r\n");
        let out = clean(&raw, "", &plan(""));
        assert_eq!(out.lines().count(), MAX_LINES);
        assert!(!out.contains('\r'));
        assert_eq!(clean("   \n  ", "", &plan("")), "");
    }
}
