//! Pure inbound text sanitizer for auto-derived bot worker item titles.
//!
//! Strips local filesystem paths, worktree/cwd directives, and Korean/English
//! role preambles from incoming worker prompts before building a short item
//! title. Produces no outbound daemon messages.

/// Returns `true` when `token` looks like an absolute, home-relative, relative,
/// or Windows drive-letter filesystem path.
pub(crate) fn looks_like_fs_path_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | '(' | ')' | '[' | ']' | ',' | ';' | '.'
        )
    });
    trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || matches!(
            trimmed.as_bytes(),
            [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
        )
}

/// Removes worktree/cwd/repo directives and filesystem path tokens from a
/// single clause of an inbound worker prompt or title.
pub(crate) fn strip_paths_and_worktree_tokens(line: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut skip_next_path = false;
    for raw_tok in line.split_whitespace() {
        let lower = raw_tok
            .trim_matches(|c: char| matches!(c, ':' | '=' | ',' | '.' | '(' | ')' | '`'))
            .to_ascii_lowercase();
        if skip_next_path {
            skip_next_path = false;
            if looks_like_fs_path_token(raw_tok) {
                continue;
            }
        }
        if matches!(
            lower.as_str(),
            "worktree" | "cwd" | "repo" | "repository" | "dir" | "path"
        ) {
            skip_next_path = true;
            continue;
        }
        if lower.starts_with("worktree=")
            || lower.starts_with("cwd=")
            || lower.starts_with("repo=")
            || lower.starts_with("path=")
            || looks_like_fs_path_token(raw_tok)
        {
            continue;
        }
        kept.push(raw_tok);
    }
    kept.join(" ")
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '.' | ':' | '-' | ',' | ';'))
        .to_owned()
}

/// Returns `true` when `text` is merely a persona/role preamble (Korean or
/// English) rather than the actual deliverable description.
pub(crate) fn is_worker_role_preamble(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    trimmed.ends_with("작업자")
        || trimmed.ends_with("워커")
        || trimmed.ends_with("담당자")
        || lower.starts_with("you are ")
        || lower.starts_with("act as ")
}
