//! Pure fuzzy file matching, UTF-8/char-safe match-span extraction and deep-search result model.
//! No Win32 calls and no filesystem I/O here.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchScope {
    #[default]
    ThisFolder,
    Subfolders,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    pub score: u32,
    /// Strictly ascending character indices into the matched target text.
    pub positions: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeepResult {
    pub name: String,
    pub path: PathBuf,
    pub rel_dir: String,
    pub folder: bool,
    pub hidden: bool,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub score: u32,
    pub positions: Vec<usize>,
}

fn is_separator(ch: char) -> bool {
    matches!(ch, ' ' | '-' | '_' | '.' | '/' | '\\')
}

fn is_camel_boundary(prev: char, cur: char) -> bool {
    prev.is_lowercase() && cur.is_uppercase()
}

/// Convert sorted character positions into half-open `(start, end)` highlight spans.
pub fn match_spans(positions: &[usize]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut iter = positions.iter().copied();
    let Some(mut start) = iter.next() else {
        return spans;
    };
    let mut end = start + 1;
    for pos in iter {
        if pos == end {
            end += 1;
        } else if pos > end {
            spans.push((start, end));
            start = pos;
            end = pos + 1;
        }
    }
    spans.push((start, end));
    spans
}

/// Compute the relative directory subtitle from `root` to `item_path`'s parent.
/// Returns an empty string when the item lives directly inside `root`.
pub fn relative_dir(root: &Path, item_path: &Path) -> String {
    let Some(parent) = item_path.parent() else {
        return String::new();
    };
    let Ok(rel) = parent.strip_prefix(root) else {
        return String::new();
    };
    if rel.as_os_str().is_empty() {
        String::new()
    } else {
        rel.to_string_lossy().replace('/', "\\")
    }
}

/// Case-insensitive fuzzy match returning a ranking score and char-safe highlight indices into
/// `text`. Exact > prefix > word-boundary substring > substring > boundary-aware subsequence.
pub fn fuzzy_match(query: &str, text: &str) -> Option<FuzzyMatch> {
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return Some(FuzzyMatch { score: 0, positions: Vec::new() });
    }
    let q: Vec<char> = q_trimmed.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect();
    let orig: Vec<char> = text.chars().collect();
    if q.len() > orig.len() {
        return None;
    }
    let lower: Vec<char> = orig.iter().map(|&c| c.to_lowercase().next().unwrap_or(c)).collect();

    // 1. Best contiguous substring match (preferring exact, prefix, word boundary, then earliest).
    let mut best_sub: Option<(u32, usize)> = None;
    for start in 0..=(lower.len() - q.len()) {
        if lower[start..start + q.len()] == q[..] {
            let mut score = 1_200u32.saturating_sub((start as u32).saturating_mul(6));
            if start == 0 {
                score += 220;
                if q.len() == lower.len() {
                    score += 400;
                }
            } else if is_separator(orig[start - 1]) {
                score += 95;
            } else if is_camel_boundary(orig[start - 1], orig[start]) {
                score += 55;
            }
            // Prefer tighter matches (shorter target names) on equal starts.
            let extra = (lower.len() - q.len()).min(120) as u32;
            score = score.saturating_sub(extra);
            if best_sub.is_none_or(|(best_s, _)| score > best_s) {
                best_sub = Some((score, start));
            }
        }
    }
    if let Some((score, start)) = best_sub {
        return Some(FuzzyMatch { score: score.max(1), positions: (start..start + q.len()).collect() });
    }

    // 2. Subsequence match: boundary-aware DP for bounded inputs, greedy fallback for long inputs.
    if q.len() <= 64 && lower.len() <= 512 {
        subsequence_dp(&q, &orig, &lower)
    } else {
        subsequence_greedy(&q, &orig, &lower)
    }
}

fn char_bonus(orig: &[char], idx: usize) -> i32 {
    if idx == 0 {
        50
    } else if is_separator(orig[idx - 1]) {
        42
    } else if is_camel_boundary(orig[idx - 1], orig[idx]) {
        26
    } else {
        0
    }
}

fn subsequence_dp(q: &[char], orig: &[char], lower: &[char]) -> Option<FuzzyMatch> {
    const NEG_INF: i32 = i32::MIN / 4;
    let m = q.len();
    let n = lower.len();
    // Quick feasibility check before allocating DP tables.
    let mut qi = 0usize;
    for &ch in lower {
        if ch == q[qi] {
            qi += 1;
            if qi == m {
                break;
            }
        }
    }
    if qi != m {
        return None;
    }

    // best_end[i][j] = best score matching q[0..=i] with q[i] placed at lower[j].
    // parent[i][j] = chosen index for q[i-1].
    let mut prev_score = vec![NEG_INF; n];
    let mut prev_prefix_best = vec![(NEG_INF, 0usize); n];
    let mut parents = vec![0usize; m * n];

    // Base row i = 0.
    let mut running_best = (NEG_INF, 0usize);
    for j in 0..n {
        if lower[j] == q[0] {
            let s = 300 + char_bonus(orig, j) - (j as i32).min(80);
            prev_score[j] = s;
            if s > running_best.0 {
                running_best = (s, j);
            }
        }
        prev_prefix_best[j] = running_best;
    }

    for i in 1..m {
        let mut cur_score = vec![NEG_INF; n];
        let mut cur_prefix_best = vec![(NEG_INF, 0usize); n];
        let mut cur_best = (NEG_INF, 0usize);
        for j in i..n {
            if lower[j] == q[i] {
                let bonus = char_bonus(orig, j);
                // Option A: extend consecutively from j - 1.
                let consec = if prev_score[j - 1] > NEG_INF / 2 { prev_score[j - 1] + 34 + bonus } else { NEG_INF };
                // Option B: jump from best previous match < j.
                let (best_prev, best_idx) = prev_prefix_best[j - 1];
                let jumped = if best_prev > NEG_INF / 2 {
                    let gap = (j - best_idx - 1).min(40) as i32;
                    best_prev + bonus - gap * 3
                } else {
                    NEG_INF
                };
                if consec >= jumped && consec > NEG_INF / 2 {
                    cur_score[j] = consec;
                    parents[i * n + j] = j - 1;
                } else if jumped > NEG_INF / 2 {
                    cur_score[j] = jumped;
                    parents[i * n + j] = best_idx;
                }
                if cur_score[j] > cur_best.0 {
                    cur_best = (cur_score[j], j);
                }
            }
            cur_prefix_best[j] = cur_best;
        }
        prev_score = cur_score;
        prev_prefix_best = cur_prefix_best;
    }

    let (raw_score, mut pos) = prev_prefix_best[n - 1];
    if raw_score <= NEG_INF / 2 {
        return None;
    }
    let mut positions = vec![0usize; m];
    for i in (0..m).rev() {
        positions[i] = pos;
        if i > 0 {
            pos = parents[i * n + pos];
        }
    }
    let extra = (n - m).min(80) as i32;
    let final_score = (raw_score - extra).clamp(1, 999) as u32;
    Some(FuzzyMatch { score: final_score, positions })
}

fn subsequence_greedy(q: &[char], orig: &[char], lower: &[char]) -> Option<FuzzyMatch> {
    let mut positions = Vec::with_capacity(q.len());
    let mut qi = 0usize;
    let mut score = 300i32;
    let mut last: Option<usize> = None;
    for (j, &ch) in lower.iter().enumerate() {
        if ch == q[qi] {
            positions.push(j);
            score += char_bonus(orig, j);
            if let Some(prev) = last {
                if j == prev + 1 {
                    score += 24;
                } else {
                    score -= ((j - prev - 1).min(30) as i32) * 2;
                }
            }
            last = Some(j);
            qi += 1;
            if qi == q.len() {
                return Some(FuzzyMatch { score: score.clamp(1, 999) as u32, positions });
            }
        }
    }
    None
}

/// Match a recursive deep-search candidate against filename first (with highlight positions),
/// falling back to its relative directory path when the filename itself does not match.
pub fn deep_match(query: &str, name: &str, rel_dir: &str) -> Option<FuzzyMatch> {
    if let Some(hit) = fuzzy_match(query, name) {
        return Some(hit);
    }
    if !rel_dir.is_empty() {
        if let Some(dir_hit) = fuzzy_match(query, rel_dir) {
            return Some(FuzzyMatch { score: (dir_hit.score / 2).max(1), positions: Vec::new() });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_prefix_substring_and_subsequence_rank_in_order() {
        let exact = fuzzy_match("readme", "readme").unwrap();
        let prefix = fuzzy_match("readme", "README.md").unwrap();
        let sub = fuzzy_match("readme", "my-readme-notes.md").unwrap();
        let fuzzy = fuzzy_match("rmd", "README.md").unwrap();
        assert!(exact.score > prefix.score);
        assert!(prefix.score > sub.score);
        assert!(sub.score > fuzzy.score);
        assert_eq!(exact.positions, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(prefix.positions, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(sub.positions, vec![3, 4, 5, 6, 7, 8]);
        assert_eq!(fuzzy.positions, vec![0, 7, 8], "boundary-aware DP should pick R, m, d");
    }

    #[test]
    fn match_spans_merges_adjacent_indices() {
        assert_eq!(match_spans(&[]), Vec::<(usize, usize)>::new());
        assert_eq!(match_spans(&[0, 1, 2, 7, 8]), vec![(0, 3), (7, 9)]);
        assert_eq!(match_spans(&[4]), vec![(4, 5)]);
    }

    #[test]
    fn unicode_and_bengali_positions_stay_valid_char_indices() {
        let name = "অনেক_লম্বা_বাংলা_স্ক্রিনশট.png";
        let hit = fuzzy_match("স্ক্রিন", name).expect("bengali substring");
        let chars: Vec<char> = name.chars().collect();
        let matched: String = hit.positions.iter().map(|&i| chars[i]).collect();
        assert_eq!(matched, "স্ক্রিন");
        assert_eq!(match_spans(&hit.positions).len(), 1);

        // Multi-char lowercase case-folding (Turkish dotted capital İ) never panics or exceeds char count.
        let turkish = "İstanbul_notes.txt";
        let hit_tr = fuzzy_match("notes", turkish).expect("turkish safe");
        let tr_chars: Vec<char> = turkish.chars().collect();
        assert!(hit_tr.positions.iter().all(|&i| i < tr_chars.len()));
        assert_eq!(hit_tr.positions.iter().map(|&i| tr_chars[i]).collect::<String>(), "notes");
    }

    #[test]
    fn relative_dir_and_deep_match_work_for_root_and_nested_paths() {
        let root = Path::new(r"C:\Projects\smooth");
        assert_eq!(relative_dir(root, Path::new(r"C:\Projects\smooth\README.md")), "");
        assert_eq!(relative_dir(root, Path::new(r"C:\Projects\smooth\crates\files-core\src\lib.rs")), r"crates\files-core\src");

        let by_name = deep_match("lib", "lib.rs", r"crates\files-core\src").unwrap();
        assert_eq!(by_name.positions, vec![0, 1, 2]);
        let by_dir = deep_match("files-core", "lib.rs", r"crates\files-core\src").unwrap();
        assert!(by_dir.positions.is_empty());
        assert!(by_name.score > by_dir.score);
        assert!(deep_match("zzzzz", "lib.rs", r"crates\files-core\src").is_none());
    }
}
