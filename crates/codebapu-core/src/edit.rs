//! Inline edits: rewrite a selection, or write code at the cursor, from an
//! instruction. The editor shows the result in place to accept or reject.

use serde::Deserialize;

use crate::{Message, Role};

/// Text around the selection the model sees, so the edit fits its context.
const CONTEXT_BEFORE: usize = 4_000;
const CONTEXT_AFTER: usize = 2_000;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditRequest {
    pub model: String,
    pub instruction: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub language: String,
    /// The code before the selection.
    #[serde(default)]
    pub prefix: String,
    /// The code to rewrite; empty to write new code at the cursor.
    #[serde(default)]
    pub selection: String,
    #[serde(default)]
    pub suffix: String,
    /// Compiler or linter messages for the selection, for "fix this".
    #[serde(default)]
    pub diagnostics: Vec<String>,
}

fn tail(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    // Start on a whole line.
    match s[start..].find('\n') {
        Some(nl) => &s[start + nl + 1..],
        None => &s[start..],
    }
}

fn head(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    match s[..end].rfind('\n') {
        Some(nl) => &s[..nl],
        None => &s[..end],
    }
}

/// The chat messages for an edit. `rules` are the project's own rules.
pub fn edit_messages(req: &EditRequest, rules: Option<&str>) -> Vec<Message> {
    let mut system = String::from(
        "You are CodeBapu, editing code in the user's editor on their own machine. \
         Reply with only the new code, in one fenced code block, and nothing else: \
         no explanation before or after. Keep the indentation of the surrounding code. \
         Change only what the instruction asks for.",
    );
    if let Some(rules) = rules {
        system.push_str("\n\nProject rules to follow:\n");
        system.push_str(rules);
    }
    let lang = &req.language;
    let mut user = format!("File: `{}`\n\n", req.path);
    user.push_str(&format!("Code before:\n```{lang}\n{}\n```\n\n", tail(&req.prefix, CONTEXT_BEFORE)));
    if req.selection.is_empty() {
        user.push_str("<-- write the new code here, between the code before and the code after -->\n\n");
    } else {
        user.push_str(&format!("Code to rewrite:\n```{lang}\n{}\n```\n\n", req.selection));
    }
    user.push_str(&format!("Code after:\n```{lang}\n{}\n```\n\n", head(&req.suffix, CONTEXT_AFTER)));
    if !req.diagnostics.is_empty() {
        user.push_str("Problems reported in this code:\n");
        for d in &req.diagnostics {
            user.push_str(&format!("- {d}\n"));
        }
        user.push('\n');
    }
    let what = if req.selection.is_empty() { "the new code to insert" } else { "the rewritten code, replacing all of the code to rewrite" };
    user.push_str(&format!("Instruction: {}\n\nReply with {what}.", req.instruction.trim()));
    vec![Message { role: Role::System, content: system }, Message { role: Role::User, content: user }]
}

/// The code from a reply: the first fenced block, or all of it without
/// fences. Keeps the selection's trailing newline, so lines stay apart.
pub fn extract_code(reply: &str, selection: &str) -> String {
    let reply = reply.replace("\r\n", "\n");
    let mut code = match reply.find("```") {
        Some(open) => {
            let body = &reply[open + 3..];
            // Skip the language tag line.
            let body = body.split_once('\n').map_or("", |(_, rest)| rest);
            match body.find("\n```").or_else(|| body.strip_prefix("```").map(|_| 0)) {
                Some(close) => body[..close].to_owned(),
                None => body.trim_end_matches('`').to_owned(),
            }
        }
        None => reply.trim_matches('\n').to_owned(),
    };
    let code_trimmed = code.trim_end_matches('\n').len();
    code.truncate(code_trimmed);
    if selection.ends_with('\n') {
        code.push('\n');
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_fenced_code() {
        let reply = "Here you go:\n```rust\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n```\nThis adds.";
        assert_eq!(extract_code(reply, "fn add() {}\n"), "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n");
        assert_eq!(extract_code("    x += 1", "    x -= 1"), "    x += 1");
        assert_eq!(extract_code("```\nonly\n```", ""), "only");
        // A reply cut off before its closing fence.
        assert_eq!(extract_code("```py\nprint(1)\n", ""), "print(1)");
    }

    #[test]
    fn prompts_carry_context_rules_and_problems() {
        let req = EditRequest {
            model: "m".into(),
            instruction: "fix it".into(),
            path: "src/a.rs".into(),
            language: "rust".into(),
            prefix: "fn main() {\n".into(),
            selection: "    let x: u8 = -1;\n".into(),
            suffix: "}\n".into(),
            diagnostics: vec!["error[E0600]: cannot apply unary operator `-` to type `u8`".into()],
        };
        let m = edit_messages(&req, Some("Use i64 for counters."));
        assert!(m[0].content.contains("Use i64 for counters."));
        assert!(m[1].content.contains("Code to rewrite:\n```rust\n    let x: u8 = -1;"));
        assert!(m[1].content.contains("E0600"));
        assert!(m[1].content.ends_with("replacing all of the code to rewrite."));
        let insert = EditRequest { selection: String::new(), diagnostics: vec![], ..req };
        assert!(edit_messages(&insert, None)[1].content.contains("write the new code here"));
    }

    #[test]
    fn context_is_cut_on_line_boundaries() {
        let long = "line\n".repeat(2_000);
        assert!(tail(&long, 100).starts_with("line"));
        assert!(head(&long, 100).ends_with("line"));
    }
}
