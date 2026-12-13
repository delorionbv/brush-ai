//! Filesystem instruction resolver with trusted scope boundaries and UTF-8-safe budgets.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use thiserror::Error;

/// Default total instruction byte budget (32 KiB).
pub const DEFAULT_INSTRUCTION_BUDGET_BYTES: usize = 32_768;

/// Pipe filter instruction byte budget (`--agents-md`, 4 KiB).
pub const PIPE_INSTRUCTION_BUDGET_BYTES: usize = 4_096;

/// Errors returned by instruction resolution.
#[derive(Debug, Error)]
pub enum ContextError {
    /// Working directory does not exist or cannot be canonicalized.
    #[error("invalid working directory '{0}': {1}")]
    InvalidWorkingDir(PathBuf, std::io::Error),
}

/// Kind of discovered instruction source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionKind {
    /// User-global instruction file (loaded first if configured).
    UserGlobal,
    /// Directory-level `AGENTS.override.md` (supersedes `AGENTS.md` in same dir).
    AgentsOverride,
    /// Directory-level `AGENTS.md`.
    Agents,
    /// Supplemental `BRUSH.md` (lower priority than `AGENTS(.override).md` at same dir).
    Brush,
}

/// Metadata for a single discovered instruction file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstructionSource {
    /// File path.
    pub path: PathBuf,
    /// File kind.
    pub kind: InstructionKind,
    /// Hex SHA-256 digest of the file's original bytes (when readable).
    pub digest: Option<String>,
    /// Original byte length before budgeting.
    pub original_bytes: usize,
    /// Retained byte length after budgeting.
    pub retained_bytes: usize,
    /// Whether this file's content was truncated.
    pub truncated: bool,
    /// Explicit diagnostic if the file was skipped or unreadable.
    pub skipped_reason: Option<String>,
}

/// Resolved instruction bundle and provenance metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedContext {
    /// Trusted boundary root directory used for the scan.
    pub project_root: PathBuf,
    /// Ordered sources (`root -> cwd`).
    pub sources: Vec<InstructionSource>,
    /// Rendered instruction block ready for inclusion in system/user context.
    pub rendered: String,
    /// Whether any source had to be truncated or omitted due to byte budget.
    pub truncated: bool,
}

/// Options controlling instruction discovery and budgeting.
#[derive(Clone, Debug)]
pub struct ResolveOptions {
    /// Explicit trusted workspace root; if `None`, uses nearest enclosing `.git` dir/file or `cwd`.
    pub explicit_root: Option<PathBuf>,
    /// Optional user-wide instruction file loaded before project files.
    pub user_instruction_file: Option<PathBuf>,
    /// Maximum total rendered bytes.
    pub max_bytes: usize,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self {
            explicit_root: None,
            user_instruction_file: None,
            max_bytes: DEFAULT_INSTRUCTION_BUDGET_BYTES,
        }
    }
}

/// Minimal filesystem abstraction so resolution can be tested deterministically.
pub trait FsReader: Send + Sync {
    /// Canonicalizes a path.
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, std::io::Error>;
    /// Returns whether `path` exists (for `.git` detection; may be file or dir).
    fn exists(&self, path: &Path) -> bool;
    /// Reads a regular file, rejecting symlinks escaping scope or special files.
    fn read_regular_file(&self, path: &Path, trusted_root: &Path) -> Result<Vec<u8>, String>;
}

/// Real OS filesystem implementation of [`FsReader`].
pub struct StdFs;

impl FsReader for StdFs {
    fn canonicalize(&self, path: &Path) -> Result<PathBuf, std::io::Error> {
        fs::canonicalize(path)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn read_regular_file(&self, path: &Path, trusted_root: &Path) -> Result<Vec<u8>, String> {
        let meta = fs::symlink_metadata(path).map_err(|e| format!("unreadable: {e}"))?;
        if meta.file_type().is_symlink() {
            let target = fs::canonicalize(path).map_err(|e| format!("broken symlink: {e}"))?;
            if !target.starts_with(trusted_root) {
                return Err(String::from("symlink escapes trusted project root"));
            }
        }
        let target_meta = fs::metadata(path).map_err(|e| format!("unreadable: {e}"))?;
        if !target_meta.is_file() {
            return Err(String::from("not a regular file"));
        }
        fs::read(path).map_err(|e| format!("read error: {e}"))
    }
}

/// Resolves project instructions from `project_root -> cwd` within `options.max_bytes`.
///
/// # Errors
///
/// Returns [`ContextError::InvalidWorkingDir`] if `shell_cwd` cannot be canonicalized.
pub fn resolve_instructions(
    fs: &dyn FsReader,
    shell_cwd: &Path,
    options: &ResolveOptions,
) -> Result<ResolvedContext, ContextError> {
    let cwd = fs
        .canonicalize(shell_cwd)
        .map_err(|e| ContextError::InvalidWorkingDir(shell_cwd.to_path_buf(), e))?;

    let project_root = determine_trusted_root(fs, &cwd, options.explicit_root.as_deref());
    let dirs_root_to_cwd = collect_dirs_root_to_cwd(&project_root, &cwd);
    let entries = collect_instruction_entries(fs, &project_root, &dirs_root_to_cwd, options);
    let (sources, rendered, truncated) = allocate_and_render_entries(entries, options.max_bytes);

    Ok(ResolvedContext {
        project_root,
        sources,
        rendered,
        truncated,
    })
}

fn collect_instruction_entries(
    fs: &dyn FsReader,
    project_root: &Path,
    dirs_root_to_cwd: &[PathBuf],
    options: &ResolveOptions,
) -> Vec<LoadedEntry> {
    let mut entries = Vec::new();

    if let Some(ref user_file) = options.user_instruction_file
        && fs.exists(user_file)
    {
        let user_root = user_file.parent().unwrap_or(user_file);
        entries.push(load_candidate(
            fs,
            user_file.clone(),
            InstructionKind::UserGlobal,
            user_root,
            0,
            2,
        ));
    }

    for (depth, dir) in dirs_root_to_cwd.iter().enumerate() {
        let override_path = dir.join("AGENTS.override.md");
        let agents_path = dir.join("AGENTS.md");
        let brush_path = dir.join("BRUSH.md");

        let mut agents_entry = if fs.exists(&override_path) {
            Some(load_candidate(
                fs,
                override_path,
                InstructionKind::AgentsOverride,
                project_root,
                depth + 1,
                0,
            ))
        } else {
            None
        };

        if let Some(ref e) = agents_entry
            && e.content.as_deref().is_some_and(|c| c.trim().is_empty())
        {
            agents_entry = None;
        }

        if agents_entry.is_none() && fs.exists(&agents_path) {
            agents_entry = Some(load_candidate(
                fs,
                agents_path,
                InstructionKind::Agents,
                project_root,
                depth + 1,
                0,
            ));
        }

        if fs.exists(&brush_path) {
            entries.push(load_candidate(
                fs,
                brush_path,
                InstructionKind::Brush,
                project_root,
                depth + 1,
                1,
            ));
        }

        if let Some(entry) = agents_entry {
            entries.push(entry);
        }
    }

    entries
}

fn allocate_and_render_entries(
    entries: Vec<LoadedEntry>,
    max_bytes: usize,
) -> (Vec<InstructionSource>, String, bool) {
    // Reserve closest-file content first (highest depth, then AGENTS over BRUSH).
    let mut alloc_order: Vec<usize> = (0..entries.len()).collect();
    alloc_order.sort_by(|&a, &b| {
        entries[b]
            .depth
            .cmp(&entries[a].depth)
            .then_with(|| entries[a].priority_rank.cmp(&entries[b].priority_rank))
    });

    let mut remaining = max_bytes;
    let mut allocations: HashMap<usize, (String, bool)> = HashMap::new();
    let mut any_truncated = false;

    for idx in alloc_order {
        let Some(ref text) = entries[idx].content else {
            continue;
        };
        let header = format!("# Source: {}\n", entries[idx].path.display());
        let overhead = header.len() + 2;
        if remaining <= overhead {
            any_truncated = true;
            allocations.insert(idx, (String::new(), true));
            continue;
        }

        let avail = remaining - overhead;
        if text.len() <= avail {
            remaining -= header.len() + text.len() + 2;
            allocations.insert(idx, (text.clone(), false));
        } else {
            any_truncated = true;
            let truncated_text = truncate_utf8_prefix(text, avail);
            remaining = remaining.saturating_sub(header.len() + truncated_text.len() + 2);
            allocations.insert(idx, (truncated_text.to_owned(), true));
        }
    }

    let mut sources = Vec::with_capacity(entries.len());
    let mut rendered = String::new();

    for (idx, entry) in entries.into_iter().enumerate() {
        let original_bytes = entry.original_bytes;
        let (retained_text, was_truncated) = allocations
            .remove(&idx)
            .unwrap_or_else(|| (String::new(), false));
        let retained_bytes = retained_text.len();
        if !retained_text.is_empty() {
            if !rendered.is_empty() {
                rendered.push('\n');
            }
            rendered.push_str("# Source: ");
            rendered.push_str(&entry.path.display().to_string());
            rendered.push('\n');
            rendered.push_str(&retained_text);
            if !retained_text.ends_with('\n') {
                rendered.push('\n');
            }
        }

        sources.push(InstructionSource {
            path: entry.path,
            kind: entry.kind,
            digest: entry.digest,
            original_bytes,
            retained_bytes,
            truncated: was_truncated,
            skipped_reason: entry.skipped_reason,
        });
    }

    (sources, rendered, any_truncated)
}

struct LoadedEntry {
    path: PathBuf,
    kind: InstructionKind,
    depth: usize,
    priority_rank: u8,
    digest: Option<String>,
    original_bytes: usize,
    content: Option<String>,
    skipped_reason: Option<String>,
}

fn load_candidate(
    fs: &dyn FsReader,
    path: PathBuf,
    kind: InstructionKind,
    trusted_root: &Path,
    depth: usize,
    priority_rank: u8,
) -> LoadedEntry {
    match fs.read_regular_file(&path, trusted_root) {
        Ok(bytes) => {
            let digest = hex_sha256(&bytes);
            let original_bytes = bytes.len();
            match String::from_utf8(bytes) {
                Ok(text) => LoadedEntry {
                    path,
                    kind,
                    depth,
                    priority_rank,
                    digest: Some(digest),
                    original_bytes,
                    content: Some(text),
                    skipped_reason: None,
                },
                Err(_) => LoadedEntry {
                    path,
                    kind,
                    depth,
                    priority_rank,
                    digest: Some(digest),
                    original_bytes,
                    content: None,
                    skipped_reason: Some(String::from("invalid UTF-8")),
                },
            }
        }
        Err(reason) => LoadedEntry {
            path,
            kind,
            depth,
            priority_rank,
            digest: None,
            original_bytes: 0,
            content: None,
            skipped_reason: Some(reason),
        },
    }
}

fn determine_trusted_root(fs: &dyn FsReader, cwd: &Path, explicit: Option<&Path>) -> PathBuf {
    if let Some(root) = explicit
        && let Ok(canon) = fs.canonicalize(root)
        && cwd.starts_with(&canon)
    {
        return canon;
    }

    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        if fs.exists(&dir.join(".git")) {
            return dir.to_path_buf();
        }
        cur = dir.parent();
    }

    cwd.to_path_buf()
}

fn collect_dirs_root_to_cwd(root: &Path, cwd: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        dirs.push(dir.to_path_buf());
        if dir == root {
            break;
        }
        cur = dir.parent();
    }
    dirs.reverse();
    dirs
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn resolves_git_root_precedence_and_closest_first_budget() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("repo");
        let sub = root.join("crates").join("app");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();

        fs::write(root.join("AGENTS.md"), "root-agents").unwrap();
        fs::write(root.join("BRUSH.md"), "root-brush").unwrap();
        fs::write(sub.join("AGENTS.md"), "sub-agents").unwrap();
        fs::write(sub.join("AGENTS.override.md"), "sub-override").unwrap();
        fs::write(sub.join("BRUSH.md"), "sub-brush").unwrap();

        let res = resolve_instructions(&StdFs, &sub, &ResolveOptions::default()).unwrap();
        assert_eq!(res.project_root, fs::canonicalize(&root).unwrap());
        assert!(res.rendered.contains("root-brush"));
        assert!(res.rendered.contains("root-agents"));
        assert!(res.rendered.contains("sub-brush"));
        assert!(res.rendered.contains("sub-override"));
        assert!(!res.rendered.contains("sub-agents"));
        assert!(
            res.rendered.find("root-agents").unwrap() < res.rendered.find("sub-override").unwrap()
        );
    }

    #[test]
    fn tight_budget_preserves_closest_agents_content() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("repo");
        let sub = root.join("sub");
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(&sub).unwrap();

        fs::write(root.join("AGENTS.md"), "R".repeat(500)).unwrap();
        fs::write(sub.join("AGENTS.md"), "closest-rule").unwrap();

        let opts = ResolveOptions {
            max_bytes: 120,
            ..ResolveOptions::default()
        };
        let res = resolve_instructions(&StdFs, &sub, &opts).unwrap();
        assert!(res.truncated);
        assert!(res.rendered.contains("closest-rule"));
    }

    #[test]
    fn stops_at_cwd_without_git_root() {
        let tmp = TempDir::new().unwrap();
        let parent = tmp.path().join("parent");
        let child = parent.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(parent.join("AGENTS.md"), "unrelated-parent").unwrap();
        fs::write(child.join("AGENTS.md"), "child-only").unwrap();

        let res = resolve_instructions(&StdFs, &child, &ResolveOptions::default()).unwrap();
        assert!(!res.rendered.contains("unrelated-parent"));
        assert!(res.rendered.contains("child-only"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escaping_project_root() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("secret.md");
        fs::write(&outside, "top-secret").unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("AGENTS.md")).unwrap();

        let res = resolve_instructions(&StdFs, &repo, &ResolveOptions::default()).unwrap();
        assert!(!res.rendered.contains("top-secret"));
        assert_eq!(res.sources.len(), 1);
        assert!(res.sources[0].skipped_reason.is_some());
    }
}
