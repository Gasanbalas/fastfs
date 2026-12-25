//! Ultra-compact persistent stdio MCP (JSON-RPC 2.0) server for fastfs.
//!
//! Token-optimized design:
//! - Only 5 concise tools in `tools/list` (static `TOOLS_LIST_JSON`, ~330 tokens vs ~1,535).
//! - Short parameter keys advertised (`p`, `c`, `o`, `n`, `s`, `e`, `q`, `d`, `r`, `m`, `pf`, `ol`, `hid`, `abs`, `sz`)
//!   while also accepting verbose aliases (`path`, `content`, `old`, `new`, etc.).
//! - Plain-text compact tool results with relative paths and file-grouped search hits.
//! - Zero-clone borrowed `Json<'a>` arguments and direct response streaming into a reusable buffer.

use crate::fs_ops::{self, EditOp, EditRequest, ReadRequest, SearchOptions, WriteRequest};
use crate::json::{push_u64, push_usize, write_escaped_str, Json};
use std::collections::BTreeMap;
use std::fmt::Write as FmtWrite;
use std::io::{self, BufRead, BufReader, Write};

const PROTOCOL_VERSION: &str = "2024-11-05";
const SUPPORTED_PROTOCOLS: &[&str] = &["2024-11-05"];
const MAX_IDLE_CAP: usize = 64 * 1024;

const TOOLS_LIST_JSON: &str = concat!(
    r#"{"tools":["#,
    r#"{"name":"read","description":"Read 1 or N files in parallel. s/e=lines, ln=nums, ol=outline, files:['a','b'].","inputSchema":{"type":"object","properties":{"p":{"type":"string"},"s":{"type":"integer"},"e":{"type":"integer"},"max":{"type":"integer"},"ln":{"type":"boolean"},"ol":{"type":"boolean"},"files":{"type":"array"}}}},"#,
    r#"{"name":"write","description":"Atomic write 1 or N files (auto mkdir). c=content.","inputSchema":{"type":"object","properties":{"p":{"type":"string"},"c":{"type":"string"},"files":{"type":"array"}}}},"#,
    r#"{"name":"edit","description":"Atomic edit 1 or N files. ops:[{o,n,all?}].","inputSchema":{"type":"object","properties":{"p":{"type":"string"},"ops":{"type":"array"},"dry":{"type":"boolean"},"files":{"type":"array"}}}},"#,
    r#"{"name":"find","description":"Search (q) or list dir. m:hits|f|c, pf=per-file, hid, abs, sz.","inputSchema":{"type":"object","properties":{"p":{"type":"string"},"q":{"type":"string"},"d":{"type":"integer"},"ext":{"type":"string"},"ci":{"type":"boolean"},"max":{"type":"integer"},"m":{"type":"string"},"pf":{"type":"integer"},"hid":{"type":"boolean"},"abs":{"type":"boolean"},"sz":{"type":"boolean"}},"required":["p"]}},"#,
    r#"{"name":"op","description":"stat|mkdir|mv|rm|stats. to=dst, r=recursive.","inputSchema":{"type":"object","properties":{"op":{"type":"string"},"p":{"type":"string"},"to":{"type":"string"},"r":{"type":"boolean"}},"required":["op"]}}"#,
    r#"]}"#,
);

const INIT_PREFIX: &str = r#"{"protocolVersion":""#;
const INIT_SUFFIX: &str = concat!(
    r#"","capabilities":{"tools":{}},"serverInfo":{"name":"fastfs","version":""#,
    env!("CARGO_PKG_VERSION"),
    r#""}}"#,
);

#[derive(Default, Debug, Clone)]
pub struct SessionStats {
    pub calls: u64,
    pub out_bytes: u64,
    pub base_bytes: u64,
}

impl SessionStats {
    #[inline]
    fn record(&mut self, out_len: usize, saved_extra: usize) {
        self.calls += 1;
        self.out_bytes += out_len as u64;
        self.base_bytes += (out_len + saved_extra) as u64;
    }

    fn format_summary(&self) -> String {
        let est_tok = self.out_bytes.div_ceil(4);
        let saved_pct = if self.base_bytes > 0 && self.base_bytes > self.out_bytes {
            ((self.base_bytes - self.out_bytes) * 100) / self.base_bytes
        } else {
            0
        };
        let mut s = String::with_capacity(96);
        s.push_str("calls=");
        push_u64(self.calls, &mut s);
        s.push_str(" out=");
        push_u64(self.out_bytes, &mut s);
        s.push_str("B est_tok=");
        push_u64(est_tok, &mut s);
        s.push_str(" base=");
        push_u64(self.base_bytes, &mut s);
        s.push_str("B saved=");
        push_u64(saved_pct, &mut s);
        s.push('%');
        s
    }
}

pub fn run_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::with_capacity(64 * 1024, stdin.lock());
    let mut writer = stdout.lock();
    let mut raw_line = Vec::with_capacity(4096);
    let mut out_buf = String::with_capacity(8192);
    let mut stats = SessionStats::default();

    loop {
        if raw_line.capacity() > MAX_IDLE_CAP {
            raw_line.shrink_to(4096);
        }
        raw_line.clear();
        let n = reader.read_until(b'\n', &mut raw_line)?;
        if n == 0 {
            break;
        }

        out_buf.clear();
        match std::str::from_utf8(&raw_line) {
            Ok(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                process_line(trimmed, &mut out_buf, &mut stats);
            }
            Err(e) => {
                write_rpc_error(&Json::Null, -32700, &format!("invalid UTF-8: {e}"), &mut out_buf);
            }
        }

        if !out_buf.is_empty() {
            out_buf.push('\n');
            if let Err(err) = writer.write_all(out_buf.as_bytes()) {
                if err.kind() == io::ErrorKind::BrokenPipe {
                    return Ok(());
                }
                return Err(err);
            }
        }
        if out_buf.capacity() > MAX_IDLE_CAP {
            out_buf.shrink_to(8192);
        }
    }

    Ok(())
}

/// Process a single NDJSON line and write the JSON-RPC response (if any) into `out_buf`.
/// Leaves `out_buf` empty for notifications.
pub fn process_line(trimmed: &str, out_buf: &mut String, stats: &mut SessionStats) {
    let req = match Json::parse(trimmed) {
        Ok(v) => v,
        Err(e) => {
            write_rpc_error(&Json::Null, -32700, &e.to_string(), out_buf);
            return;
        }
    };

    match &req {
        Json::Arr(items) => {
            if items.is_empty() {
                write_rpc_error(&Json::Null, -32600, "invalid request: empty batch", out_buf);
                return;
            }
            out_buf.push('[');
            let mut emitted = 0usize;
            for item in items {
                let before = out_buf.len();
                if emitted > 0 {
                    out_buf.push(',');
                }
                let item_start = out_buf.len();
                process_single_req(item, out_buf, stats);
                if out_buf.len() == item_start {
                    // Notification produced no output: undo comma if written.
                    out_buf.truncate(before);
                } else {
                    emitted += 1;
                }
            }
            if emitted == 0 {
                out_buf.clear();
            } else {
                out_buf.push(']');
            }
        }
        Json::Obj(_) => {
            process_single_req(&req, out_buf, stats);
        }
        _ => {
            write_rpc_error(&Json::Null, -32600, "invalid request: expected object or array", out_buf);
        }
    }
}

fn process_single_req(req: &Json<'_>, out_buf: &mut String, stats: &mut SessionStats) {
    if !matches!(req, Json::Obj(_)) {
        write_rpc_error(&Json::Null, -32600, "invalid request: expected object", out_buf);
        return;
    }

    let id_opt = req.get("id");
    if req.get_str("jsonrpc") != Some("2.0") {
        let err_id = id_opt.unwrap_or(&Json::Null);
        write_rpc_error(err_id, -32600, "invalid request: jsonrpc must be \"2.0\"", out_buf);
        return;
    }

    let Some(method) = req.get_str("method") else {
        let err_id = id_opt.unwrap_or(&Json::Null);
        write_rpc_error(err_id, -32600, "invalid request: missing method", out_buf);
        return;
    };

    let Some(id) = id_opt else {
        // Notification: no response.
        return;
    };

    let params = req.get("params");

    match method {
        "initialize" => {
            let requested = params.and_then(|p| p.get_str("protocolVersion"));
            let negotiated = match requested {
                Some(v) if SUPPORTED_PROTOCOLS.contains(&v) => v,
                _ => PROTOCOL_VERSION,
            };
            out_buf.push_str(r#"{"jsonrpc":"2.0","id":"#);
            id.write_to(out_buf);
            out_buf.push_str(r#","result":"#);
            out_buf.push_str(INIT_PREFIX);
            out_buf.push_str(negotiated);
            out_buf.push_str(INIT_SUFFIX);
            out_buf.push('}');
        }
        "ping" => write_rpc_ok_raw(id, "{}", out_buf),
        "tools/list" => write_rpc_ok_raw(id, TOOLS_LIST_JSON, out_buf),
        "tools/call" => handle_tool_call(id, params, out_buf, stats),
        _ => write_rpc_error(id, -32601, &format!("method not found: {method}"), out_buf),
    }
}

#[inline]
fn write_rpc_ok_raw(id: &Json<'_>, raw_result_json: &str, out_buf: &mut String) {
    out_buf.push_str(r#"{"jsonrpc":"2.0","id":"#);
    id.write_to(out_buf);
    out_buf.push_str(r#","result":"#);
    out_buf.push_str(raw_result_json);
    out_buf.push('}');
}

#[inline]
fn write_rpc_ok_text(id: &Json<'_>, text: &str, is_error: bool, out_buf: &mut String) {
    out_buf.push_str(r#"{"jsonrpc":"2.0","id":"#);
    id.write_to(out_buf);
    out_buf.push_str(r#","result":{"content":[{"type":"text","text":"#);
    write_escaped_str(text, out_buf);
    if is_error {
        out_buf.push_str(r#"}],"isError":true}}"#);
    } else {
        out_buf.push_str(r#"}]}}"#);
    }
}

fn write_rpc_error(id: &Json<'_>, code: i64, message: &str, out_buf: &mut String) {
    out_buf.push_str(r#"{"jsonrpc":"2.0","id":"#);
    id.write_to(out_buf);
    out_buf.push_str(r#","error":{"code":"#);
    crate::json::push_i64(code, out_buf);
    out_buf.push_str(r#","message":"#);
    write_escaped_str(message, out_buf);
    out_buf.push_str("}}");
}

// Helper accessors accepting both compact and verbose keys.
#[inline]
fn str_any<'a>(obj: &'a Json<'a>, k1: &str, k2: &str) -> Option<&'a str> {
    obj.get_str(k1).or_else(|| obj.get_str(k2))
}

#[inline]
fn usize_any(obj: &Json<'_>, k1: &str, k2: &str) -> Option<usize> {
    obj.get_usize(k1).or_else(|| obj.get_usize(k2))
}

#[inline]
fn bool_any(obj: &Json<'_>, k1: &str, k2: &str) -> Option<bool> {
    obj.get_bool(k1).or_else(|| obj.get_bool(k2))
}

fn parse_read_req(item: &Json<'_>) -> Result<ReadRequest, String> {
    if let Some(s) = item.as_str() {
        return Ok(ReadRequest {
            path: s.to_owned(),
            start_line: None,
            end_line: None,
            max_bytes: None,
            line_numbers: false,
        });
    }
    if !matches!(item, Json::Obj(_)) {
        return Err("read item must be a path string or object".to_owned());
    }
    let path = str_any(item, "p", "path")
        .ok_or("missing path (p)")?
        .to_owned();
    Ok(ReadRequest {
        path,
        start_line: usize_any(item, "s", "start_line"),
        end_line: usize_any(item, "e", "end_line"),
        max_bytes: usize_any(item, "max", "max_bytes"),
        line_numbers: bool_any(item, "ln", "line_numbers").unwrap_or(false),
    })
}

fn parse_write_req(item: &Json<'_>) -> Result<WriteRequest, String> {
    if !matches!(item, Json::Obj(_)) {
        return Err("write item must be an object".to_owned());
    }
    let path = str_any(item, "p", "path")
        .ok_or("missing path (p)")?
        .to_owned();
    let content = str_any(item, "c", "content")
        .ok_or("missing content (c)")?
        .to_owned();
    Ok(WriteRequest {
        path,
        content,
        create_dirs: item.get_bool("create_dirs").unwrap_or(true),
        atomic: item.get_bool("atomic").unwrap_or(true),
        fsync: item.get_bool("fsync").unwrap_or(false),
    })
}

fn parse_edit_req(item: &Json<'_>) -> Result<EditRequest, String> {
    if !matches!(item, Json::Obj(_)) {
        return Err("edit item must be an object".to_owned());
    }
    let path = str_any(item, "p", "path")
        .ok_or("missing path (p)")?
        .to_owned();
    let ops_arr = item
        .get_arr("ops")
        .or_else(|| item.get_arr("edits"))
        .ok_or("missing ops")?;
    let mut edits = Vec::with_capacity(ops_arr.len());
    for op in ops_arr {
        if !matches!(op, Json::Obj(_)) {
            return Err("edit op must be an object".to_owned());
        }
        let old = str_any(op, "o", "old")
            .ok_or("op missing old (o)")?
            .to_owned();
        let new = str_any(op, "n", "new")
            .ok_or("op missing new (n)")?
            .to_owned();
        edits.push(EditOp {
            old,
            new,
            replace_all: bool_any(op, "all", "replace_all").unwrap_or(false),
        });
    }
    Ok(EditRequest {
        path,
        edits,
        dry_run: bool_any(item, "dry", "dry_run").unwrap_or(false),
    })
}

fn rel_path<'a>(path: &'a str, root: &str, abs: bool) -> &'a str {
    if abs || path == root {
        return path;
    }
    let trimmed_root = root.trim_end_matches('/');
    if trimmed_root.is_empty() || trimmed_root == "." {
        return path.strip_prefix("./").unwrap_or(path);
    }
    if let Some(rest) = path.strip_prefix(trimmed_root)
        && let Some(stripped) = rest.strip_prefix('/')
        && !stripped.is_empty()
    {
        return stripped;
    }
    path
}

fn fmt_read(r: &fs_ops::ReadResult, multi: bool, out: &mut String) {
    let is_past_eof = r.start_line == 0 && r.end_line == 0 && r.total_lines > 0;
    let is_full = !r.truncated
        && !is_past_eof
        && ((r.total_lines == 0 && r.end_line == 0)
            || (r.total_lines > 0 && r.start_line == 1 && r.end_line == r.total_lines));
    if multi || !is_full {
        out.push_str("--- ");
        out.push_str(&r.path);
        if !is_full {
            out.push_str(" (");
            if is_past_eof {
                out.push_str("past EOF, ");
                push_usize(r.total_lines, out);
                out.push('L');
            } else {
                push_usize(r.start_line, out);
                out.push('-');
                push_usize(r.end_line, out);
                if r.total_lines > 0 {
                    out.push('/');
                    push_usize(r.total_lines, out);
                } else if r.truncated {
                    out.push('+');
                }
            }
            if r.truncated {
                out.push_str(" TRUNC");
            }
            out.push(')');
        }
        out.push_str(" ---\n");
    }
    out.push_str(&r.content);
}

fn handle_tool_call(
    id: &Json<'_>,
    params: Option<&Json<'_>>,
    out_buf: &mut String,
    stats: &mut SessionStats,
) {
    let Some(p) = params else {
        write_rpc_error(id, -32602, "missing params", out_buf);
        return;
    };
    if !matches!(p, Json::Obj(_)) {
        write_rpc_error(id, -32602, "invalid params: expected object", out_buf);
        return;
    }
    let name = p.get_str("name").unwrap_or("");
    let empty_obj = Json::Obj(Vec::new());
    let args = match p.get("arguments") {
        Some(a @ Json::Obj(_)) => a,
        None | Some(Json::Null) => &empty_obj,
        Some(_) => {
            write_rpc_error(id, -32602, "invalid params: arguments must be object", out_buf);
            return;
        }
    };

    let mut saved_extra: usize = 0;

    let res: Result<String, String> = match name {
        "read" | "read_file" | "read_files" => (|| {
            let outline = bool_any(args, "ol", "outline").unwrap_or(false)
                || matches!(str_any(args, "m", "mode"), Some("outline" | "ol"));
            let reqs: Vec<ReadRequest> = if let Some(arr) = args.get_arr("files") {
                if arr.is_empty() {
                    return Err("empty files array".to_owned());
                }
                arr.iter().map(parse_read_req).collect::<Result<_, _>>()?
            } else {
                vec![parse_read_req(args)?]
            };
            let multi = reqs.len() > 1;
            let results: Vec<Result<fs_ops::ReadResult, String>> = if outline {
                let max_l = usize_any(args, "max", "max_lines").unwrap_or(200);
                reqs.iter()
                    .map(|r| fs_ops::read_outline(&r.path, max_l))
                    .collect()
            } else {
                fs_ops::read_files(&reqs)
            };
            let mut out = String::with_capacity(reqs.len() * 1024);
            let mut any_err = false;
            for (i, r) in results.into_iter().enumerate() {
                if i > 0 && !out.ends_with('\n') {
                    out.push('\n');
                }
                match r {
                    Ok(v) => fmt_read(&v, multi, &mut out),
                    Err(e) => {
                        any_err = true;
                        let _ = write!(out, "ERR: {e}");
                    }
                }
            }
            if any_err { Err(out) } else { Ok(out) }
        })(),
        "write" | "write_file" | "write_files" => (|| {
            let reqs: Vec<WriteRequest> = if let Some(arr) = args.get_arr("files") {
                if arr.is_empty() {
                    return Err("empty files array".to_owned());
                }
                arr.iter().map(parse_write_req).collect::<Result<_, _>>()?
            } else {
                vec![parse_write_req(args)?]
            };
            let results = fs_ops::write_files(&reqs);
            let mut out = String::with_capacity(reqs.len() * 48);
            let mut any_err = false;
            for (i, r) in results.into_iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                match r {
                    Ok(v) => {
                        out.push_str("ok ");
                        out.push_str(&v.path);
                        out.push(' ');
                        push_usize(v.bytes, &mut out);
                        out.push_str("B ");
                        push_usize(v.lines, &mut out);
                        out.push('L');
                    }
                    Err(e) => {
                        any_err = true;
                        let _ = write!(out, "ERR: {e}");
                    }
                }
            }
            if any_err { Err(out) } else { Ok(out) }
        })(),
        "edit" | "edit_file" | "edit_files" => (|| {
            let reqs: Vec<EditRequest> = if let Some(arr) = args.get_arr("files") {
                if arr.is_empty() {
                    return Err("empty files array".to_owned());
                }
                arr.iter().map(parse_edit_req).collect::<Result<_, _>>()?
            } else {
                vec![parse_edit_req(args)?]
            };
            let results = fs_ops::edit_files(&reqs);
            let mut out = String::with_capacity(reqs.len() * 48);
            let mut any_err = false;
            for (i, r) in results.into_iter().enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                match r {
                    Ok(v) => {
                        out.push_str(if v.dry_run { "dry " } else { "ok " });
                        out.push_str(&v.path);
                        out.push(' ');
                        push_usize(v.replacements, &mut out);
                        out.push_str("r ");
                        push_usize(v.bytes, &mut out);
                        out.push('B');
                    }
                    Err(e) => {
                        any_err = true;
                        let _ = write!(out, "ERR: {e}");
                    }
                }
            }
            if any_err { Err(out) } else { Ok(out) }
        })(),
        "find" | "search_text" | "list_dir" => (|| {
            let path = str_any(args, "p", "path").ok_or("missing path (p)")?;
            let ext = args.get_str("ext").or_else(|| args.get_str("extension"));
            let include_hidden = bool_any(args, "hid", "include_hidden").unwrap_or(false);
            let abs = args.get_bool("abs").unwrap_or(false);

            if let Some(query) = str_any(args, "q", "query") {
                let ci = bool_any(args, "ci", "case_insensitive").unwrap_or(false);
                let max_results = usize_any(args, "max", "max_results").unwrap_or(100);
                let max_depth = usize_any(args, "d", "max_depth").unwrap_or(16);
                let per_file = usize_any(args, "pf", "per_file").unwrap_or(0);
                let mode = str_any(args, "m", "mode").unwrap_or("hits");

                let sr = fs_ops::search_text_opts(
                    path,
                    query,
                    SearchOptions {
                        case_insensitive: ci,
                        max_results,
                        max_depth,
                        extension: ext,
                        include_hidden,
                        per_file,
                    },
                )?;
                if sr.hits.is_empty() {
                    return Ok("0 hits".to_owned());
                }

                // Estimate raw full-path bytes saved for op:"stats".
                let raw_est: usize = sr
                    .hits
                    .iter()
                    .map(|h| h.path.len() + h.text.len() + 6)
                    .sum();

                let out = match mode {
                    "f" | "files" => {
                        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                        for h in &sr.hits {
                            *counts.entry(rel_path(&h.path, path, abs)).or_insert(0) += 1;
                        }
                        let mut out = String::with_capacity(counts.len() * 32);
                        for (i, (fp, c)) in counts.iter().enumerate() {
                            if i > 0 {
                                out.push('\n');
                            }
                            out.push_str(fp);
                            out.push(' ');
                            push_usize(*c, &mut out);
                        }
                        if sr.truncated {
                            out.push_str("\n... (truncated at ");
                            push_usize(max_results, &mut out);
                            out.push(')');
                        }
                        out
                    }
                    "c" | "count" => {
                        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
                        for h in &sr.hits {
                            *counts.entry(rel_path(&h.path, path, abs)).or_insert(0) += 1;
                        }
                        let mut out = String::with_capacity(counts.len() * 24 + 24);
                        push_usize(sr.hits.len(), &mut out);
                        out.push_str(" hits in ");
                        push_usize(counts.len(), &mut out);
                        out.push_str(" files");
                        for (fp, c) in &counts {
                            out.push('\n');
                            out.push_str(fp);
                            out.push(' ');
                            push_usize(*c, &mut out);
                        }
                        if sr.truncated {
                            out.push_str("\n... (truncated at ");
                            push_usize(max_results, &mut out);
                            out.push(')');
                        }
                        out
                    }
                    _ => {
                        let mut out = String::with_capacity(sr.hits.len() * 64);
                        let mut cur_file: Option<&str> = None;
                        for (i, h) in sr.hits.iter().enumerate() {
                            let rp = rel_path(&h.path, path, abs);
                            if cur_file != Some(rp) {
                                if i > 0 {
                                    out.push('\n');
                                }
                                out.push_str(rp);
                                out.push('\n');
                                cur_file = Some(rp);
                            } else {
                                out.push('\n');
                            }
                            push_usize(h.line, &mut out);
                            out.push_str(": ");
                            out.push_str(h.text.trim());
                        }
                        if sr.truncated {
                            out.push_str("\n... (truncated at ");
                            push_usize(max_results, &mut out);
                            out.push(')');
                        }
                        out
                    }
                };
                saved_extra = raw_est.saturating_sub(out.len());
                Ok(out)
            } else {
                let max_depth = usize_any(args, "d", "max_depth").unwrap_or(3);
                let max_entries = usize_any(args, "max", "max_entries").unwrap_or(500);
                let include_sizes = args.get_bool("sz").unwrap_or(false);
                let lr = fs_ops::list_dir_opts(
                    path,
                    max_depth,
                    include_hidden,
                    max_entries,
                    ext,
                    include_sizes,
                )?;
                if lr.entries.is_empty() {
                    return Ok("(empty)".to_owned());
                }
                let raw_est: usize = lr
                    .entries
                    .iter()
                    .map(|e| e.path.len() + if e.is_dir { 2 } else { 8 })
                    .sum();
                let mut out = String::with_capacity(lr.entries.len() * 32);
                for (i, e) in lr.entries.iter().enumerate() {
                    if i > 0 {
                        out.push('\n');
                    }
                    let rp = rel_path(&e.path, path, abs);
                    out.push_str(rp);
                    if e.is_dir {
                        out.push('/');
                    } else if include_sizes {
                        out.push(' ');
                        push_u64(e.size, &mut out);
                        out.push('B');
                    }
                }
                if lr.truncated {
                    out.push_str("\n... (truncated at ");
                    push_usize(max_entries, &mut out);
                    out.push(')');
                }
                saved_extra = raw_est.saturating_sub(out.len());
                Ok(out)
            }
        })(),
        "op" => (|| {
            let kind = args.get_str("op").ok_or("missing op")?;
            if kind == "stats" {
                return Ok(stats.format_summary());
            }
            let path = str_any(args, "p", "path").ok_or("missing path (p)")?;
            match kind {
                "stat" => {
                    let s = fs_ops::stat_file(path)?;
                    if !s.exists {
                        Ok("missing".to_owned())
                    } else {
                        let t = if s.is_symlink {
                            "l"
                        } else if s.is_dir {
                            "d"
                        } else {
                            "f"
                        };
                        Ok(format!("{t} {}B m={}", s.size, s.modified_epoch_secs))
                    }
                }
                "mkdir" => fs_ops::mkdir(path).map(|_| format!("ok mkdir {path}")),
                "mv" | "move" => {
                    let to = str_any(args, "to", "dst").ok_or("missing to")?;
                    fs_ops::move_file(path, to).map(|_| format!("ok mv {path} -> {to}"))
                }
                "rm" | "del" | "delete" => {
                    let rec = bool_any(args, "r", "recursive").unwrap_or(false);
                    fs_ops::delete_file(path, rec).map(|_| format!("ok rm {path}"))
                }
                other => Err(format!("unknown op: {other}")),
            }
        })(),
        "stat_file" => str_any(args, "p", "path")
            .ok_or_else(|| "missing path".to_owned())
            .and_then(fs_ops::stat_file)
            .map(|s| {
                if !s.exists {
                    "missing".to_owned()
                } else {
                    let t = if s.is_symlink {
                        "l"
                    } else if s.is_dir {
                        "d"
                    } else {
                        "f"
                    };
                    format!("{t} {}B m={}", s.size, s.modified_epoch_secs)
                }
            }),
        "mkdir" => str_any(args, "p", "path")
            .ok_or_else(|| "missing path".to_owned())
            .and_then(fs_ops::mkdir)
            .map(|_| "ok".to_owned()),
        "move_file" => (|| {
            let from = str_any(args, "from", "p").ok_or("missing from")?;
            let to = str_any(args, "to", "dst").ok_or("missing to")?;
            fs_ops::move_file(from, to).map(|_| "ok".to_owned())
        })(),
        "delete_file" => (|| {
            let path = str_any(args, "p", "path").ok_or("missing path")?;
            let rec = bool_any(args, "r", "recursive").unwrap_or(false);
            fs_ops::delete_file(path, rec).map(|_| "ok".to_owned())
        })(),
        _ => {
            write_rpc_error(id, -32602, &format!("unknown tool: {name}"), out_buf);
            return;
        }
    };

    match res {
        Ok(text) => {
            stats.record(text.len(), saved_extra);
            write_rpc_ok_text(id, &text, false, out_buf);
        }
        Err(msg) => {
            stats.record(msg.len(), 0);
            write_rpc_ok_text(id, &msg, true, out_buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fastfs_mcp_test_{}_{}_{}",
            name,
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn call(line: &str, stats: &mut SessionStats) -> String {
        let mut out = String::new();
        process_line(line, &mut out, stats);
        out
    }

    #[test]
    fn initialize_negotiation_and_ping_and_tools_list() {
        let mut st = SessionStats::default();
        let r = call(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#,
            &mut st,
        );
        let v = Json::parse(&r).unwrap();
        assert_eq!(
            v.get("result").unwrap().get_str("protocolVersion"),
            Some("2024-11-05")
        );

        let r = call(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#, &mut st);
        assert_eq!(r, r#"{"jsonrpc":"2.0","id":2,"result":{}}"#);

        let r = call(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#, &mut st);
        let v = Json::parse(&r).unwrap();
        let tools = v.get("result").unwrap().get_arr("tools").unwrap();
        assert_eq!(tools.len(), 5);
    }

    #[test]
    fn notifications_null_id_and_batch_arrays() {
        let mut st = SessionStats::default();
        assert_eq!(
            call(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &mut st),
            ""
        );

        let r = call(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#, &mut st);
        let v = Json::parse(&r).unwrap();
        assert_eq!(v.get("id"), Some(&Json::Null));

        let r = call(
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notify"},{"jsonrpc":"2.0","id":2,"method":"ping"}]"#,
            &mut st,
        );
        let v = Json::parse(&r).unwrap();
        assert!(matches!(v, Json::Arr(ref a) if a.len() == 2));

        let r = call("[]", &mut st);
        let v = Json::parse(&r).unwrap();
        assert_eq!(v.get("error").unwrap().get_i64("code"), Some(-32600));
    }

    #[test]
    fn error_codes_strict_validation() {
        let mut st = SessionStats::default();

        // Parse error
        let r = call("{bad json", &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("error").unwrap().get_i64("code"),
            Some(-32700)
        );

        // Scalar / missing jsonrpc -> -32600
        let r = call("42", &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("error").unwrap().get_i64("code"),
            Some(-32600)
        );
        let r = call(r#"{"id":1,"method":"ping"}"#, &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("error").unwrap().get_i64("code"),
            Some(-32600)
        );

        // Method not found -> -32601
        let r = call(r#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#, &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("error").unwrap().get_i64("code"),
            Some(-32601)
        );

        // Bad params / unknown tool -> -32602
        let r = call(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":"bad"}"#,
            &mut st,
        );
        assert_eq!(
            Json::parse(&r).unwrap().get("error").unwrap().get_i64("code"),
            Some(-32602)
        );
        let r = call(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"no_such_tool"}}"#,
            &mut st,
        );
        assert_eq!(
            Json::parse(&r).unwrap().get("error").unwrap().get_i64("code"),
            Some(-32602)
        );
    }

    #[test]
    fn read_write_edit_batch_partial_error_and_empty_files() {
        let dir = temp_dir("rw_batch");
        let a = dir.join("a.rs").to_string_lossy().into_owned();
        let b = dir.join("b.rs").to_string_lossy().into_owned();
        let missing = dir.join("missing.rs").to_string_lossy().into_owned();
        let mut st = SessionStats::default();

        // Empty files array errors
        let r = call(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read","arguments":{"files":[]}}}"#,
            &mut st,
        );
        assert_eq!(
            Json::parse(&r).unwrap().get("result").unwrap().get_bool("isError"),
            Some(true)
        );

        // Batch write
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"write","arguments":{{"files":[{{"p":"{a}","c":"pub fn alpha() {{}}\nlet x = 1;\n"}},{{"p":"{b}","c":"pub fn beta() {{}}\n"}}]}}}}}}"#
        );
        let r = call(&req, &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("result").unwrap().get_bool("isError"),
            None
        );

        // String shorthand batch read
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"read","arguments":{{"files":["{a}","{b}"]}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        assert_eq!(v.get("result").unwrap().get_bool("isError"), None);
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert!(text.contains("--- "));
        assert!(text.contains("pub fn alpha()"));
        assert!(text.contains("pub fn beta()"));

        // Partial failure MUST set isError: true
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"read","arguments":{{"files":["{missing}","{a}"]}}}}}}"#
        );
        let r = call(&req, &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("result").unwrap().get_bool("isError"),
            Some(true)
        );

        // Outline mode
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"read","arguments":{{"p":"{a}","ol":true}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert!(text.contains("1: pub fn alpha()"));
        assert!(!text.contains("let x = 1"));

        // Edit using verbose alias keys
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"edit","arguments":{{"path":"{a}","edits":[{{"old":"alpha","new":"ALPHA"}}]}}}}}}"#
        );
        let r = call(&req, &mut st);
        assert_eq!(
            Json::parse(&r).unwrap().get("result").unwrap().get_bool("isError"),
            None
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_modes_relative_paths_empty_dir_and_stats() {
        let dir = temp_dir("find_modes");
        let empty = dir.join("empty");
        fs::create_dir_all(&empty).unwrap();
        let root = dir.to_string_lossy().into_owned();
        let empty_s = empty.to_string_lossy().into_owned();
        fs::write(dir.join("one.rs"), "  fn first() {}\n  fn second() {}\n").unwrap();
        fs::write(dir.join("two.rs"), "fn third() {}\n").unwrap();

        let mut st = SessionStats::default();

        // Empty dir search must succeed cleanly (no chunks(0) panic)
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{empty_s}","q":"fn"}}}}}}"#
        );
        let r = call(&req, &mut st);
        assert!(r.contains("0 hits"));

        // Grouped relative trimmed search
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root}","q":"fn "}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert!(!text.contains(&root));
        assert!(text.contains("one.rs\n1: fn first()"));

        // Files-only mode
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root}","q":"fn ","m":"f"}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert!(text.contains("one.rs 2"));
        assert!(text.contains("two.rs 1"));

        // Count mode
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root}","q":"fn ","m":"c"}}}}}}"#
        );
        let r = call(&req, &mut st);
        assert!(r.contains("3 hits in 2 files"));

        // List relative sorted
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root}"}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert_eq!(text, "empty/\none.rs\ntwo.rs");

        // op stats (no p required)
        let r = call(
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"op","arguments":{"op":"stats"}}}"#,
            &mut st,
        );
        assert!(r.contains("calls=5"));
        assert!(r.contains("saved="));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_missing_method_past_eof_and_bounded_headers() {
        let mut st = SessionStats::default();

        // JSON-RPC object with neither id nor method must return -32600 with id: null
        let r = call(r#"{"jsonrpc":"2.0"}"#, &mut st);
        let v = Json::parse(&r).unwrap();
        assert_eq!(v.get("id").unwrap(), &Json::Null);
        assert_eq!(
            v.get("error").unwrap().get_i64("code"),
            Some(-32600)
        );

        // Notification (has method, no id) still produces no response
        let r = call(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#, &mut st);
        assert!(r.is_empty());

        let dir = temp_dir("mcp_reg");
        let f = dir.join("short.txt");
        fs::write(&f, "one\ntwo\nthree\nfour\n").unwrap();
        let fs_path = f.to_string_lossy().into_owned();

        // start_line > total_lines must not emit an inverted range like (100-4/4)
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"read","arguments":{{"p":"{fs_path}","s":100}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert!(text.contains("(past EOF, 4L)"), "unexpected header: {text}");
        assert!(!text.contains("100-"));

        // Bounded read stopping before EOF emits (1-2+ TRUNC) instead of draining to count total_lines
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"read","arguments":{{"p":"{fs_path}","s":1,"e":2}}}}}}"#
        );
        let r = call(&req, &mut st);
        let v = Json::parse(&r).unwrap();
        let text = v.get("result").unwrap().get_arr("content").unwrap()[0]
            .get_str("text")
            .unwrap();
        assert!(text.contains("(1-2+ TRUNC)"), "unexpected header: {text}");
        assert!(text.contains("one\ntwo"));
        assert!(!text.contains("three"));

        let _ = fs::remove_dir_all(&dir);
    }
}
