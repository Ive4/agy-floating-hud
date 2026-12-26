use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::model::TaskChecklistStats;
use crate::paths::FileSignature;

/// Parses markdown task checklist items (`- [x]`, `- [/]`, `- [ ]`, also `*` and `+` bullets).
pub fn parse_task_markdown(content: &str, max_item_chars: usize) -> Option<TaskChecklistStats> {
    let mut done: u32 = 0;
    let mut in_progress: u32 = 0;
    let mut total: u32 = 0;
    let mut current_item = String::new();
    let mut first_pending = String::new();

    for raw_line in content.lines() {
        let trimmed = raw_line.trim_start();
        let Some(rest) = trimmed
            .strip_prefix('-')
            .or_else(|| trimmed.strip_prefix('*'))
            .or_else(|| trimmed.strip_prefix('+'))
        else {
            continue;
        };
        let after_bullet = rest.trim_start();
        let Some(after_open) = after_bullet.strip_prefix('[') else {
            continue;
        };
        let mut chars = after_open.chars();
        let Some(mark) = chars.next() else {
            continue;
        };
        if !matches!(mark, ' ' | 'x' | 'X' | '/') {
            continue;
        }
        if chars.next() != Some(']') {
            continue;
        }
        let raw_label = chars.as_str().trim();
        let label = clean_checklist_label(raw_label);

        total += 1;
        match mark {
            'x' | 'X' => {
                done += 1;
            }
            '/' => {
                in_progress += 1;
                if current_item.is_empty() && !label.is_empty() {
                    current_item = label.chars().take(max_item_chars).collect();
                }
            }
            _ => {
                if first_pending.is_empty() && !label.is_empty() {
                    first_pending = label.chars().take(max_item_chars).collect();
                }
            }
        }
    }

    if total == 0 {
        return None;
    }

    let percent = ((f64::from(done) / f64::from(total)) * 100.0).round() as u32;
    Some(TaskChecklistStats {
        done,
        in_progress,
        total,
        percent,
        current_item: if current_item.is_empty() {
            first_pending
        } else {
            current_item
        },
    })
}

fn clean_checklist_label(raw: &str) -> String {
    // Strip inline HTML comments `<!-- ... -->` first.
    let mut without_comments = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("<!--") {
        without_comments.push_str(&rest[..start]);
        let after_start = &rest[start + 4..];
        if let Some(end) = after_start.find("-->") {
            rest = &after_start[end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    without_comments.push_str(rest);

    // Strip markdown emphasis/code delimiters (`**`, `*`, `` ` ``) while keeping normal identifiers intact.
    let cleaned: String = without_comments
        .chars()
        .filter(|&c| c != '*' && c != '`')
        .collect();
    cleaned.trim().to_string()
}

/// Locates and parses `task.md` without caching (used by short-lived `hook` CLI).
pub fn parse_task_checklist_uncached(
    artifact_dir: Option<&Path>,
    brain_dir: &Path,
    conv_id: &str,
    max_item_chars: usize,
) -> Option<TaskChecklistStats> {
    let task_file = resolve_task_file(artifact_dir, brain_dir, conv_id)?;
    let raw = fs::read(&task_file).ok()?;
    let content = String::from_utf8_lossy(&raw);
    parse_task_markdown(&content, max_item_chars)
}

fn resolve_task_file(
    artifact_dir: Option<&Path>,
    brain_dir: &Path,
    conv_id: &str,
) -> Option<PathBuf> {
    if let Some(dir) = artifact_dir {
        if !dir.as_os_str().is_empty() {
            let cand = dir.join("task.md");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if !conv_id.is_empty() {
        let cand = brain_dir.join(conv_id).join("task.md");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[derive(Debug, Clone)]
struct CachedChecklistEntry {
    path: PathBuf,
    signature: FileSignature,
    stats: Option<TaskChecklistStats>,
}

/// `(mtime, size)`-keyed cache for `task.md` checklists so unchanged files are never re-parsed.
#[derive(Debug, Default)]
pub struct ChecklistCache {
    entries: HashMap<String, CachedChecklistEntry>,
}

impl ChecklistCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inspects `task.md` for `conv_id`, returning cached stats if `(path, mtime, size)` is unchanged.
    pub fn inspect(
        &mut self,
        conv_id: &str,
        artifact_dir: Option<&Path>,
        brain_dir: &Path,
    ) -> Option<TaskChecklistStats> {
        let Some(task_path) = resolve_task_file(artifact_dir, brain_dir, conv_id) else {
            self.entries.remove(conv_id);
            return None;
        };
        let signature = FileSignature::from_path(&task_path)?;

        if let Some(cached) = self.entries.get(conv_id) {
            if cached.path == task_path && cached.signature == signature {
                return cached.stats.clone();
            }
        }

        let raw = fs::read(&task_path).ok()?;
        let content = String::from_utf8_lossy(&raw);
        let stats = parse_task_markdown(&content, 70);
        self.entries.insert(
            conv_id.to_string(),
            CachedChecklistEntry {
                path: task_path,
                signature,
                stats: stats.clone(),
            },
        );
        stats
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::TempDir;

    #[test]
    fn parses_markdown_checklists_and_strips_markup() {
        let md = "\
# Plan
- [x] Create **manifest** <!-- id: 0 -->
* [X] Implement `hud_core`
+ [/] Verify *WAL* safety <!-- id: 2 -->
- [ ] Ship binary
";
        let stats = parse_task_markdown(md, 90).unwrap();
        assert_eq!(stats.done, 2);
        assert_eq!(stats.in_progress, 1);
        assert_eq!(stats.total, 4);
        assert_eq!(stats.percent, 50);
        assert_eq!(stats.current_item, "Verify WAL safety");

        assert!(parse_task_markdown("# Empty\nJust text\n", 90).is_none());
    }

    #[test]
    fn checklist_cache_reloads_when_size_changes_even_with_same_mtime() {
        let dir = TempDir::new().unwrap();
        let brain = dir.path().join("brain");
        let conv_dir = brain.join("conv-1");
        fs::create_dir_all(&conv_dir).unwrap();
        let task_file = conv_dir.join("task.md");

        fs::write(&task_file, "- [/] Step one\n- [ ] Step two\n").unwrap();
        let orig_mtime = fs::metadata(&task_file).unwrap().modified().unwrap();

        let mut cache = ChecklistCache::new();
        let s1 = cache.inspect("conv-1", None, &brain).unwrap();
        assert_eq!(s1.done, 0);
        assert_eq!(s1.total, 2);

        // Update file with a different byte size, then restore the original mtime
        fs::write(&task_file, "- [x] Step one done\n- [x] Step two done\n").unwrap();
        File::options()
            .write(true)
            .open(&task_file)
            .unwrap()
            .set_modified(orig_mtime)
            .unwrap();

        let s2 = cache.inspect("conv-1", None, &brain).unwrap();
        assert_eq!(s2.done, 2);
        assert_eq!(s2.percent, 100);
    }
}
