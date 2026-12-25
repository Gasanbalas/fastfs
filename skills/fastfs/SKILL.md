---
name: fastfs
description: >-
  Use for fast, low-token, batched file reads, writes, edits, listings, and
  searches via the Rust fastfs MCP server or CLI.
---

# FastFS — Low-Latency, Low-Token File Ops

`fastfs` is a zero-dependency, safe Rust stdio MCP server + CLI with 5 compact
tools (short keys save prompt tokens; verbose aliases like `path`, `content`,
`old`, `new`, `start_line`, `end_line`, `query`, `dry_run`, `recursive` and
legacy tool names are also accepted):

- `read` — `{p,s?,e?,max?,ln?,ol?}` or `{files:[...]}` (parallel, plain-text;
  supports string shorthand `files:["a","b"]`; `ol:true` returns a heuristic
  outline with line numbers; `max` caps bytes, or lines in outline mode).
- `write` — `{p,c}` or `{files:[{p,c},...]}` (parallel atomic write, auto
  mkdir, preserves existing file permissions & symlinks).
- `edit` — `{p,ops:[{o,n,all?}],dry?}` or `{files:[...]}` (parallel atomic
  edits; `dry:true` previews counts without modifying; rejects overlapping
  matches when `all` is false).
- `find` — `{p,q?,d?,ext?,ci?,hid?,m?,pf?,max?,abs?,sz?}` (searches when `q`
  is set, sorted directory listing otherwise; relative paths by default unless
  `abs:true`; `m:"f"` files+counts, `m:"c"` summary+per-file counts, default
  `"hits"` grouped by file with trimmed lines; `pf` caps hits per file; `hid`
  includes dotfiles; `sz` shows byte sizes in list mode).
- `op` — `{op:"stat"|"mkdir"|"mv"|"rm"|"stats",p?,to?,r?}` (`p` optional for
  `stats`, which reports session `calls`, `out`, `est_tok`, `base`, and
  `saved%` on demand with 0 B overhead on normal calls).

CLI: `fastfs mcp|read|write|edit|grep|list|stat|mkdir|mv|rm|bench|--version|--help`.
Flags: `read [-n] [--ol]`, `edit [--all] [--dry]`, `grep [-i] [--hid] [--ext=EXT]`,
`list [depth] [--hid] [--sz] [--ext=EXT]`, `rm [-r]`.
