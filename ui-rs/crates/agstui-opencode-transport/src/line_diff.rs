//! A unified diff of two texts, for a change reported as its text before and after.

const CONTEXT_LINES: usize = 3;

/// One hunk from the first to the last line that differs, with the lines around it. `None` when
/// the texts are equal.
pub(crate) fn unified_diff(old: &str, new: &str) -> Option<String> {
    if old == new {
        return None;
    }
    let old: Vec<&str> = old.split_inclusive('\n').collect();
    let new: Vec<&str> = new.split_inclusive('\n').collect();
    let same_start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let shorter = old.len().min(new.len());
    let same_end = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(shorter - same_start)
        .take_while(|(a, b)| a == b)
        .count();
    let start = same_start.saturating_sub(CONTEXT_LINES);
    let after = same_end.min(CONTEXT_LINES);
    let old_changed = old.len() - same_end;
    let new_changed = new.len() - same_end;
    let range = |changed: usize| {
        let count = changed + after - start;
        // A side without lines names the line before it.
        format!("{},{count}", if count == 0 { start } else { start + 1 })
    };
    let mut patch = format!("@@ -{} +{} @@\n", range(old_changed), range(new_changed));
    let mut write = |sign: char, lines: &[&str], from: usize, to: usize| {
        for line in lines.iter().take(to).skip(from) {
            patch.push(sign);
            patch.push_str(line);
            if !line.ends_with('\n') {
                patch.push_str("\n\\ No newline at end of file\n");
            }
        }
    };
    write(' ', &old, start, same_start);
    write('-', &old, same_start, old_changed);
    write('+', &new, same_start, new_changed);
    write(' ', &old, old_changed, old_changed + after);
    Some(patch)
}

/// Whether a patch has anything to draw.
pub(crate) fn has_hunk(patch: &str) -> bool {
    patch.lines().any(|line| line.starts_with("@@"))
}

/// Lines a patch adds and removes, counted inside its hunks only.
pub(crate) fn changed_lines(patch: &str) -> (usize, usize) {
    patch
        .lines()
        .skip_while(|line| !line.starts_with("@@"))
        .fold((0, 0), |(added, removed), line| {
            match line.as_bytes().first() {
                Some(b'+') => (added + 1, removed),
                Some(b'-') => (added, removed + 1),
                _ => (added, removed),
            }
        })
}

#[cfg(test)]
#[path = "line_diff_test.rs"]
mod tests;
