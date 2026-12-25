# fastfs

Zero-dependency, 100% safe Rust stdio MCP server, CLI, and Antigravity plugin for fast, low-token, batched file operations.

- **Zero external crates** (std only, Rust edition 2024)
- **100% safe Rust** (no `unsafe` blocks)
- **562 KB stripped release binary** (`lto = "fat"`, `opt-level = 3`, `panic = "abort"`)
- **Persistent NDJSON stdio MCP server** with JSON-RPC 2.0 batch support, zero-clone borrowed JSON parsing, and direct response streaming

## Install

```bash
./install.sh
```

`install.sh`:
1. Verifies `cargo` is available and builds `target/release/fastfs`.
2. Cleans stale files in `~/.gemini/config/plugins/fastfs/` and copies fresh `plugin.json`, `rules/AGENTS.md`, and `skills/fastfs/SKILL.md`.
3. Writes a safely JSON-escaped `mcp_config.json` pointing to the release binary and verifies all installed files.

Set `SKIP_BUILD=1` to reuse an already-built `target/release/fastfs`.

## MCP Tools

`fastfs mcp` exposes 5 compact tools (legacy names and verbose parameter aliases such as `path`, `content`, `old`, `new`, `start_line`, `end_line`, `query`, `dry_run`, and `recursive` are also accepted):

| Tool | Short Params | Verbose Aliases / Notes |
|------|--------------|-------------------------|
| `read` | `p`, `s?`, `e?`, `max?`, `ln?`, `ol?`, `files?` | `path`, `start_line`, `end_line`, `max_bytes`, `line_numbers`, `outline`. Supports string shorthand `files:["a","b"]`. `ol:true` emits a heuristic outline with line numbers. |
| `write` | `p`, `c`, `files?` | `path`, `content`. Atomic temp-file write, auto `create_dir_all`, preserves existing file permissions & symlinks. |
| `edit` | `p`, `ops:[{o,n,all?}]`, `dry?`, `files?` | `path`, `edits`, `old`, `new`, `replace_all`, `dry_run`. Atomic edits; rejects overlapping matches when `all` is false. |
| `find` | `p`, `q?`, `d?`, `ext?`, `ci?`, `hid?`, `m?`, `pf?`, `max?`, `abs?`, `sz?` | Searches when `q` is set, sorted dir listing otherwise. `m:"f"` files+counts, `m:"c"` summary+counts, default `"hits"` grouped by file with trimmed lines. Relative paths by default (`abs:true` for full paths). |
| `op` | `op`, `p?`, `to?`, `r?` | `op`: `"stat"`, `"mkdir"`, `"mv"`, `"rm"`, or `"stats"` (`p` optional for `stats`, which reports session byte/token savings on demand with 0 B overhead on normal calls). |

## CLI Usage

```text
fastfs mcp                                         Start persistent stdio MCP server
fastfs read <path> [start] [end] [-n] [--ol]       Read file (line range, nums, outline)
fastfs write <path>                                Write stdin atomically to <path>
fastfs edit <path> <old> <new> [--all] [--dry]     Replace text atomically
fastfs grep <path> <query> [-i] [--hid] [--ext=rs] Parallel recursive search
fastfs list <path> [depth] [--hid] [--sz] [--ext=rs] Fast sorted directory listing
fastfs stat <path>                                 Print file metadata
fastfs mkdir <path>                                Create directory recursively
fastfs mv <from> <to>                              Move/rename file or dir
fastfs rm <path> [-r]                              Remove file or dir
fastfs bench                                       Run local microbenchmark
fastfs --version | -V                              Print version
fastfs --help | -h                                 Print help
```

## Token-Efficiency & Measured Sizes

Measured on this repository with `./target/release/fastfs mcp`:

| Payload | Size | Est. Tokens |
|---------|------|-------------|
| `rules/AGENTS.md` (always-on) | 336 B | ~84 |
| `skills/fastfs/SKILL.md` (on-demand) | 1,834 B | ~459 |
| `tools/list` result (`1,438 B` wire line) | 1,404 B | ~351 |
| `find` list `src/` | 32 B | ~8 |
| `find` search `"fn "` `m:"f"` `src/` | 55 B | ~13 |
| `find` search `"let "` `src/` | 4,822 B | ~1,205 |

Session `op:"stats"` across the three `find` calls above: `calls=3 out=4909B est_tok=1228 base=20287B saved=75%`.

## Benchmarks

<p align="center">
  <img src="assets/bench-speed.svg" alt="fastfs Speedup vs Basic Tools" width="860" />
</p>

<p align="center">
  <img src="assets/bench-tokens.svg" alt="fastfs Token and Payload Reduction" width="860" />
</p>

### Head-to-Head Comparison (200 Files, 325.3 KiB)

| Task | Basic Tool | Basic Latency | `fastfs` (Rust MCP) | Speedup |
| :--- | :--- | ---: | ---: | ---: |
| **Process startup + op** | `python3` / `node` | 20.25 ms / 52.69 ms | **2.41 ms** (`fastfs stat`) | **8.4× / 21.9×** |
| **Read 200 files** | 200× `cat` subprocesses | 451.79 ms | **4.26 ms** (`read`) | **106×** |
| **Read 200 files** | `node fs.readFileSync` | 51.30 ms | **4.26 ms** (`read`) | **12×** |
| **Read 200 files** | `python3` (in-process) | 5.95 ms | **4.26 ms** (`read`) | **1.4×** |
| **Write 200 files** | 200× `sh -c 'cat > file'` | 880.67 ms | **13.51 ms** (`write`, atomic) | **65×** |
| **Write 200 files** | `python3` atomic write | 22.06 ms | **13.51 ms** (`write`, atomic) | **1.6×** |
| **Edit 200 files** | 200× `sed -i` | 625.62 ms | **68.17 ms** (`edit`, atomic) | **9.2×** |
| **Search** | `grep -rn` / `rg` (CLI) | 4.34 ms / 8.74 ms | **1.16 ms** (`find` + `q`) | **3.7× / 7.5×** |
| **List directory** | `find` | 2.84 ms | **0.34 ms** (`find`, no `q`) | **8.4×** |
| **Slice L1–20 of 20 MiB** | Full-file read | 22.55 ms | **0.14 ms** (`read` `s`/`e`) | **166×** |
| **Persistent RPC ping** | Subprocess per call | ~2.4–52.7 ms | **0.074 ms** (`74.3 µs`) | **32×–709×** |

### Built-in Microbenchmark

`./target/release/fastfs bench` (200 files, ~1,520 B each, release build):

```text
write_files (atomic, parallel): 200/200 in 13.51 ms
read_files  (parallel):         200/200 in 0.90 ms
edit_files  (atomic, parallel): 200/200 in 68.17 ms
search_text (parallel):         111 hits in 1.04 ms
```

## Verification

```bash
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

Passes 29 unit tests and 7 integration tests (`tests/integration.rs`) covering CLI subcommands, persistent stdio MCP protocol & error recovery, symlinks/permissions, and `install.sh` with spaces in `HOME`.
