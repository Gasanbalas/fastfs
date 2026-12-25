# Project: fastfs-plugin (Polish & Finalize)

## Architecture
Zero-dependency Rust 1.100.0 (edition 2024) MCP stdio server, CLI, and Antigravity plugin (`fastfs`).
- `src/json.rs` — 100% safe, zero-crate RFC 8259 JSON parser (borrowed `Json<'a>` with `Cow<'a, str>`), serializer (lookup-table string escaping, stack integer formatting), and strict typed accessors.
- `src/fs_ops.rs` — Parallel/sequential filesystem engine (`read`, `write`, `edit`, `stat`, `mkdir`, `mv`, `rm`, `list_dir`, `search_text`) with `OnceLock`-cached CPU/PID, optimistic dir creation, permission- & symlink-preserving atomic writes, streaming bounded reads, byte-level search with reusable worker buffers, and zero-alloc ASCII case-insensitive matching.
- `src/mcp.rs` — Persistent NDJSON stdio JSON-RPC 2.0 MCP server exposing 5 ultra-compact tools (`read`, `write`, `edit`, `find`, `op`) + legacy aliases. Streams responses directly into reusable `out_buf`, uses static `const TOOLS_LIST_JSON`, zero-clone `arguments` borrowing, batch JSON-RPC support, token-efficient grouped/relative outputs, and zero-overhead on-demand `op:"stats"` savings tracking.
- `src/main.rs` — CLI entry point (`mcp`, `read`, `write`, `edit`, `grep`, `list`, `stat`, `mkdir`, `mv`, `rm`, `bench`, `--help`, `--version`) with `BufWriter` output and proper flag parsing.
- Plugin files: `plugin.json`, `mcp_config.json`, `rules/AGENTS.md`, `skills/fastfs/SKILL.md`, `install.sh`, `.gitignore`, `README.md`.
- Tests: unit tests in `src/json.rs`, `src/fs_ops.rs`, `src/mcp.rs`; E2E/CLI/install integration tests in `tests/integration.rs`.

## Code Layout
```
fastfs-plugin/
├── Cargo.toml
├── Cargo.lock
├── .gitignore
├── README.md
├── plugin.json
├── mcp_config.json
├── install.sh
├── rules/
│   └── AGENTS.md
├── skills/
│   └── fastfs/
│       └── SKILL.md
├── src/
│   ├── main.rs
│   ├── json.rs
│   ├── fs_ops.rs
│   └── mcp.rs
└── tests/
    └── integration.rs
```

## Feature Inventory
Every Survey finding is assigned a milestone (none unassigned).

| # | Feature | Description | Milestone | Source |
|---|---------|-------------|-----------|--------|
| F1 | Zero-clone MCP args | Borrow `&Json` instead of `p.get("arguments").cloned()` | M1 | survey_1 |
| F2 | Direct JSON-RPC streaming | Stream responses into `out_buf`, `ping` fast path, `const TOOLS_LIST_JSON` | M1 | survey_1 |
| F3 | Pre-sized output buffers | `String::with_capacity` in `read`/`write`/`edit`/`find` | M1 | survey_1 |
| F4 | Fast byte-level `search_text` | Reusable worker `Vec<u8>`, whole-buffer byte search, zero-alloc ASCII `-i`, 4 KiB binary check before full read | M1 | survey_1, survey_3 |
| F5 | Optimistic `write_file` | Try `File::create` first, `create_dir_all` only on `NotFound`; drop redundant `parent.exists()` stat | M1 | survey_1 |
| F6 | Cached CPU/PID + smart parallelism | `OnceLock` for `available_parallelism()` and `process::id()`; sequential fast path for small batches (`n <= 4`) | M1 | survey_1 |
| F7 | Zero-stat `list_dir` | Use `entry.file_type()` without `entry.metadata()` unless `sz:true` requested; filter before `entry.path()`; skip redundant `p.exists()` | M1 | survey_1 |
| F8 | Single-pass `edit_file` | Single-pass `replace_all` (skip alloc if 0 hits), internal `write_bytes` (no path clone / `count_lines`) | M1 | survey_1 |
| F9 | Bounded/streaming `read_file` | Avoid loading entire huge file when `start_line`/`end_line`/`max_bytes` is set | M1 | survey_1 |
| F10 | Optimized safe `src/json.rs` | Borrowed `Json<'a>` (`Cow<'a, str>`), pre-sized containers, nibble `parse_hex4`, lookup-table `write_escaped_str`, stack int fmt | M1 | survey_1 |
| F11 | Large stdio buffers | `BufReader::with_capacity(64 * 1024, stdin.lock())`, direct stdout write (skip `LineWriter` scan), CLI `BufWriter` | M1 | survey_1 |
| F12 | Release profile `lto = "fat"` | Cross-module LTO for smaller/faster binary | M1 | survey_1 |
| F13 | Relative paths in `find` | Strip root prefix when listing/searching a directory (`abs:true` keeps full path; single-file root keeps path) | M1 | survey_2 |
| F14 | Grouped + trimmed `find` search | Group consecutive hits under `<rel_path>` header, `trim()` line text, keep snippet cap | M1 | survey_2 |
| F15 | Compact `find` modes & caps | `m:"f"`/`"files"` (paths+counts), `m:"c"`/`"count"` (total+per-file), per-file cap `pf`, truncation hint when `max` hit | M1 | survey_2 |
| F16 | Sorted `list_dir` + truncation hint | Deterministic sorted output; append truncation line when capped | M1 | survey_2 |
| F17 | Tight `read` headers & accurate `end_line` | Track real emitted last line on `max_bytes`, concise `--- <rel> ---` headers, omit `(1-N/N)` on full reads, no double `\n` | M1 | survey_2 |
| F18 | Compact `read` outline mode | Optional `ol:true` / `mode:"outline"` heuristic symbol/heading outline with line numbers | M1 | survey_2 |
| F19 | On-demand `op:"stats"` tracker | Zero-overhead in-memory session stats (calls, out_bytes, est_tokens, est_baseline_bytes, saved_pct); `p` optional for `stats` | M1 | survey_2 |
| F20 | Tighter docs & stale comment fix | Update `rules/AGENTS.md`, `skills/fastfs/SKILL.md`, `tools/list`, and `src/mcp.rs:4` comment; document `files:["a","b"]`, `max`, `dry`, `hid`, `m`, `pf`, `ol`, `abs`, `sz`, `stats` | M2 | survey_2 |
| F21 | Fix C-1 `chunks(0)` panic | Early return in `search_text` when `files.is_empty()` or `max_results == 0` | M1 | survey_3 |
| F22 | Fix H-1 CLI `read -n` panic | Guard `pos.is_empty()` in `src/main.rs` | M1 | survey_3 |
| F23 | Fix H-2 atomic write perms & symlinks | Preserve existing file mode (`0755`/`0600`) and follow/preserve symlink targets on atomic write | M1 | survey_3 |
| F24 | Fix H-3 overlapping edit match | Check `content[pos + first_char_len..].contains(&op.old)` in `edit_file` | M1 | survey_3 |
| F25 | Fix H-4 JSON-RPC batch support | Handle JSON-RPC 2.0 batch arrays in `mcp.rs` | M1 | survey_3 |
| F26 | MCP compliance (M-1..M-5) | Partial batch `isError:true`; `protocolVersion` negotiation; validate `jsonrpc:"2.0"` & `Json::Obj` / `params` (`-32600`/`-32602`); invalid UTF-8 stdin → `-32700`; empty `files:[]` → error | M1 | survey_3 |
| F27 | JSON strictness (M-6..M-8, L-1) | `get_i64` rejects floats instead of truncating; `parse_number` rejects overflow `INFINITY`/`NaN`; consistent duplicate keys (last-wins or reject); strict `depth >= MAX_DEPTH` | M1 | survey_3 |
| F28 | `read`/`edit`/`search` edge cases (M-9..M-13, L-7) | Empty file + `ln:true`, `start_line > total_lines` header, mid-line `max_bytes`, CRLF consistency; empty `ops:[]` no-op; skip hidden files in `search_text` unless `hid:true`; single-file `ext` filter | M1 | survey_3 |
| F29 | CLI ergonomics & small ops (M-14, L-9, L-11) | `--version`/`-V`, `--help` to stdout, proper flag-before-positional parsing, parse errors for invalid nums/depth, `mkdir`/`mv`/`rm` CLI subcommands, clean temp dir on `run_bench` err, legacy `stat_file` `"l"` symlink, `mv` cross-device fallback | M1 | survey_3 |
| F30 | Packaging & install hardening (M-15, M-16, L-12) | `install.sh` JSON-escaped `${BIN}`, `cargo` check, stale file cleanup, verify `mcp_config.json`, install to `~/.gemini/config/plugins/fastfs/`; richer `plugin.json`; `.gitignore`; `README.md` | M2 | survey_3 |
| F31 | Unit & E2E test suite | Unit tests in `src/{json,fs_ops,mcp}.rs` (M1) + `tests/integration.rs` CLI/MCP/`install.sh` E2E tests (M2) | M1/M2 | survey_3 |

## Milestones
| # | Name | Scope | Dependencies | Status |
|---|------|-------|-------------|--------|
| M1 | Core Engine, JSON, MCP Protocol, CLI, Safety & Performance | `Cargo.toml`, `src/json.rs`, `src/fs_ops.rs`, `src/mcp.rs`, `src/main.rs` + unit tests (F1–F19, F21–F29, unit part of F31) | none | DONE |
| M2 | Docs, Packaging, Install Hardening, Integration Tests & Final Verification | `rules/AGENTS.md`, `skills/fastfs/SKILL.md`, `plugin.json`, `install.sh`, `.gitignore`, `README.md`, `tests/integration.rs` + install to `~/.gemini/config/plugins/fastfs/` + final benchmarks (F20, F30, E2E part of F31) | M1 | DONE |

## Interface Contracts
### Backward Compatibility Contract (All MCP Tools & Aliases)
- Tool names preserved: `read` (`read_file`, `read_files`), `write` (`write_file`, `write_files`), `edit` (`edit_file`, `edit_files`), `find` (`search_text`, `list_dir`), `op`, plus legacy `stat_file`, `mkdir`, `move_file`, `delete_file`.
- Existing short & verbose parameter keys preserved: `p`/`path`, `c`/`content`, `o`/`old`, `n`/`new`, `s`/`start_line`, `e`/`end_line`, `max`/`max_bytes`/`max_results`/`max_entries`, `ln`/`line_numbers`, `q`/`query`, `d`/`max_depth`, `ext`/`extension`, `ci`/`case_insensitive`, `hid`/`include_hidden`, `dry`/`dry_run`, `all`/`replace_all`, `to`/`dst`, `r`/`recursive`, `ops`/`edits`, `files` (including string shorthand `files:["a","b"]`).
- New optional compact parameters:
  - `find`: `m`/`mode` (`"hits"` default | `"f"`/`"files"` | `"c"`/`"count"`), `pf`/`per_file` (max hits per file), `abs` (`bool`, keep absolute paths), `sz` (`bool`, include file sizes in list mode).
  - `read`: `ol`/`outline` (`bool`, heuristic outline with line numbers).
  - `op`: `op:"stats"` (`p` optional) returns compact session token/byte savings summary.
- `"isError": true` on errors (including partial failures in batch `read`/`write`/`edit`); omitted on success to save tokens.
- Zero external crates in `Cargo.toml`.
- 100% safe Rust (no `unsafe` blocks).
