//! High-performance parallel filesystem operations for AI agents.
//! Zero external crates, 100% safe Rust.

use crate::json::push_usize;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static CACHED_CPUS: OnceLock<usize> = OnceLock::new();
static CACHED_PID: OnceLock<u32> = OnceLock::new();

const SEQ_THRESHOLD: usize = 4;
const MAX_SEARCH_FILES: usize = 50_000;
const BINARY_CHECK_BYTES: usize = 4096;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    ".venv",
    "__pycache__",
    ".cargo",
];

#[derive(Debug, Clone)]
pub struct ReadRequest {
    pub path: String,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub max_bytes: Option<usize>,
    pub line_numbers: bool,
}

#[derive(Debug, Clone)]
pub struct ReadResult {
    pub path: String,
    pub content: String,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct WriteRequest {
    pub path: String,
    pub content: String,
    pub create_dirs: bool,
    pub atomic: bool,
    pub fsync: bool,
}

#[derive(Debug, Clone)]
pub struct WriteResult {
    pub path: String,
    pub bytes: usize,
    pub lines: usize,
}

#[derive(Debug, Clone)]
pub struct EditOp {
    pub old: String,
    pub new: String,
    pub replace_all: bool,
}

#[derive(Debug, Clone)]
pub struct EditRequest {
    pub path: String,
    pub edits: Vec<EditOp>,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct EditResult {
    pub path: String,
    pub replacements: usize,
    pub bytes: usize,
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
pub struct StatResult {
    pub exists: bool,
    pub is_file: bool,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified_epoch_secs: u64,
    pub readonly: bool,
}

#[derive(Debug, Clone)]
pub struct DirEntryInfo {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct ListDirResult {
    pub entries: Vec<DirEntryInfo>,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct SearchResult {
    pub hits: Vec<SearchHit>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct SearchOptions<'a> {
    pub case_insensitive: bool,
    pub max_results: usize,
    pub max_depth: usize,
    pub extension: Option<&'a str>,
    pub include_hidden: bool,
    /// Max hits to emit per file (0 = unlimited).
    pub per_file: usize,
}

impl<'a> Default for SearchOptions<'a> {
    fn default() -> Self {
        Self {
            case_insensitive: false,
            max_results: 100,
            max_depth: 16,
            extension: None,
            include_hidden: false,
            per_file: 0,
        }
    }
}

#[inline]
fn cached_cpus() -> usize {
    *CACHED_CPUS.get_or_init(|| {
        std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(4)
    })
}

#[inline]
fn cached_pid() -> u32 {
    *CACHED_PID.get_or_init(std::process::id)
}

#[inline]
fn max_workers(n: usize) -> usize {
    n.min(cached_cpus().max(2)).clamp(1, 16)
}

#[inline]
fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn count_lines(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let count = count_newlines(bytes);
    if bytes[bytes.len() - 1] != b'\n' {
        count + 1
    } else {
        count
    }
}

#[inline]
fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut cut = max_bytes;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
}

/// Convert valid UTF-8 prefix of `bytes` when truncated mid-character.
fn utf8_prefix_str(bytes: &[u8]) -> Result<&str, std::str::Utf8Error> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(e) => {
            if e.error_len().is_none() {
                std::str::from_utf8(&bytes[..e.valid_up_to()])
            } else {
                Err(e)
            }
        }
    }
}

pub fn read_file(req: &ReadRequest) -> Result<ReadResult, String> {
    let want_slice = req.start_line.is_some() || req.end_line.is_some();
    let bounded = want_slice || req.line_numbers || req.max_bytes.is_some();

    if !bounded {
        let raw = fs::read_to_string(&req.path)
            .map_err(|e| format!("read '{}': {e}", req.path))?;
        let total_lines = count_lines(raw.as_bytes());
        return Ok(ReadResult {
            path: req.path.clone(),
            content: raw,
            total_lines,
            start_line: if total_lines == 0 { 0 } else { 1 },
            end_line: total_lines,
            truncated: false,
        });
    }

    // Fast bounded raw read when no line slicing or line numbers are requested.
    if !want_slice && !req.line_numbers {
        let max_b = req.max_bytes.unwrap_or(usize::MAX);
        let file = File::open(&req.path).map_err(|e| format!("read '{}': {e}", req.path))?;
        let mut buf = Vec::with_capacity(max_b.min(64 * 1024).saturating_add(1));
        file.take((max_b as u64).saturating_add(1))
            .read_to_end(&mut buf)
            .map_err(|e| format!("read '{}': {e}", req.path))?;
        let hit_limit = buf.len() > max_b;
        if hit_limit {
            buf.truncate(max_b);
        }
        let s = if hit_limit {
            utf8_prefix_str(&buf)
        } else {
            std::str::from_utf8(&buf)
        }
        .map_err(|e| format!("read '{}': invalid UTF-8: {e}", req.path))?;
        let lines_read = count_lines(s.as_bytes());
        return Ok(ReadResult {
            path: req.path.clone(),
            content: s.to_owned(),
            total_lines: lines_read,
            start_line: if lines_read == 0 { 0 } else { 1 },
            end_line: lines_read,
            truncated: hit_limit,
        });
    }

    // Streaming line-by-line read when slicing or line numbers are requested.
    let file = File::open(&req.path).map_err(|e| format!("read '{}': {e}", req.path))?;
    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let start_1 = req.start_line.unwrap_or(1).max(1);
    let end_1 = req.end_line.unwrap_or(usize::MAX).max(start_1);
    let max_b = req.max_bytes.unwrap_or(usize::MAX);

    let mut out = String::with_capacity(max_b.min(16 * 1024));
    let mut line_buf: Vec<u8> = Vec::with_capacity(256);
    let mut total_lines = 0usize;
    let mut first_emitted = true;
    let mut emitted_start = 0usize;
    let mut emitted_end = 0usize;
    let mut truncated = false;

    loop {
        line_buf.clear();
        let bytes_remaining = if total_lines + 1 >= start_1 && total_lines < end_1 {
            max_b.saturating_sub(out.len())
        } else {
            usize::MAX
        };

        // Read bounded when inside output window so a huge single line doesn't blow memory.
        let mut hit_midline_limit = false;
        let n = if bytes_remaining != usize::MAX && max_b != usize::MAX {
            // Allow reading up to bytes_remaining + line-number prefix slack + 1 byte to detect truncation.
            let take_cap = bytes_remaining.saturating_add(32);
            let mut n = (&mut reader)
                .take(take_cap as u64)
                .read_until(b'\n', &mut line_buf)
                .map_err(|e| format!("read '{}': {e}", req.path))?;
            if n == 0 {
                break;
            }
            if line_buf.last() != Some(&b'\n') && n == take_cap {
                // Check if EOF or mid-line truncation.
                let mut probe = [0u8; 1];
                let p = reader
                    .read(&mut probe)
                    .map_err(|e| format!("read '{}': {e}", req.path))?;
                if p > 0 {
                    hit_midline_limit = true;
                    n += p;
                }
            }
            n
        } else {
            reader
                .read_until(b'\n', &mut line_buf)
                .map_err(|e| format!("read '{}': {e}", req.path))?
        };
        if n == 0 {
            break;
        }

        total_lines += 1;
        if total_lines < start_1 {
            continue;
        }
        if total_lines > end_1 {
            if !truncated {
                truncated = true;
                total_lines = 0;
            }
            break;
        }

        let mut line_bytes = line_buf.as_slice();
        if line_bytes.ends_with(b"\n") {
            line_bytes = &line_bytes[..line_bytes.len() - 1];
        }
        if line_bytes.ends_with(b"\r") {
            line_bytes = &line_bytes[..line_bytes.len() - 1];
        }
        let line_str = if hit_midline_limit {
            utf8_prefix_str(line_bytes)
        } else {
            std::str::from_utf8(line_bytes)
        }
        .map_err(|e| format!("read '{}': invalid UTF-8: {e}", req.path))?;

        if !first_emitted {
            if out.len() >= max_b {
                truncated = true;
                break;
            }
            out.push('\n');
        }
        if first_emitted {
            emitted_start = total_lines;
            first_emitted = false;
        }
        if req.line_numbers {
            push_usize(total_lines, &mut out);
            out.push_str(": ");
        }
        out.push_str(line_str);
        emitted_end = total_lines;

        if hit_midline_limit || out.len() > max_b {
            truncate_utf8(&mut out, max_b);
            truncated = true;
            break;
        }
        if req.end_line.is_some() && total_lines == end_1 {
            // Stop immediately at explicit end_line without draining the rest of a huge file.
            let has_more = reader
                .fill_buf()
                .map(|b| !b.is_empty())
                .unwrap_or(false);
            if has_more {
                truncated = true;
                total_lines = 0;
            }
            break;
        }
        if out.len() == max_b && total_lines < end_1 {
            // Peek if more data exists before declaring truncated.
            let next_non_empty = reader
                .fill_buf()
                .map(|b| !b.is_empty())
                .unwrap_or(false);
            if next_non_empty {
                truncated = true;
            }
            break;
        }
    }

    if total_lines == 0 && emitted_start == 0 {
        return Ok(ReadResult {
            path: req.path.clone(),
            content: String::new(),
            total_lines: 0,
            start_line: 0,
            end_line: 0,
            truncated: false,
        });
    }

    if emitted_start == 0 {
        // start_line > total_lines
        return Ok(ReadResult {
            path: req.path.clone(),
            content: String::new(),
            total_lines,
            start_line: 0,
            end_line: 0,
            truncated: false,
        });
    }

    Ok(ReadResult {
        path: req.path.clone(),
        content: out,
        total_lines,
        start_line: emitted_start,
        end_line: emitted_end,
        truncated,
    })
}

/// Zero-crate heuristic symbol/heading outline with 1-based line numbers.
pub fn read_outline(path: &str, max_lines: usize) -> Result<ReadResult, String> {
    let file = File::open(path).map_err(|e| format!("read '{path}': {e}"))?;
    let mut reader = BufReader::with_capacity(16 * 1024, file);
    let mut buf = Vec::with_capacity(256);
    let mut out = String::with_capacity(1024);
    let mut total_lines = 0usize;
    let mut emitted = 0usize;
    let mut truncated = false;
    let cap = if max_lines == 0 { usize::MAX } else { max_lines };

    loop {
        buf.clear();
        let n = reader
            .read_until(b'\n', &mut buf)
            .map_err(|e| format!("read '{path}': {e}"))?;
        if n == 0 {
            break;
        }
        total_lines += 1;
        let line = match std::str::from_utf8(&buf) {
            Ok(s) => s.trim(),
            Err(_) => continue,
        };
        if is_outline_line(line) {
            if emitted >= cap {
                truncated = true;
                continue;
            }
            if emitted > 0 {
                out.push('\n');
            }
            push_usize(total_lines, &mut out);
            out.push_str(": ");
            if line.len() > 160 {
                let mut cut = 160;
                while cut > 0 && !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.push_str(&line[..cut]);
                out.push_str("...");
            } else {
                out.push_str(line);
            }
            emitted += 1;
        }
    }

    Ok(ReadResult {
        path: path.to_owned(),
        content: out,
        total_lines,
        start_line: if total_lines == 0 { 0 } else { 1 },
        end_line: total_lines,
        truncated,
    })
}

fn is_outline_line(trimmed: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "fn ",
        "pub fn ",
        "pub(crate) fn ",
        "async fn ",
        "pub async fn ",
        "struct ",
        "pub struct ",
        "enum ",
        "pub enum ",
        "trait ",
        "pub trait ",
        "impl ",
        "impl<",
        "type ",
        "pub type ",
        "mod ",
        "pub mod ",
        "const ",
        "pub const ",
        "def ",
        "async def ",
        "class ",
        "function ",
        "async function ",
        "export ",
        "interface ",
        "func ",
        "package ",
        "# ",
        "## ",
        "### ",
    ];
    PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

pub fn read_files(reqs: &[ReadRequest]) -> Vec<Result<ReadResult, String>> {
    if reqs.len() <= SEQ_THRESHOLD {
        return reqs.iter().map(read_file).collect();
    }
    let workers = max_workers(reqs.len());
    let chunk_size = reqs.len().div_ceil(workers);
    let mut results: Vec<Result<ReadResult, String>> = Vec::with_capacity(reqs.len());
    std::thread::scope(|s| {
        let handles: Vec<_> = reqs
            .chunks(chunk_size)
            .map(|chunk| s.spawn(move || chunk.iter().map(read_file).collect::<Vec<_>>()))
            .collect();
        for h in handles {
            results.extend(h.join().unwrap_or_default());
        }
    });
    results
}

fn resolve_symlink_target(path: &Path) -> Result<PathBuf, String> {
    const MAX_SYMLOOP: usize = 40;
    let mut cur = path.to_path_buf();
    for _ in 0..MAX_SYMLOOP {
        let is_sym = match fs::symlink_metadata(&cur) {
            Ok(m) => m.file_type().is_symlink(),
            Err(_) => return Ok(cur),
        };
        if !is_sym {
            return Ok(cur);
        }
        let link = fs::read_link(&cur)
            .map_err(|e| format!("read symlink '{}': {e}", cur.display()))?;
        cur = if link.is_absolute() {
            link
        } else if let Some(parent) = cur.parent().filter(|p| !p.as_os_str().is_empty()) {
            parent.join(link)
        } else {
            link
        };
    }
    Err(format!(
        "too many levels of symbolic links resolving '{}'",
        path.display()
    ))
}

fn create_file_optimistic(path: &Path, create_dirs: bool) -> io::Result<File> {
    match File::create(path) {
        Ok(f) => Ok(f),
        Err(e) if e.kind() == ErrorKind::NotFound && create_dirs => {
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            File::create(path)
        }
        Err(e) => Err(e),
    }
}

fn write_bytes(
    path: &Path,
    path_str: &str,
    bytes: &[u8],
    create_dirs: bool,
    atomic: bool,
    fsync: bool,
) -> Result<(), String> {
    if !atomic {
        let mut f = create_file_optimistic(path, create_dirs)
            .map_err(|e| format!("write '{path_str}': {e}"))?;
        f.write_all(bytes)
            .map_err(|e| format!("write '{path_str}': {e}"))?;
        if fsync {
            f.sync_all().map_err(|e| format!("fsync '{path_str}': {e}"))?;
        }
        return Ok(());
    }

    // Preserve symlinks by resolving the symlink target and atomically updating it.
    let target = resolve_symlink_target(path)?;
    let existing_perms = fs::metadata(&target).ok().map(|m| m.permissions());

    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = cached_pid();
    let tmp = parent.join(format!(".fastfs.tmp.{pid}.{id}"));

    let mut f = create_file_optimistic(&tmp, create_dirs)
        .map_err(|e| format!("create temp '{}': {e}", tmp.display()))?;

    if let Some(perms) = existing_perms
        && let Err(e) = f.set_permissions(perms)
    {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("chmod temp '{}': {e}", tmp.display()));
    }
    if let Err(e) = f.write_all(bytes) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp '{}': {e}", tmp.display()));
    }
    if fsync && let Err(e) = f.sync_all() {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(format!("fsync '{}': {e}", tmp.display()));
    }
    drop(f);

    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename '{}' -> '{path_str}': {e}", tmp.display()));
    }
    Ok(())
}

pub fn write_file(req: &WriteRequest) -> Result<WriteResult, String> {
    let bytes = req.content.as_bytes();
    write_bytes(
        Path::new(&req.path),
        &req.path,
        bytes,
        req.create_dirs,
        req.atomic,
        req.fsync,
    )?;
    Ok(WriteResult {
        path: req.path.clone(),
        bytes: bytes.len(),
        lines: count_lines(bytes),
    })
}

pub fn write_files(reqs: &[WriteRequest]) -> Vec<Result<WriteResult, String>> {
    if reqs.len() <= SEQ_THRESHOLD {
        return reqs.iter().map(write_file).collect();
    }
    let workers = max_workers(reqs.len());
    let chunk_size = reqs.len().div_ceil(workers);
    let mut results = Vec::with_capacity(reqs.len());
    std::thread::scope(|s| {
        let handles: Vec<_> = reqs
            .chunks(chunk_size)
            .map(|chunk| s.spawn(move || chunk.iter().map(write_file).collect::<Vec<_>>()))
            .collect();
        for h in handles {
            results.extend(h.join().unwrap_or_default());
        }
    });
    results
}

/// Single-pass replace_all returning `(new_string, count)`. Returns `None` if 0 matches (no alloc).
fn replace_all_counted(src: &str, old: &str, new: &str) -> Option<(String, usize)> {
    let mut iter = src.match_indices(old).peekable();
    iter.peek()?;
    let mut out = String::with_capacity(src.len());
    let mut last = 0usize;
    let mut count = 0usize;
    for (pos, matched) in iter {
        out.push_str(&src[last..pos]);
        out.push_str(new);
        last = pos + matched.len();
        count += 1;
    }
    out.push_str(&src[last..]);
    Some((out, count))
}

pub fn edit_file(req: &EditRequest) -> Result<EditResult, String> {
    let mut content = fs::read_to_string(&req.path)
        .map_err(|e| format!("read '{}': {e}", req.path))?;

    // M-10: empty ops is a no-op (do not rewrite file).
    if req.edits.is_empty() {
        return Ok(EditResult {
            path: req.path.clone(),
            replacements: 0,
            bytes: content.len(),
            dry_run: req.dry_run,
        });
    }

    let mut total_replacements = 0usize;

    for (i, op) in req.edits.iter().enumerate() {
        if op.old.is_empty() {
            return Err(format!("edit[{i}] in '{}': empty search string", req.path));
        }
        if op.replace_all {
            let Some((replaced, count)) = replace_all_counted(&content, &op.old, &op.new) else {
                return Err(format!("edit[{i}] in '{}': target text not found", req.path));
            };
            content = replaced;
            total_replacements += count;
        } else {
            let Some(pos) = content.find(&op.old) else {
                return Err(format!("edit[{i}] in '{}': target text not found", req.path));
            };
            // H-3: detect overlapping matches (e.g. "aa" in "aaa").
            let first_char_len = op.old.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
            if content[pos + first_char_len..].contains(&op.old) {
                return Err(format!(
                    "edit[{i}] in '{}': target text matched multiple locations (set replace_all: true or add context)",
                    req.path
                ));
            }
            content.replace_range(pos..pos + op.old.len(), &op.new);
            total_replacements += 1;
        }
    }

    let bytes = content.len();

    if !req.dry_run {
        write_bytes(Path::new(&req.path), &req.path, content.as_bytes(), false, true, false)?;
    }

    Ok(EditResult {
        path: req.path.clone(),
        replacements: total_replacements,
        bytes,
        dry_run: req.dry_run,
    })
}

pub fn edit_files(reqs: &[EditRequest]) -> Vec<Result<EditResult, String>> {
    if reqs.len() <= SEQ_THRESHOLD {
        return reqs.iter().map(edit_file).collect();
    }
    let workers = max_workers(reqs.len());
    let chunk_size = reqs.len().div_ceil(workers);
    let mut results = Vec::with_capacity(reqs.len());
    std::thread::scope(|s| {
        let handles: Vec<_> = reqs
            .chunks(chunk_size)
            .map(|chunk| s.spawn(move || chunk.iter().map(edit_file).collect::<Vec<_>>()))
            .collect();
        for h in handles {
            results.extend(h.join().unwrap_or_default());
        }
    });
    results
}

pub fn stat_file(path: &str) -> Result<StatResult, String> {
    let p = Path::new(path);
    match fs::symlink_metadata(p) {
        Ok(meta) => {
            let modified_epoch_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Ok(StatResult {
                exists: true,
                is_file: meta.is_file(),
                is_dir: meta.is_dir(),
                is_symlink: meta.file_type().is_symlink(),
                size: meta.len(),
                modified_epoch_secs,
                readonly: meta.permissions().readonly(),
            })
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(StatResult {
            exists: false,
            is_file: false,
            is_dir: false,
            is_symlink: false,
            size: 0,
            modified_epoch_secs: 0,
            readonly: false,
        }),
        Err(e) => Err(format!("stat '{path}': {e}")),
    }
}

pub fn mkdir(path: &str) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("mkdir '{path}': {e}"))
}

pub fn delete_file(path: &str, recursive: bool) -> Result<(), String> {
    let p = Path::new(path);
    let meta = fs::symlink_metadata(p).map_err(|e| format!("delete '{path}': {e}"))?;
    if meta.is_dir() {
        if recursive {
            fs::remove_dir_all(p).map_err(|e| format!("rmdir_all '{path}': {e}"))
        } else {
            fs::remove_dir(p).map_err(|e| format!("rmdir '{path}': {e}"))
        }
    } else {
        fs::remove_file(p).map_err(|e| format!("remove '{path}': {e}"))
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

pub fn move_file(from: &str, to: &str) -> Result<(), String> {
    let src = Path::new(from);
    let dst = Path::new(to);
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if let Some(parent) = dst.parent()
                && !parent.as_os_str().is_empty()
                && !parent.exists()
            {
                fs::create_dir_all(parent)
                    .map_err(|me| format!("mkdir '{}': {me}", parent.display()))?;
                return fs::rename(src, dst)
                    .or_else(|re| {
                        if re.raw_os_error() == Some(18) {
                            move_cross_device(src, dst, from, to)
                        } else {
                            Err(format!("move '{from}' -> '{to}': {re}"))
                        }
                    });
            }
            Err(format!("move '{from}' -> '{to}': {e}"))
        }
        Err(e) if e.raw_os_error() == Some(18) => move_cross_device(src, dst, from, to),
        Err(e) => Err(format!("move '{from}' -> '{to}': {e}")),
    }
}

fn move_cross_device(src: &Path, dst: &Path, from: &str, to: &str) -> Result<(), String> {
    let meta = fs::symlink_metadata(src).map_err(|e| format!("move '{from}' -> '{to}': {e}"))?;
    if meta.is_dir() {
        copy_dir_recursive(src, dst).map_err(|e| format!("move '{from}' -> '{to}': {e}"))?;
        fs::remove_dir_all(src).map_err(|e| format!("move cleanup '{from}': {e}"))?;
    } else {
        fs::copy(src, dst).map_err(|e| format!("move '{from}' -> '{to}': {e}"))?;
        fs::remove_file(src).map_err(|e| format!("move cleanup '{from}': {e}"))?;
    }
    Ok(())
}

fn should_skip_dir(name: &str, include_hidden: bool) -> bool {
    if !include_hidden && name.starts_with('.') {
        return true;
    }
    SKIP_DIRS.contains(&name)
}

fn ext_matches_name(name: &str, ext: Option<&str>) -> bool {
    let Some(want) = ext else { return true };
    let want = want.trim_start_matches('.');
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(want))
        .unwrap_or(false)
}

fn ext_matches_path(path: &Path, ext: Option<&str>) -> bool {
    let Some(want) = ext else { return true };
    let want = want.trim_start_matches('.');
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case(want))
        .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
fn walk_collect(
    root: &Path,
    depth: usize,
    max_depth: usize,
    include_hidden: bool,
    ext: Option<&str>,
    max_entries: usize,
    include_sizes: bool,
    out: &mut Vec<DirEntryInfo>,
    truncated: &mut bool,
) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(root) else { return };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if should_skip_dir(&name_str, include_hidden) {
                continue;
            }
            if out.len() >= max_entries {
                *truncated = true;
                return;
            }
            let path = entry.path();
            out.push(DirEntryInfo {
                path: path.to_string_lossy().into_owned(),
                is_dir: true,
                size: 0,
            });
            walk_collect(
                &path,
                depth + 1,
                max_depth,
                include_hidden,
                ext,
                max_entries,
                include_sizes,
                out,
                truncated,
            );
        } else if ft.is_file() {
            if !include_hidden && name_str.starts_with('.') {
                continue;
            }
            if !ext_matches_name(&name_str, ext) {
                continue;
            }
            if out.len() >= max_entries {
                *truncated = true;
                return;
            }
            let size = if include_sizes {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };
            out.push(DirEntryInfo {
                path: entry.path().to_string_lossy().into_owned(),
                is_dir: false,
                size,
            });
        }
    }
}

pub fn list_dir_opts(
    root: &str,
    max_depth: usize,
    include_hidden: bool,
    max_entries: usize,
    extension: Option<&str>,
    include_sizes: bool,
) -> Result<ListDirResult, String> {
    let p = Path::new(root);
    let mut out = Vec::new();
    let mut truncated = false;
    match fs::read_dir(p) {
        Ok(_) => {
            walk_collect(
                p,
                0,
                max_depth,
                include_hidden,
                extension,
                max_entries,
                include_sizes,
                &mut out,
                &mut truncated,
            );
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(format!("list_dir: '{root}' does not exist"));
        }
        Err(_) => {
            // Regular file or unreadable directory: return empty.
            return Ok(ListDirResult {
                entries: out,
                truncated: false,
            });
        }
    }
    out.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(ListDirResult {
        entries: out,
        truncated,
    })
}

fn collect_files_for_search(
    root: &Path,
    depth: usize,
    max_depth: usize,
    ext: Option<&str>,
    include_hidden: bool,
    out: &mut Vec<PathBuf>,
    hit_file_cap: &mut bool,
) {
    if depth > max_depth {
        return;
    }
    let Ok(rd) = fs::read_dir(root) else { return };
    for entry in rd.flatten() {
        if out.len() >= MAX_SEARCH_FILES {
            *hit_file_cap = true;
            return;
        }
        let Ok(ft) = entry.file_type() else { continue };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if ft.is_dir() {
            if should_skip_dir(&name_str, include_hidden) {
                continue;
            }
            collect_files_for_search(
                &entry.path(),
                depth + 1,
                max_depth,
                ext,
                include_hidden,
                out,
                hit_file_cap,
            );
        } else if ft.is_file() {
            if !include_hidden && name_str.starts_with('.') {
                continue;
            }
            if !ext_matches_name(&name_str, ext) {
                continue;
            }
            out.push(entry.path());
        }
    }
}

#[inline]
fn is_probably_binary(bytes: &[u8]) -> bool {
    let check = &bytes[..bytes.len().min(BINARY_CHECK_BYTES)];
    check.contains(&0)
}

/// Fast byte-level substring search (zero-alloc).
#[inline]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    if nlen == 0 {
        return Some(0);
    }
    if haystack.len() < nlen {
        return None;
    }
    let first = needle[0];
    let mut i = 0usize;
    let limit = haystack.len() - nlen;
    while i <= limit {
        if haystack[i] == first && haystack[i..i + nlen] == *needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Zero-alloc ASCII case-insensitive byte search. `needle_lower` must already be ASCII lowercase.
#[inline]
fn find_subslice_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return Some(0);
    }
    if haystack.len() < nlen {
        return None;
    }
    let first = needle_lower[0];
    let mut i = 0usize;
    let limit = haystack.len() - nlen;
    while i <= limit {
        if haystack[i].to_ascii_lowercase() == first {
            let mut matched = true;
            for j in 1..nlen {
                if haystack[i + j].to_ascii_lowercase() != needle_lower[j] {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn format_snippet(raw_line: &str) -> String {
    let clean = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    if clean.len() <= 240 {
        return clean.to_owned();
    }
    let mut cut = 240;
    while cut > 0 && !clean.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut s = String::with_capacity(cut + 3);
    s.push_str(&clean[..cut]);
    s.push_str("...");
    s
}

#[inline]
fn read_non_binary_into(path: &Path, buf: &mut Vec<u8>) -> bool {
    buf.clear();
    let Ok(mut f) = File::open(path) else { return false };
    let mut header = [0u8; BINARY_CHECK_BYTES];
    let n = match f.read(&mut header) {
        Ok(n) => n,
        Err(_) => return false,
    };
    if n == 0 {
        return false;
    }
    if is_probably_binary(&header[..n]) {
        return false;
    }
    buf.extend_from_slice(&header[..n]);
    !(n == BINARY_CHECK_BYTES && f.read_to_end(buf).is_err())
}

#[allow(clippy::too_many_arguments)]
fn search_file_bytes(
    path: &Path,
    buf: &mut Vec<u8>,
    needle_bytes: &[u8],
    needle_str: &str,
    ascii_ci: bool,
    unicode_ci: bool,
    per_file: usize,
    remaining_global: usize,
    local: &mut Vec<SearchHit>,
) -> (usize, bool) {
    if !read_non_binary_into(path, buf) {
        return (0, false);
    }

    let mut path_str: Option<String> = None;
    let mut added = 0usize;
    let mut truncated = false;
    let file_cap = if per_file == 0 {
        remaining_global
    } else {
        per_file.min(remaining_global)
    };

    if unicode_ci {
        let Ok(text) = std::str::from_utf8(buf) else {
            return (0, false);
        };
        for (idx, line) in text.split('\n').enumerate() {
            if line.to_lowercase().contains(needle_str) {
                if added >= file_cap {
                    if added >= remaining_global {
                        truncated = true;
                    }
                    break;
                }
                let p = path_str.get_or_insert_with(|| path.to_string_lossy().into_owned());
                local.push(SearchHit {
                    path: p.clone(),
                    line: idx + 1,
                    text: format_snippet(line),
                });
                added += 1;
            }
        }
        return (added, truncated);
    }

    let mut search_pos = 0usize;
    let mut line_num = 1usize;
    let mut counted_until = 0usize;

    while search_pos < buf.len() {
        let rel = if ascii_ci {
            find_subslice_ascii_ci(&buf[search_pos..], needle_bytes)
        } else {
            find_subslice(&buf[search_pos..], needle_bytes)
        };
        let Some(rel_pos) = rel else { break };
        let hit_pos = search_pos + rel_pos;

        // Line boundaries for this hit.
        let line_start = buf[..hit_pos]
            .iter()
            .rposition(|&b| b == b'\n')
            .map(|p| p + 1)
            .unwrap_or(0);
        let line_end = buf[hit_pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|p| hit_pos + p)
            .unwrap_or(buf.len());

        // Validate UTF-8 only for the matched line.
        if let Ok(line_str) = std::str::from_utf8(&buf[line_start..line_end]) {
            if added >= file_cap {
                if added >= remaining_global {
                    truncated = true;
                }
                break;
            }
            line_num += count_newlines(&buf[counted_until..line_start]);
            counted_until = line_start;
            let p = path_str.get_or_insert_with(|| path.to_string_lossy().into_owned());
            local.push(SearchHit {
                path: p.clone(),
                line: line_num,
                text: format_snippet(line_str),
            });
            added += 1;
        }

        // Advance past this entire line so each line is emitted at most once.
        search_pos = line_end.saturating_add(1);
    }

    (added, truncated)
}

pub fn search_text_opts(
    root: &str,
    query: &str,
    opts: SearchOptions<'_>,
) -> Result<SearchResult, String> {
    if query.is_empty() {
        return Err("search_text: empty query".to_owned());
    }
    let p = Path::new(root);
    let meta = fs::metadata(p).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            format!("search_text: '{root}' does not exist")
        } else {
            format!("search_text: '{root}': {e}")
        }
    })?;

    if opts.max_results == 0 {
        return Ok(SearchResult {
            hits: Vec::new(),
            truncated: false,
        });
    }

    let mut files = Vec::new();
    let mut hit_file_cap = false;
    if meta.is_file() {
        // L-7: respect extension filter on single-file root.
        if ext_matches_path(p, opts.extension) {
            files.push(p.to_path_buf());
        }
    } else {
        collect_files_for_search(
            p,
            0,
            opts.max_depth,
            opts.extension,
            opts.include_hidden,
            &mut files,
            &mut hit_file_cap,
        );
    }

    // C-1: early return before chunks(chunk_size) to prevent chunks(0) panic.
    if files.is_empty() {
        return Ok(SearchResult {
            hits: Vec::new(),
            truncated: false,
        });
    }

    let ascii_ci = opts.case_insensitive && query.is_ascii();
    let unicode_ci = opts.case_insensitive && !query.is_ascii();
    let needle = if ascii_ci {
        query.to_ascii_lowercase()
    } else if unicode_ci {
        query.to_lowercase()
    } else {
        query.to_owned()
    };
    let needle_bytes = needle.as_bytes();

    if files.len() <= SEQ_THRESHOLD {
        let mut local = Vec::new();
        let mut buf = Vec::with_capacity(16 * 1024);
        let mut truncated = hit_file_cap;
        for path in &files {
            let remaining = opts.max_results.saturating_sub(local.len());
            if remaining == 0 {
                truncated = true;
                break;
            }
            let (_, file_trunc) = search_file_bytes(
                path,
                &mut buf,
                needle_bytes,
                &needle,
                ascii_ci,
                unicode_ci,
                opts.per_file,
                remaining,
                &mut local,
            );
            if file_trunc {
                truncated = true;
            }
        }
        return Ok(SearchResult {
            hits: local,
            truncated,
        });
    }

    let hits = Mutex::new(Vec::<SearchHit>::new());
    let found = AtomicUsize::new(0);
    let truncated = AtomicBool::new(hit_file_cap);
    let workers = max_workers(files.len());
    let chunk_size = files.len().div_ceil(workers);

    std::thread::scope(|s| {
        for chunk in files.chunks(chunk_size) {
            let needle = &needle;
            let hits = &hits;
            let found = &found;
            let truncated = &truncated;
            s.spawn(move || {
                let mut local = Vec::new();
                let mut buf = Vec::with_capacity(16 * 1024);
                for (idx, path) in chunk.iter().enumerate() {
                    let cur = found.load(Ordering::Relaxed);
                    if cur >= opts.max_results {
                        truncated.store(true, Ordering::Relaxed);
                        break;
                    }
                    let remaining = opts.max_results.saturating_sub(cur);
                    let (added, file_trunc) = search_file_bytes(
                        path,
                        &mut buf,
                        needle.as_bytes(),
                        needle,
                        ascii_ci,
                        unicode_ci,
                        opts.per_file,
                        remaining,
                        &mut local,
                    );
                    if file_trunc {
                        truncated.store(true, Ordering::Relaxed);
                    }
                    if added > 0 && found.fetch_add(added, Ordering::Relaxed) + added >= opts.max_results {
                        if idx + 1 < chunk.len() {
                            truncated.store(true, Ordering::Relaxed);
                        }
                        break;
                    }
                }
                if !local.is_empty()
                    && let Ok(mut g) = hits.lock()
                {
                    let remaining = opts.max_results.saturating_sub(g.len());
                    if local.len() > remaining {
                        truncated.store(true, Ordering::Relaxed);
                    }
                    g.extend(local.into_iter().take(remaining));
                }
            });
        }
    });

    Ok(SearchResult {
        hits: hits.into_inner().unwrap_or_default(),
        truncated: truncated.load(Ordering::Relaxed),
    })
}

pub fn search_text(
    root: &str,
    query: &str,
    case_insensitive: bool,
    max_results: usize,
    max_depth: usize,
    extension: Option<&str>,
) -> Result<Vec<SearchHit>, String> {
    search_text_opts(
        root,
        query,
        SearchOptions {
            case_insensitive,
            max_results,
            max_depth,
            extension,
            include_hidden: false,
            per_file: 0,
        },
    )
    .map(|r| r.hits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fastfs_unit_{}_{}_{}",
            name,
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_read_edit_roundtrip() {
        let dir = temp_dir("roundtrip");
        let file = dir.join("sub/hello.txt");
        let path_s = file.to_string_lossy().into_owned();

        let wr = write_file(&WriteRequest {
            path: path_s.clone(),
            content: "alpha\nbeta\ngamma\ndelta\n".into(),
            create_dirs: true,
            atomic: true,
            fsync: false,
        })
        .unwrap();
        assert_eq!(wr.lines, 4);

        let rr = read_file(&ReadRequest {
            path: path_s.clone(),
            start_line: Some(2),
            end_line: Some(3),
            max_bytes: None,
            line_numbers: true,
        })
        .unwrap();
        assert_eq!(rr.content, "2: beta\n3: gamma");
        assert_eq!(rr.start_line, 2);
        assert_eq!(rr.end_line, 3);
        assert_eq!(rr.total_lines, 0);
        assert!(rr.truncated);

        let er = edit_file(&EditRequest {
            path: path_s.clone(),
            edits: vec![EditOp {
                old: "beta".into(),
                new: "BETA".into(),
                replace_all: false,
            }],
            dry_run: false,
        })
        .unwrap();
        assert_eq!(er.replacements, 1);

        let hits = search_text(&dir.to_string_lossy(), "BETA", false, 10, 4, Some("txt")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_edge_cases() {
        let dir = temp_dir("read_edges");

        // Empty file with line_numbers
        let empty = dir.join("empty.txt");
        fs::write(&empty, "").unwrap();
        let rr = read_file(&ReadRequest {
            path: empty.to_string_lossy().into_owned(),
            start_line: None,
            end_line: None,
            max_bytes: None,
            line_numbers: true,
        })
        .unwrap();
        assert_eq!(rr.content, "");
        assert_eq!(rr.total_lines, 0);
        assert_eq!(rr.start_line, 0);
        assert_eq!(rr.end_line, 0);

        // start_line > total_lines
        let small = dir.join("small.txt");
        fs::write(&small, "one\ntwo\n").unwrap();
        let rr = read_file(&ReadRequest {
            path: small.to_string_lossy().into_owned(),
            start_line: Some(10),
            end_line: Some(20),
            max_bytes: None,
            line_numbers: false,
        })
        .unwrap();
        assert_eq!(rr.content, "");
        assert_eq!(rr.total_lines, 2);
        assert_eq!(rr.start_line, 0);
        assert_eq!(rr.end_line, 0);

        // max_bytes mid-file tracks accurate end_line
        let multi = dir.join("multi.txt");
        fs::write(&multi, "line1\nline2\nline3\nline4\nline5\n").unwrap();
        let rr = read_file(&ReadRequest {
            path: multi.to_string_lossy().into_owned(),
            start_line: Some(1),
            end_line: Some(5),
            max_bytes: Some(11),
            line_numbers: false,
        })
        .unwrap();
        assert!(rr.truncated);
        assert_eq!(rr.end_line, 2);

        // max_bytes mid-UTF-8 char boundary
        let utf8 = dir.join("utf8.txt");
        fs::write(&utf8, "héllo 🌍 world").unwrap();
        let rr = read_file(&ReadRequest {
            path: utf8.to_string_lossy().into_owned(),
            start_line: None,
            end_line: None,
            max_bytes: Some(9),
            line_numbers: false,
        })
        .unwrap();
        assert!(rr.truncated);
        assert!(std::str::from_utf8(rr.content.as_bytes()).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_preserves_permissions_and_symlinks() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};

            let dir = temp_dir("write_perms");
            let script = dir.join("run.sh");
            fs::write(&script, "#!/bin/sh\necho old\n").unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

            write_file(&WriteRequest {
                path: script.to_string_lossy().into_owned(),
                content: "#!/bin/sh\necho new\n".into(),
                create_dirs: true,
                atomic: true,
                fsync: false,
            })
            .unwrap();
            let mode = fs::metadata(&script).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);

            // Symlink preservation
            let target = dir.join("real.txt");
            let link = dir.join("link.txt");
            fs::write(&target, "orig").unwrap();
            symlink(&target, &link).unwrap();

            write_file(&WriteRequest {
                path: link.to_string_lossy().into_owned(),
                content: "updated".into(),
                create_dirs: false,
                atomic: true,
                fsync: false,
            })
            .unwrap();
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert_eq!(fs::read_to_string(&target).unwrap(), "updated");

            // Rename failure cleans up temp file
            let err = write_file(&WriteRequest {
                path: dir.to_string_lossy().into_owned(),
                content: "boom".into(),
                create_dirs: false,
                atomic: true,
                fsync: false,
            });
            assert!(err.is_err());
            let leftovers: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(".fastfs.tmp."))
                .collect();
            assert!(leftovers.is_empty());

            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn edit_overlapping_empty_and_replace_all() {
        let dir = temp_dir("edit_edges");
        let f = dir.join("a.txt");
        let p = f.to_string_lossy().into_owned();
        fs::write(&f, "aaa").unwrap();

        // Overlapping match must error when replace_all: false
        let err = edit_file(&EditRequest {
            path: p.clone(),
            edits: vec![EditOp {
                old: "aa".into(),
                new: "bb".into(),
                replace_all: false,
            }],
            dry_run: false,
        });
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("multiple"));

        // Empty ops is a no-op
        let er = edit_file(&EditRequest {
            path: p.clone(),
            edits: vec![],
            dry_run: false,
        })
        .unwrap();
        assert_eq!(er.replacements, 0);
        assert_eq!(fs::read_to_string(&f).unwrap(), "aaa");

        // replace_all 0 matches errors without rewriting
        let err = edit_file(&EditRequest {
            path: p.clone(),
            edits: vec![EditOp {
                old: "zzz".into(),
                new: "yyy".into(),
                replace_all: true,
            }],
            dry_run: false,
        });
        assert!(err.is_err());

        // replace_all multi matches
        fs::write(&f, "x1 x2 x3").unwrap();
        let er = edit_file(&EditRequest {
            path: p.clone(),
            edits: vec![EditOp {
                old: "x".into(),
                new: "Y".into(),
                replace_all: true,
            }],
            dry_run: false,
        })
        .unwrap();
        assert_eq!(er.replacements, 3);
        assert_eq!(fs::read_to_string(&f).unwrap(), "Y1 Y2 Y3");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_empty_hidden_binary_per_file_and_ext() {
        let dir = temp_dir("search_edges");
        let root = dir.to_string_lossy().into_owned();

        // Empty dir must NOT panic (C-1)
        let r = search_text_opts(&root, "hello", SearchOptions::default()).unwrap();
        assert!(r.hits.is_empty());
        assert!(!r.truncated);

        // max_results: 0
        fs::write(dir.join("a.rs"), "hello\nhello\nhello\n").unwrap();
        fs::write(dir.join(".secret"), "hello secret\n").unwrap();
        fs::write(dir.join("bin.dat"), b"hello\0world").unwrap();

        let r = search_text_opts(
            &root,
            "hello",
            SearchOptions {
                max_results: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.hits.is_empty());

        // 0 files matching ext must NOT panic
        let r = search_text_opts(
            &root,
            "hello",
            SearchOptions {
                extension: Some("py"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.hits.is_empty());

        // Single-file root respects ext filter
        let single_rs = dir.join("a.rs").to_string_lossy().into_owned();
        let r = search_text_opts(
            &single_rs,
            "hello",
            SearchOptions {
                extension: Some("py"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r.hits.is_empty());

        // Hidden file skipped by default, binary skipped always
        let r = search_text_opts(&root, "hello", SearchOptions::default()).unwrap();
        assert_eq!(r.hits.len(), 3);

        // Hidden file included when include_hidden: true
        let r = search_text_opts(
            &root,
            "hello",
            SearchOptions {
                include_hidden: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.hits.len(), 4);

        // per_file cap
        let r = search_text_opts(
            &root,
            "hello",
            SearchOptions {
                per_file: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.hits.len(), 2);

        // ASCII case-insensitive search
        let r = search_text_opts(
            &root,
            "HELLO",
            SearchOptions {
                case_insensitive: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r.hits.len(), 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_dir_sorted_hidden_ext_and_sizes() {
        let dir = temp_dir("list_edges");
        fs::write(dir.join("z.rs"), "1234").unwrap();
        fs::write(dir.join("a.rs"), "12").unwrap();
        fs::write(dir.join("b.txt"), "123").unwrap();
        fs::write(dir.join(".hidden.rs"), "1").unwrap();
        let root = dir.to_string_lossy().into_owned();

        let res = list_dir_opts(&root, 0, false, 10, Some("rs"), false).unwrap();
        assert_eq!(res.entries.len(), 2);
        assert!(res.entries[0].path.ends_with("a.rs"));
        assert!(res.entries[1].path.ends_with("z.rs"));
        assert_eq!(res.entries[0].size, 0);
        assert!(!res.truncated);

        let res = list_dir_opts(&root, 0, true, 2, Some("rs"), true).unwrap();
        assert_eq!(res.entries.len(), 2);
        assert!(res.truncated);
        assert!(res.entries[0].size > 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stat_mkdir_move_delete_and_outline() {
        let dir = temp_dir("ops_outline");
        let sub = dir.join("nested");
        mkdir(&sub.to_string_lossy()).unwrap();
        let f1 = sub.join("code.rs");
        fs::write(
            &f1,
            "use std::io;\n\npub struct Foo {\n    x: i32,\n}\n\npub fn bar() {\n    let y = 1;\n}\n",
        )
        .unwrap();

        let ol = read_outline(&f1.to_string_lossy(), 50).unwrap();
        assert!(ol.content.contains("3: pub struct Foo"));
        assert!(ol.content.contains("7: pub fn bar()"));
        assert!(!ol.content.contains("let y = 1"));

        let f2 = dir.join("moved/code.rs");
        move_file(&f1.to_string_lossy(), &f2.to_string_lossy()).unwrap();
        assert!(!stat_file(&f1.to_string_lossy()).unwrap().exists);
        assert!(stat_file(&f2.to_string_lossy()).unwrap().is_file);

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = dir.join("dir_link");
            symlink(dir.join("moved"), &link).unwrap();
            assert!(stat_file(&link.to_string_lossy()).unwrap().is_symlink);
            delete_file(&link.to_string_lossy(), true).unwrap();
            // Target directory must still exist!
            assert!(stat_file(&f2.to_string_lossy()).unwrap().exists);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_chained_dangling_symlink_and_loop_error() {
        use std::os::unix::fs::symlink;
        let dir = temp_dir("sym_chain");
        let missing = dir.join("missing_final.txt");
        let link2 = dir.join("link2");
        let link1 = dir.join("link1");
        symlink("missing_final.txt", &link2).unwrap();
        symlink("link2", &link1).unwrap();

        write_file(&WriteRequest {
            path: link1.to_string_lossy().into_owned(),
            content: "hello".into(),
            create_dirs: false,
            atomic: true,
            fsync: false,
        })
        .unwrap();

        assert!(fs::symlink_metadata(&link1).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(&link2).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_to_string(&missing).unwrap(), "hello");

        // Symlink loop must return an error without clobbering either link.
        let loop_a = dir.join("loop_a");
        let loop_b = dir.join("loop_b");
        symlink("loop_b", &loop_a).unwrap();
        symlink("loop_a", &loop_b).unwrap();

        let err = write_file(&WriteRequest {
            path: loop_a.to_string_lossy().into_owned(),
            content: "nope".into(),
            create_dirs: false,
            atomic: true,
            fsync: false,
        })
        .unwrap_err();
        assert!(
            err.contains("too many levels of symbolic links"),
            "unexpected error: {err}"
        );
        assert!(fs::symlink_metadata(&loop_a).unwrap().file_type().is_symlink());
        assert!(fs::symlink_metadata(&loop_b).unwrap().file_type().is_symlink());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_raw_utf8_prefix_inside_first_multibyte_char() {
        let dir = temp_dir("utf8_first");
        let f = dir.join("emoji.txt");
        fs::write(&f, "😀😀\n").unwrap();
        let path = f.to_string_lossy().into_owned();

        for max in [1usize, 2, 3] {
            let rr = read_file(&ReadRequest {
                path: path.clone(),
                start_line: None,
                end_line: None,
                max_bytes: Some(max),
                line_numbers: false,
            })
            .unwrap();
            assert_eq!(rr.content, "", "max={max}");
            assert!(rr.truncated, "max={max}");
        }

        let rr = read_file(&ReadRequest {
            path,
            start_line: None,
            end_line: None,
            max_bytes: Some(4),
            line_numbers: false,
        })
        .unwrap();
        assert_eq!(rr.content, "😀");
        assert!(rr.truncated);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_bounded_stops_at_end_line_cleanly() {
        let dir = temp_dir("bounded_stop");
        let f = dir.join("lines.txt");
        fs::write(&f, "l1\nl2\nl3\nl4\nl5\n").unwrap();
        let path = f.to_string_lossy().into_owned();

        // Explicit end_line before EOF marks unknown total_lines=0 and truncated=true
        let rr = read_file(&ReadRequest {
            path: path.clone(),
            start_line: Some(1),
            end_line: Some(2),
            max_bytes: None,
            line_numbers: false,
        })
        .unwrap();
        assert_eq!(rr.content, "l1\nl2");
        assert_eq!(rr.start_line, 1);
        assert_eq!(rr.end_line, 2);
        assert_eq!(rr.total_lines, 0);
        assert!(rr.truncated);

        // Explicit end_line equal to exact EOF knows exact total_lines and truncated=false
        let rr = read_file(&ReadRequest {
            path,
            start_line: Some(1),
            end_line: Some(5),
            max_bytes: None,
            line_numbers: false,
        })
        .unwrap();
        assert_eq!(rr.start_line, 1);
        assert_eq!(rr.end_line, 5);
        assert_eq!(rr.total_lines, 5);
        assert!(!rr.truncated);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parallel_search_marks_truncated_at_exact_max_results_boundary() {
        let dir = temp_dir("search_trunc_par");
        for i in 0..32 {
            fs::write(dir.join(format!("f{i:02}.txt")), "needle line\n").unwrap();
        }
        let root = dir.to_string_lossy().into_owned();
        let res = search_text_opts(
            &root,
            "needle",
            SearchOptions {
                max_results: 4,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(res.hits.len(), 4);
        assert!(res.truncated);

        let _ = fs::remove_dir_all(&dir);
    }
}
