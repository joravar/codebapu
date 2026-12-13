//! Git, for commit messages and reviews: the diff, and the prompt for a
//! message describing it.

use std::path::Path;

use crate::{Message, Role};

/// Enough diff for a good message without crowding the context.
const MAX_DIFF: usize = 24_000;

pub struct Diff {
    pub text: String,
    /// True when this is what is staged; false for unstaged changes.
    pub staged: bool,
    /// True when the diff was cut to fit.
    pub truncated: bool,
}

async fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(root).args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let out = cmd.output().await.map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {}: {}", args.join(" "), err.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The staged changes, or the unstaged ones when nothing is staged (or when
/// `staged` is false). New untracked files are listed by name.
pub async fn diff(root: &Path, staged: bool) -> Result<Diff, String> {
    let base = ["diff", "--no-color", "--no-ext-diff", "-U3"];
    let mut text = String::new();
    let mut is_staged = false;
    if staged {
        text = git(root, &[&base[..], &["--cached"]].concat()).await?;
        is_staged = !text.trim().is_empty();
    }
    if text.trim().is_empty() {
        text = git(root, &base).await?;
        let untracked = git(root, &["ls-files", "--others", "--exclude-standard"]).await.unwrap_or_default();
        let new: Vec<&str> = untracked.lines().filter(|l| !l.is_empty()).take(50).collect();
        if !new.is_empty() {
            text.push_str("\nNew files not yet added to git:\n");
            for f in new {
                text.push_str(&format!("  {f}\n"));
            }
        }
    }
    let (text, truncated) = cut(&text, MAX_DIFF);
    Ok(Diff { text, staged: is_staged, truncated })
}

/// Cuts a diff at a file boundary near `max` bytes.
fn cut(diff: &str, max: usize) -> (String, bool) {
    if diff.len() <= max {
        return (diff.to_owned(), false);
    }
    let mut end = max;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    let end = diff[..end].rfind("\ndiff --git ").map_or(end, |p| p + 1);
    (format!("{}\n… (diff cut to fit; more files changed)\n", &diff[..end]), true)
}

/// Messages asking for a commit message for `diff`. `recent` are recent
/// commit subjects, so the message matches the project's style.
pub fn commit_message_prompt(diff: &str, recent: &str, rules: Option<&str>) -> Vec<Message> {
    let mut system = String::from(
        "You write git commit messages. Reply with only the message: a subject line of at most 72 characters \
         in the imperative mood (\"Add\", \"Fix\", not \"Added\"), then, if the change needs it, a blank line and \
         a short body explaining what changed and why, wrapped at 72 columns. No code fences, no quotes, no preamble.",
    );
    if !recent.trim().is_empty() {
        system.push_str("\n\nMatch the style of this project's recent subjects:\n");
        system.push_str(recent.trim());
    }
    if let Some(rules) = rules {
        system.push_str("\n\nProject rules:\n");
        system.push_str(rules);
    }
    vec![
        Message { role: Role::System, content: system },
        Message { role: Role::User, content: format!("Write the commit message for this change:\n\n{diff}") },
    ]
}

/// Recent commit subjects, newest first (empty in a new repository).
pub async fn recent_subjects(root: &Path) -> String {
    git(root, &["log", "-n", "10", "--format=%s"]).await.unwrap_or_default()
}

/// The message from a reply: without fences, quotes or a "Commit message:" label.
pub fn clean_commit_message(reply: &str) -> String {
    let mut text = reply.trim().to_owned();
    if text.starts_with("```") {
        text = text.lines().skip(1).take_while(|l| !l.starts_with("```")).collect::<Vec<_>>().join("\n");
    }
    for label in ["Commit message:", "commit message:"] {
        if let Some(rest) = text.trim_start().strip_prefix(label) {
            text = rest.to_owned();
        }
    }
    let text = text.trim();
    let text = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')).unwrap_or(text);
    text.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_commit_messages() {
        assert_eq!(clean_commit_message("```\nFix add\n\nIt subtracted.\n```"), "Fix add\n\nIt subtracted.");
        assert_eq!(clean_commit_message("Commit message: Add tests"), "Add tests");
        assert_eq!(clean_commit_message("\"Fix typo\"\n"), "Fix typo");
    }

    #[test]
    fn cuts_diffs_between_files() {
        let one = "diff --git a/a b/a\n+x\n".repeat(10);
        let (text, cut_it) = cut(&one, 50);
        assert!(cut_it);
        assert!(text.starts_with("diff --git a/a"));
        assert!(text.contains("diff cut to fit"));
        assert_eq!(cut("small", 50), ("small".to_owned(), false));
    }

    #[test]
    fn reads_a_real_repository() {
        let dir = std::env::temp_dir().join(format!("codebapu-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        if rt.block_on(git(&dir, &["init", "-q"])).is_err() {
            return; // no git on this machine
        }
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        rt.block_on(git(&dir, &["add", "a.txt"])).unwrap();
        let d = rt.block_on(diff(&dir, true)).unwrap();
        assert!(d.staged);
        assert!(d.text.contains("+one"));
        std::fs::write(dir.join("b.txt"), "two\n").unwrap();
        let d = rt.block_on(diff(&dir, false)).unwrap();
        assert!(!d.staged);
        assert!(d.text.contains("b.txt"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
