//! File-name search in a folder and all its subfolders, on a background thread.
//!
//! The query matches case-insensitively anywhere in the file name; several words must all
//! appear (in any order), and `*` / `?` work as wildcards on the whole name. Hidden folders,
//! symbolic links and junctions are not entered, so the walk cannot loop.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use stlv_core::FileFilter;

use crate::grid::FileEntry;

/// Most results kept.
pub const MAX_RESULTS: usize = 5000;
/// Deepest folder level entered below the search root.
const MAX_DEPTH: usize = 64;
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

pub enum Msg {
    Progress { folders: usize, found: usize },
    Done(Outcome),
}

pub struct Outcome {
    pub results: Vec<FileEntry>,
    pub folders: usize,
    /// More than [`MAX_RESULTS`] matched.
    pub truncated: bool,
}

/// A running search; dropping it stops the walk.
pub struct Job {
    pub root: PathBuf,
    pub query: String,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Msg>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Job {
    pub fn start(root: &Path, query: &str, filter: FileFilter, ctx: &egui::Context) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (stop, ctx) = (Arc::clone(&cancel), ctx.clone());
        let matcher = Matcher::new(query);
        let dir = root.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("stlv-search".into())
            .spawn(move || {
                let mut last = Instant::now();
                let outcome = walk(&dir, &matcher, filter, &stop, |folders, found| {
                    if last.elapsed() >= PROGRESS_EVERY {
                        last = Instant::now();
                        let _ = tx.send(Msg::Progress { folders, found });
                        ctx.request_repaint();
                    }
                });
                if !stop.load(Ordering::Relaxed) {
                    let _ = tx.send(Msg::Done(outcome));
                    ctx.request_repaint();
                }
            });
        Self {
            root: root.to_path_buf(),
            query: query.to_string(),
            cancel,
            rx,
        }
    }

    /// Messages since the last call.
    pub fn poll(&self) -> Vec<Msg> {
        self.rx.try_iter().collect()
    }
}

fn walk(
    root: &Path,
    m: &Matcher,
    filter: FileFilter,
    stop: &AtomicBool,
    mut progress: impl FnMut(usize, usize),
) -> Outcome {
    let mut results = Vec::new();
    let mut truncated = false;
    let mut folders = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        folders += 1;
        progress(folders, results.len());
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        for e in entries.filter_map(Result::ok) {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if depth < MAX_DEPTH
                    && let Ok(meta) = e.metadata()
                    && !crate::tree::is_hidden(&meta)
                {
                    subdirs.push(e.path());
                }
                continue;
            }
            let name = e.file_name();
            if !m.matches(&name.to_string_lossy()) {
                continue;
            }
            let path = e.path();
            if !stlv_core::files::is_supported(&path, filter) {
                continue;
            }
            if results.len() >= MAX_RESULTS {
                truncated = true;
                continue;
            }
            let meta = e.metadata().ok();
            results.push(FileEntry {
                path,
                size: meta.as_ref().map_or(0, std::fs::Metadata::len),
                modified: meta.and_then(|m| m.modified().ok()),
                is_dir: false,
            });
        }
        // Visit subfolders in name order (the stack pops the last first).
        subdirs.sort_by_cached_key(|p| std::cmp::Reverse(stlv_core::files::sort_key(p)));
        stack.extend(subdirs.into_iter().map(|p| (p, depth + 1)));
    }
    Outcome {
        results,
        folders,
        truncated,
    }
}

/// Case-insensitive name matcher.
pub struct Matcher {
    words: Vec<String>,
    /// Lower-cased wildcard pattern, when the query has `*` or `?`.
    glob: Option<Vec<char>>,
}

impl Matcher {
    pub fn new(query: &str) -> Self {
        let q = query.trim().to_lowercase();
        if q.contains(['*', '?']) {
            return Self {
                words: Vec::new(),
                glob: Some(q.chars().collect()),
            };
        }
        Self {
            words: q.split_whitespace().map(str::to_string).collect(),
            glob: None,
        }
    }

    pub fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        match &self.glob {
            Some(p) => glob(p, &name.chars().collect::<Vec<_>>()),
            None => !self.words.is_empty() && self.words.iter().all(|w| name.contains(w.as_str())),
        }
    }
}

/// `*` and `?` wildcard match of the whole name (iterative, linear backtracking).
fn glob(p: &[char], s: &[char]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, si));
            pi += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Where a result lives, relative to the search root ("" for the root itself).
pub fn relative_folder(root: &Path, file: &Path) -> String {
    let parent = file.parent().unwrap_or(file);
    match parent.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => String::new(),
        Ok(rel) => rel.display().to_string(),
        Err(_) => parent.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TempDir;

    #[test]
    fn matching() {
        let m = Matcher::new("Benchy  STL");
        assert!(m.matches("3DBenchy.stl"));
        assert!(!m.matches("benchy.3mf"));
        assert!(Matcher::new("*.3mf").matches("Part A.3MF"));
        assert!(!Matcher::new("*.3mf").matches("a.3mf.bak"));
        assert!(Matcher::new("pa?t*").matches("part_2.obj"));
        assert!(!Matcher::new("   ").matches("anything"));
    }

    #[test]
    fn walks_subfolders_skipping_hidden_and_filtered() {
        let d = TempDir::new("search");
        let p = d.path();
        std::fs::create_dir_all(p.join("sub/deeper")).unwrap();
        for f in [
            "cube.stl",
            "sub/cube_v2.stl",
            "sub/deeper/CUBE.3mf",
            "sub/cube.txt",
            "sub/other.stl",
        ] {
            std::fs::write(p.join(f), b"x").unwrap();
        }
        let stop = AtomicBool::new(false);
        let out = walk(
            p,
            &Matcher::new("cube"),
            FileFilter::Models,
            &stop,
            |_, _| {},
        );
        let mut names: Vec<String> = out
            .results
            .iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["CUBE.3mf", "cube.stl", "cube_v2.stl"]);
        assert_eq!(out.folders, 3);
        assert_eq!(
            relative_folder(p, &p.join("sub/deeper/CUBE.3mf")),
            Path::new("sub/deeper").display().to_string()
        );
        assert_eq!(relative_folder(p, &p.join("cube.stl")), "");
        // All types: the .txt matches too.
        let all = walk(p, &Matcher::new("cube"), FileFilter::All, &stop, |_, _| {});
        assert_eq!(all.results.len(), 4);
    }
}
