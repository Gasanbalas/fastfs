mod fs_ops;
mod json;
mod mcp;

use fs_ops::{EditOp, EditRequest, ReadRequest, SearchOptions, WriteRequest};
use std::io::{self, BufWriter, Read, Write};
use std::time::Instant;

fn usage_text() -> String {
    format!(
        "fastfs {} — Ultra-low-latency Rust MCP server & CLI for AI file ops\n\
         \n\
         USAGE:\n\
         \tfastfs mcp                                         Start persistent stdio MCP server\n\
         \tfastfs read <path> [start] [end] [-n] [--ol]       Read file (line range, nums, outline)\n\
         \tfastfs write <path>                                Write stdin atomically to <path>\n\
         \tfastfs edit <path> <old> <new> [--all] [--dry]     Replace text atomically\n\
         \tfastfs grep <path> <query> [-i] [--hid] [--ext=rs] Parallel recursive search\n\
         \tfastfs list <path> [depth] [--hid] [--sz] [--ext=rs] Fast sorted directory listing\n\
         \tfastfs stat <path>                                 Print file metadata\n\
         \tfastfs mkdir <path>                                Create directory recursively\n\
         \tfastfs mv <from> <to>                              Move/rename file or dir\n\
         \tfastfs rm <path> [-r]                              Remove file or dir\n\
         \tfastfs bench                                       Run local microbenchmark\n\
         \tfastfs --version | -V                              Print version\n\
         \tfastfs --help | -h                                 Print this help",
        env!("CARGO_PKG_VERSION")
    )
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_bench() -> Result<(), String> {
    let base = std::env::temp_dir().join(format!("fastfs_bench_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let _guard = TempDirGuard(base.clone());

    let count = 200usize;
    let payload = "line 1: fastfs rust benchmark payload\n".repeat(40); // ~1.5 KB/file
    let write_reqs: Vec<WriteRequest> = (0..count)
        .map(|i| WriteRequest {
            path: base
                .join(format!("f_{i:03}.rs"))
                .to_string_lossy()
                .into_owned(),
            content: format!("{payload}// id={i}\n"),
            create_dirs: false,
            atomic: true,
            fsync: false,
        })
        .collect();

    let t0 = Instant::now();
    let wres = fs_ops::write_files(&write_reqs);
    let w_elapsed = t0.elapsed();
    let w_ok = wres.iter().filter(|r| r.is_ok()).count();

    let read_reqs: Vec<ReadRequest> = write_reqs
        .iter()
        .map(|w| ReadRequest {
            path: w.path.clone(),
            start_line: None,
            end_line: None,
            max_bytes: None,
            line_numbers: false,
        })
        .collect();

    let t1 = Instant::now();
    let rres = fs_ops::read_files(&read_reqs);
    let r_elapsed = t1.elapsed();
    let r_ok = rres.iter().filter(|r| r.is_ok()).count();

    let edit_reqs: Vec<EditRequest> = (0..count)
        .map(|i| EditRequest {
            path: base
                .join(format!("f_{i:03}.rs"))
                .to_string_lossy()
                .into_owned(),
            edits: vec![EditOp {
                old: format!("// id={i}"),
                new: format!("// edited={i}"),
                replace_all: false,
            }],
            dry_run: false,
        })
        .collect();

    let t2 = Instant::now();
    let eres = fs_ops::edit_files(&edit_reqs);
    let e_elapsed = t2.elapsed();
    let e_ok = eres.iter().filter(|r| r.is_ok()).count();

    let t3 = Instant::now();
    let hits = fs_ops::search_text(&base.to_string_lossy(), "edited=1", false, 500, 4, Some("rs"))?;
    let s_elapsed = t3.elapsed();

    println!("fastfs benchmark ({count} files, ~{} B each):", payload.len());
    println!(
        "  write_files (atomic, parallel): {w_ok}/{count} in {:.2} ms ({:.1} µs/file)",
        w_elapsed.as_secs_f64() * 1000.0,
        w_elapsed.as_secs_f64() * 1e6 / count as f64
    );
    println!(
        "  read_files  (parallel):         {r_ok}/{count} in {:.2} ms ({:.1} µs/file)",
        r_elapsed.as_secs_f64() * 1000.0,
        r_elapsed.as_secs_f64() * 1e6 / count as f64
    );
    println!(
        "  edit_files  (atomic, parallel): {e_ok}/{count} in {:.2} ms ({:.1} µs/file)",
        e_elapsed.as_secs_f64() * 1000.0,
        e_elapsed.as_secs_f64() * 1e6 / count as f64
    );
    println!(
        "  search_text (parallel):         {} hits in {:.2} ms",
        hits.len(),
        s_elapsed.as_secs_f64() * 1000.0
    );
    Ok(())
}

/// Split args into `(flags, positionals)`, honoring `--` as end-of-flags.
fn split_flags(args: &[String]) -> (Vec<&str>, Vec<&str>) {
    let mut flags = Vec::new();
    let mut pos = Vec::new();
    let mut after_dd = false;
    for a in args {
        let s = a.as_str();
        if after_dd {
            pos.push(s);
        } else if s == "--" {
            after_dd = true;
        } else if s.starts_with('-') && s.len() > 1 {
            flags.push(s);
        } else {
            pos.push(s);
        }
    }
    (flags, pos)
}

fn parse_usize_arg(raw: &str, name: &str) -> Result<usize, String> {
    raw.parse::<usize>()
        .map_err(|_| format!("invalid {name}: '{raw}' (expected non-negative integer)"))
}

fn run_cli(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        eprintln!("{}", usage_text());
        std::process::exit(1);
    }

    match args[1].as_str() {
        "mcp" => mcp::run_stdio().map_err(|e| format!("mcp io error: {e}")),
        "read" => {
            let (flags, pos) = split_flags(&args[2..]);
            let mut line_numbers = false;
            let mut outline = false;
            for f in flags {
                match f {
                    "-n" | "--line-numbers" => line_numbers = true,
                    "--ol" | "--outline" => outline = true,
                    other => return Err(format!("unknown flag for read: {other}")),
                }
            }
            if pos.is_empty() {
                return Err("usage: fastfs read <path> [start] [end] [-n] [--ol]".into());
            }
            if outline {
                let r = fs_ops::read_outline(pos[0], 200)?;
                print!("{}", r.content);
                return Ok(());
            }
            let start_line = match pos.get(1) {
                Some(s) => Some(parse_usize_arg(s, "start line")?),
                None => None,
            };
            let end_line = match pos.get(2) {
                Some(s) => Some(parse_usize_arg(s, "end line")?),
                None => None,
            };
            fs_ops::read_file(&ReadRequest {
                path: pos[0].to_owned(),
                start_line,
                end_line,
                max_bytes: None,
                line_numbers,
            })
            .map(|r| print!("{}", r.content))
        }
        "write" => {
            let (_flags, pos) = split_flags(&args[2..]);
            if pos.is_empty() {
                return Err("usage: fastfs write <path> (reads content from stdin)".into());
            }
            let mut content = String::new();
            io::stdin()
                .read_to_string(&mut content)
                .map_err(|e| e.to_string())
                .and_then(|_| {
                    fs_ops::write_file(&WriteRequest {
                        path: pos[0].to_owned(),
                        content,
                        create_dirs: true,
                        atomic: true,
                        fsync: false,
                    })
                })
                .map(|r| println!("wrote {} bytes ({} lines) to {}", r.bytes, r.lines, r.path))
        }
        "edit" => {
            let (flags, pos) = split_flags(&args[2..]);
            let mut replace_all = false;
            let mut dry_run = false;
            for f in flags {
                match f {
                    "--all" => replace_all = true,
                    "--dry" | "--dry-run" => dry_run = true,
                    other => return Err(format!("unknown flag for edit: {other}")),
                }
            }
            if pos.len() < 3 {
                return Err("usage: fastfs edit <path> <old> <new> [--all] [--dry]".into());
            }
            fs_ops::edit_file(&EditRequest {
                path: pos[0].to_owned(),
                edits: vec![EditOp {
                    old: pos[1].to_owned(),
                    new: pos[2].to_owned(),
                    replace_all,
                }],
                dry_run,
            })
            .map(|r| {
                let tag = if r.dry_run { "dry-run" } else { "edited" };
                println!("{tag} {} ({} replacements, {} bytes)", r.path, r.replacements, r.bytes);
            })
        }
        "grep" => {
            let (flags, pos) = split_flags(&args[2..]);
            let mut ci = false;
            let mut include_hidden = false;
            let mut ext: Option<&str> = None;
            for f in flags {
                if f == "-i" || f == "--ignore-case" {
                    ci = true;
                } else if f == "--hid" || f == "--hidden" {
                    include_hidden = true;
                } else if let Some(v) = f.strip_prefix("--ext=") {
                    ext = Some(v);
                } else {
                    return Err(format!("unknown flag for grep: {f}"));
                }
            }
            if pos.len() < 2 {
                return Err("usage: fastfs grep <path> <query> [-i] [--hid] [--ext=rs]".into());
            }
            let sr = fs_ops::search_text_opts(
                pos[0],
                pos[1],
                SearchOptions {
                    case_insensitive: ci,
                    max_results: 200,
                    max_depth: 16,
                    extension: ext,
                    include_hidden,
                    per_file: 0,
                },
            )?;
            let stdout = io::stdout();
            let mut w = BufWriter::new(stdout.lock());
            for h in sr.hits {
                let _ = writeln!(w, "{}:{}:{}", h.path, h.line, h.text);
            }
            let _ = w.flush();
            Ok(())
        }
        "list" => {
            let (flags, pos) = split_flags(&args[2..]);
            let mut include_hidden = false;
            let mut include_sizes = false;
            let mut ext: Option<&str> = None;
            for f in flags {
                if f == "--hid" || f == "--hidden" {
                    include_hidden = true;
                } else if f == "--sz" || f == "--size" {
                    include_sizes = true;
                } else if let Some(v) = f.strip_prefix("--ext=") {
                    ext = Some(v);
                } else {
                    return Err(format!("unknown flag for list: {f}"));
                }
            }
            if pos.is_empty() {
                return Err(
                    "usage: fastfs list <path> [max_depth] [--hid] [--sz] [--ext=rs]".into(),
                );
            }
            let max_depth = match pos.get(1) {
                Some(s) => parse_usize_arg(s, "max_depth")?,
                None => 3,
            };
            let lr = fs_ops::list_dir_opts(pos[0], max_depth, include_hidden, 500, ext, include_sizes)?;
            let stdout = io::stdout();
            let mut w = BufWriter::new(stdout.lock());
            for e in lr.entries {
                if e.is_dir {
                    let _ = writeln!(w, "{}/", e.path);
                } else if include_sizes {
                    let _ = writeln!(w, "{} ({} B)", e.path, e.size);
                } else {
                    let _ = writeln!(w, "{}", e.path);
                }
            }
            if lr.truncated {
                let _ = writeln!(w, "... (truncated at 500)");
            }
            let _ = w.flush();
            Ok(())
        }
        "stat" => {
            let (_flags, pos) = split_flags(&args[2..]);
            if pos.is_empty() {
                return Err("usage: fastfs stat <path>".into());
            }
            fs_ops::stat_file(pos[0]).map(|s| {
                println!(
                    "exists={} file={} dir={} symlink={} size={} mtime={} readonly={}",
                    s.exists, s.is_file, s.is_dir, s.is_symlink, s.size, s.modified_epoch_secs, s.readonly
                );
            })
        }
        "mkdir" => {
            let (_flags, pos) = split_flags(&args[2..]);
            if pos.is_empty() {
                return Err("usage: fastfs mkdir <path>".into());
            }
            fs_ops::mkdir(pos[0]).map(|_| println!("ok mkdir {}", pos[0]))
        }
        "mv" => {
            let (_flags, pos) = split_flags(&args[2..]);
            if pos.len() < 2 {
                return Err("usage: fastfs mv <from> <to>".into());
            }
            fs_ops::move_file(pos[0], pos[1]).map(|_| println!("ok mv {} -> {}", pos[0], pos[1]))
        }
        "rm" => {
            let (flags, pos) = split_flags(&args[2..]);
            let mut recursive = false;
            for f in flags {
                match f {
                    "-r" | "-R" | "--recursive" => recursive = true,
                    other => return Err(format!("unknown flag for rm: {other}")),
                }
            }
            if pos.is_empty() {
                return Err("usage: fastfs rm <path> [-r]".into());
            }
            fs_ops::delete_file(pos[0], recursive).map(|_| println!("ok rm {}", pos[0]))
        }
        "bench" => run_bench(),
        "-V" | "--version" => {
            println!("fastfs {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "-h" | "--help" | "help" => {
            println!("{}", usage_text());
            Ok(())
        }
        other => Err(format!("unknown command: {other}")),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Err(e) = run_cli(&args) {
        eprintln!("fastfs error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn split_flags_handles_before_after_and_double_dash() {
        let a = s(&["-i", "--ext=rs", "src", "foo", "--", "-dashfile"]);
        let (flags, pos) = split_flags(&a);
        assert_eq!(flags, vec!["-i", "--ext=rs"]);
        assert_eq!(pos, vec!["src", "foo", "-dashfile"]);
    }

    #[test]
    fn read_flag_only_errors_without_panic() {
        let err = run_cli(&s(&["fastfs", "read", "-n"]));
        assert!(err.is_err());
        assert!(err.unwrap_err().contains("usage: fastfs read"));
    }

    #[test]
    fn invalid_numeric_args_return_error() {
        assert!(parse_usize_arg("abc", "start line").is_err());
        assert!(parse_usize_arg("-5", "max_depth").is_err());
        assert_eq!(parse_usize_arg("42", "start line").unwrap(), 42);
    }
}
