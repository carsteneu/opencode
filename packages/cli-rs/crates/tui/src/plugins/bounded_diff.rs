//! Bounded patch rendering: an oversized patch is summarized, never cut to a partial patch.
//!
//! Port of the TS fork's `util/diff-preview.ts` (limits and head/tail preview)
//! and `component/bounded-diff.tsx`. The measurement counts additions and
//! deletions inside declared hunk ranges only, so `+`/`-` lines in a file body
//! outside any hunk never inflate the count. The Rust diff viewer's own
//! loading bounds stay where they are; this module is the fork's preview
//! contract for callers that mount a patch whole.

/// The fork's diff preview budgets (`DIFF_PREVIEW_LIMITS`).
pub const MAX_PATCH_BYTES: usize = 100 * 1024;
pub const MAX_CHANGED_LINES: usize = 500;
pub const MAX_PREVIEW_LINES: usize = 40;
pub const MAX_PREVIEW_CHARS: usize = 8192;
pub const MAX_SET_FILES: usize = 20;
pub const MAX_SET_BYTES: usize = 256 * 1024;
pub const MAX_FILE_TREE_FILES: usize = 500;

const OMISSION: &str = "... diff omitted ...";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffMeasure {
    pub bytes: usize,
    pub additions: usize,
    pub deletions: usize,
    pub changed_lines: usize,
    pub total_lines: usize,
    pub limited: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffPreview {
    pub measure: DiffMeasure,
    pub preview: String,
}

/// `measureDiff`: byte size, hunk-scoped add/delete counts, and the limit verdict.
pub fn measure_diff(diff: &str) -> DiffMeasure {
    let bytes = diff.len();
    let mut additions = 0usize;
    let mut deletions = 0usize;
    let mut total_lines = 0usize;
    let mut old_lines = 0usize;
    let mut new_lines = 0usize;
    for line in diff.lines() {
        total_lines += 1;
        if line.starts_with("@@") {
            if let Some((old, new)) = hunk_counts(line) {
                old_lines = old;
                new_lines = new;
            }
        } else if line.starts_with('+') && new_lines > 0 {
            additions += 1;
            new_lines -= 1;
        } else if line.starts_with('-') && old_lines > 0 {
            deletions += 1;
            old_lines -= 1;
        } else if line.starts_with(' ') {
            if old_lines > 0 {
                old_lines -= 1;
            }
            if new_lines > 0 {
                new_lines -= 1;
            }
        }
    }
    let changed_lines = additions + deletions;
    DiffMeasure {
        bytes,
        additions,
        deletions,
        changed_lines,
        total_lines,
        limited: bytes > MAX_PATCH_BYTES || changed_lines > MAX_CHANGED_LINES,
    }
}

/// The declared `(old, new)` counts of a hunk header like `@@ -1,3 +1,4 @@`.
fn hunk_counts(line: &str) -> Option<(usize, usize)> {
    let (rest, _) = line.strip_prefix("@@")?.split_once("@@")?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    let count = |part: &str| -> Option<usize> {
        let part = part.strip_prefix('-').or_else(|| part.strip_prefix('+'))?;
        match part.split_once(',') {
            Some((_, count)) => count.parse().ok(),
            None => Some(1),
        }
    };
    Some((count(parts[0])?, count(parts[1])?))
}

/// `createDiffPreview`: the measurement plus a head/tail preview that omits the middle.
pub fn create_diff_preview(diff: &str) -> DiffPreview {
    let measure = measure_diff(diff);
    let preview = preview_of(diff, measure.total_lines);
    DiffPreview { measure, preview }
}

fn preview_of(diff: &str, total_lines: usize) -> String {
    if total_lines <= MAX_PREVIEW_LINES && diff.chars().count() <= MAX_PREVIEW_CHARS {
        return diff.to_owned();
    }
    let content = MAX_PREVIEW_CHARS.saturating_sub(OMISSION.chars().count() + 2);
    let head_chars = (content + 1) / 2;
    let tail_chars = content - head_chars;
    let head = head_slice(diff, head_chars);
    let tail = tail_slice(diff, tail_chars);
    let sep = if head.ends_with('\n') { "" } else { "\n" };
    format!("{head}{sep}{OMISSION}\n{tail}")
}

fn head_slice(diff: &str, max_chars: usize) -> String {
    let mut boundary = diff.char_indices().nth(max_chars).map_or(diff.len(), |(index, _)| index);
    // Keep a surrogate pair together in UTF-16 terms; in Rust chars are whole,
    // so the boundary is always a char boundary already.
    if boundary > diff.len() {
        boundary = diff.len();
    }
    suffix_lines_head(&diff[..boundary])
}

/// The head keeps at most `headLines` lines (19 of the 40), as TS does.
fn suffix_lines_head(head: &str) -> String {
    let head_lines = (MAX_PREVIEW_LINES - 1) / 2;
    let mut seen = 0usize;
    for (index, ch) in head.char_indices() {
        if ch == '\n' {
            seen += 1;
            if seen == head_lines {
                return head[..=index].to_owned();
            }
        }
    }
    head.to_owned()
}

fn tail_slice(diff: &str, max_chars: usize) -> String {
    let tail_lines = MAX_PREVIEW_LINES - (MAX_PREVIEW_LINES - 1) / 2 - 1;
    let trimmed = diff.strip_suffix('\n').unwrap_or(diff);
    let mut line_boundary = 0usize;
    let mut seen = 0usize;
    for (index, ch) in trimmed.char_indices().rev() {
        if ch == '\n' {
            seen += 1;
            if seen == tail_lines {
                line_boundary = index + 1;
                break;
            }
        }
    }
    let char_boundary = diff.len().saturating_sub(max_chars);
    // Advance to a char boundary (the TS safe-tail shifts past a split pair / CRLF).
    let mut at = char_boundary.min(diff.len());
    while at < diff.len() && !diff.is_char_boundary(at) {
        at += 1;
    }
    diff[at.max(line_boundary)..].to_owned()
}

/// `shouldLimitDiffSet`: file count or total bytes over budget.
pub fn should_limit_diff_set(patches: &[Option<&str>]) -> bool {
    if patches.len() > MAX_SET_FILES {
        return true;
    }
    patches.iter().map(|patch| patch.map_or(0, str::len)).sum::<usize>() > MAX_SET_BYTES
}

/// `summarizeDiffSet`: per-patch measurements, totals, and the whole-set verdict.
pub fn summarize_diff_set(patches: &[&str]) -> SummarizedSet {
    let measured: Vec<DiffMeasure> = patches.iter().map(|patch| measure_diff(patch)).collect();
    let totals = measured.iter().fold((0usize, 0usize, 0usize), |(bytes, adds, dels), item| {
        (bytes + item.bytes, adds + item.additions, dels + item.deletions)
    });
    let limited = patches.len() > MAX_SET_FILES || totals.0 > MAX_SET_BYTES || measured.iter().any(|item| item.limited);
    SummarizedSet { measured, bytes: totals.0, additions: totals.1, deletions: totals.2, limited }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SummarizedSet {
    pub measured: Vec<DiffMeasure>,
    pub bytes: usize,
    pub additions: usize,
    pub deletions: usize,
    pub limited: bool,
}

/// `formatDiffBytes`: `512 B`, `1.0 KiB`, `2.5 MiB`, …
pub fn format_diff_bytes(bytes: usize) -> String {
    let value = bytes as f64;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KiB", "MiB", "GiB"];
    let mut index = ((value.log2() / 10.0) as usize).saturating_sub(1);
    if index >= units.len() {
        index = units.len() - 1;
    }
    let amount = value / 1024f64.powi(index as i32 + 1);
    let decimals = if amount < 10.0 { 1 } else { 0 };
    let rounded = (amount * 10f64.powi(decimals)).round() / 10f64.powi(decimals);
    let text =
        if decimals == 1 && rounded.fract() != 0.0 { format!("{rounded:.1}") } else { format!("{}", rounded as i64) };
    format!("{} {}", text.trim_end_matches(".0"), units[index])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(additions: usize, deletions: usize) -> String {
        let mut out = format!("@@ -1,{} +1,{} @@\n", deletions + 1, additions + 1);
        for _ in 0..deletions {
            out.push_str("-old\n");
        }
        for _ in 0..additions {
            out.push_str("+new\n");
        }
        out.push_str(" ctx\n");
        out
    }

    #[test]
    fn counts_only_inside_declared_hunks() {
        let diff = "@@ -1,2 +1,2 @@\n-old\n+new\n ctx\n+outside-the-hunk\n";
        let measured = measure_diff(diff);
        assert_eq!(measured.additions, 1);
        assert_eq!(measured.deletions, 1);
        assert_eq!(measured.changed_lines, 2);
        assert!(!measured.limited);
    }

    #[test]
    fn a_plus_line_without_any_hunk_is_not_an_addition() {
        let measured = measure_diff("+just text\n-not a diff\n");
        assert_eq!(measured.additions, 0);
        assert_eq!(measured.deletions, 0);
    }

    #[test]
    fn limits_match_the_ts_budgets() {
        assert!(measure_diff(&patch(MAX_CHANGED_LINES + 1, 0)).limited);
        assert!(!measure_diff(&patch(MAX_CHANGED_LINES, 0)).limited);
        let big = format!("@@ -1,1 +1,1 @@\n{}", "x".repeat(MAX_PATCH_BYTES));
        assert!(measure_diff(&big).limited);
        assert_eq!(MAX_FILE_TREE_FILES, 500);
    }

    #[test]
    fn the_preview_keeps_head_and_tail_and_marks_the_omission() {
        let diff: String = (0..100).map(|line| format!("line {line}\n")).collect();
        let preview = create_diff_preview(&diff);
        assert!(preview.preview.contains(OMISSION), "{}", preview.preview);
        assert!(preview.preview.starts_with("line 0\n"), "{}", preview.preview);
        assert!(preview.preview.ends_with("line 99\n"), "{}", preview.preview);
        assert!(preview.preview.chars().count() <= MAX_PREVIEW_CHARS);
    }

    #[test]
    fn a_small_patch_previews_whole() {
        let diff = patch(2, 1);
        assert_eq!(create_diff_preview(&diff).preview, diff);
    }

    #[test]
    fn set_verdicts_cover_count_bytes_and_single_limit() {
        let one = patch(1, 1);
        let patches: Vec<&str> = vec![&one];
        assert!(!summarize_diff_set(&patches).limited);
        let many: Vec<String> = (0..=MAX_SET_FILES).map(|_| patch(1, 1)).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(summarize_diff_set(&refs).limited);
        assert!(should_limit_diff_set(&[Some("x".repeat(MAX_SET_BYTES + 1).leak())]));
    }

    #[test]
    fn byte_formatting_matches_ts() {
        assert_eq!(format_diff_bytes(512), "512 B");
        assert_eq!(format_diff_bytes(1024), "1 KiB");
        assert_eq!(format_diff_bytes(1536), "1.5 KiB");
        assert_eq!(format_diff_bytes(10 * 1024 * 1024), "10 MiB");
    }
}
