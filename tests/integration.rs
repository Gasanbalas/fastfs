use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};

const BIN: &str = env!("CARGO_BIN_EXE_fastfs");
static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fastfs_it_{}_{}_{}",
            prefix,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str], stdin_data: Option<&[u8]>) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn fastfs");
    if let Some(data) = stdin_data {
        let mut sin = child.stdin.take().expect("stdin");
        sin.write_all(data).expect("write stdin");
    }
    child.wait_with_output().expect("wait fastfs")
}

fn run_mcp_raw(input: &[u8]) -> (Output, Vec<String>) {
    let mut child = Command::new(BIN)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fastfs mcp");
    {
        let mut sin = child.stdin.take().expect("stdin");
        sin.write_all(input).expect("write mcp stdin");
    }
    let output = child.wait_with_output().expect("wait fastfs mcp");
    let stdout = String::from_utf8(output.stdout.clone()).expect("utf8 stdout");
    let lines: Vec<String> = stdout.lines().map(str::to_owned).collect();
    (output, lines)
}

fn run_mcp_lines(requests: &[&str]) -> Vec<String> {
    let mut buf = Vec::new();
    for req in requests {
        buf.extend_from_slice(req.as_bytes());
        buf.push(b'\n');
    }
    let (out, lines) = run_mcp_raw(&buf);
    assert!(
        out.status.success(),
        "mcp exited with {:?}: stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    lines
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

#[test]
fn cli_help_and_version() {
    let help = run_cli(&["--help"], None);
    assert!(help.status.success());
    let help_out = String::from_utf8_lossy(&help.stdout);
    assert!(help_out.contains("USAGE:"));
    assert!(help_out.contains("mkdir"));
    assert!(help_out.contains("mv"));
    assert!(help_out.contains("rm"));
    assert!(help_out.contains("--version"));

    for flag in ["--version", "-V"] {
        let ver = run_cli(&[flag], None);
        assert!(ver.status.success(), "{flag} failed");
        let ver_out = String::from_utf8_lossy(&ver.stdout);
        assert!(
            ver_out.starts_with("fastfs "),
            "unexpected version output: {ver_out}"
        );
    }
}

#[test]
fn cli_read_flag_without_path_errors_cleanly() {
    let out = run_cli(&["read", "-n"], None);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("usage:"), "unexpected stderr: {stderr}");
    assert!(!stderr.contains("panic"), "unexpected panic: {stderr}");
}

#[test]
fn cli_crud_search_list_and_edge_cases() {
    let tmp = TempDir::new("cli_crud");
    let sub = tmp.path().join("sub");
    let file = sub.join("hello.rs");
    let hidden = sub.join(".hidden.rs");
    let moved = tmp.path().join("moved.rs");

    // mkdir
    let mk = run_cli(&["mkdir", sub.to_str().unwrap()], None);
    assert!(mk.status.success());
    assert!(sub.is_dir());

    // write via stdin
    let w = run_cli(
        &["write", file.to_str().unwrap()],
        Some(b"pub fn alpha() {}\nlet x = 1;\n"),
    );
    assert!(w.status.success());

    let w_hid = run_cli(
        &["write", hidden.to_str().unwrap()],
        Some(b"pub fn secret() {}\n"),
    );
    assert!(w_hid.status.success());

    // read full, range, -n, --ol
    let r = run_cli(&["read", file.to_str().unwrap()], None);
    assert!(r.status.success());
    assert_eq!(
        String::from_utf8_lossy(&r.stdout),
        "pub fn alpha() {}\nlet x = 1;\n"
    );

    let rn = run_cli(&["read", "-n", file.to_str().unwrap(), "2", "2"], None);
    assert!(rn.status.success());
    assert!(String::from_utf8_lossy(&rn.stdout).contains("2: let x = 1;"));

    let rol = run_cli(&["read", "--ol", file.to_str().unwrap()], None);
    assert!(rol.status.success());
    assert!(String::from_utf8_lossy(&rol.stdout).contains("pub fn alpha"));

    // edit dry-run & real edit
    let ed_dry = run_cli(
        &["edit", "--dry", file.to_str().unwrap(), "alpha", "beta"],
        None,
    );
    assert!(ed_dry.status.success());
    assert!(String::from_utf8_lossy(&ed_dry.stdout).contains("dry-run"));
    assert!(fs::read_to_string(&file).unwrap().contains("alpha"));

    let ed = run_cli(&["edit", file.to_str().unwrap(), "alpha", "beta"], None);
    assert!(ed.status.success());
    assert!(fs::read_to_string(&file).unwrap().contains("beta"));

    // overlapping edit error
    let ov_file = tmp.path().join("overlap.txt");
    fs::write(&ov_file, "aaa\n").unwrap();
    let ed_ov = run_cli(&["edit", ov_file.to_str().unwrap(), "aa", "bb"], None);
    assert!(!ed_ov.status.success());

    // edit preserves 0755 permissions
    #[cfg(unix)]
    {
        let exec_file = tmp.path().join("script.sh");
        fs::write(&exec_file, "#!/bin/sh\necho old\n").unwrap();
        let mut perms = fs::metadata(&exec_file).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exec_file, perms).unwrap();
        let ed_p = run_cli(&["edit", exec_file.to_str().unwrap(), "old", "new"], None);
        assert!(ed_p.status.success());
        let mode = fs::metadata(&exec_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "expected 0755 preserved, got {mode:o}");
    }

    // grep normal, hidden, ext, empty dir
    let g = run_cli(&["grep", "--ext=rs", sub.to_str().unwrap(), "pub fn"], None);
    assert!(g.status.success());
    let g_out = String::from_utf8_lossy(&g.stdout);
    assert!(g_out.contains("beta"));
    assert!(!g_out.contains("secret"));

    let g_hid = run_cli(
        &["grep", "--hid", "-i", sub.to_str().unwrap(), "SECRET"],
        None,
    );
    assert!(g_hid.status.success());
    assert!(String::from_utf8_lossy(&g_hid.stdout).contains("secret"));

    let empty = tmp.path().join("empty_dir");
    fs::create_dir_all(&empty).unwrap();
    let g_empty = run_cli(&["grep", empty.to_str().unwrap(), "anything"], None);
    assert!(g_empty.status.success());
    assert!(g_empty.stdout.is_empty());

    // list sorted, --hid, --sz
    let l = run_cli(&["list", "--sz", sub.to_str().unwrap()], None);
    assert!(l.status.success());
    let l_out = String::from_utf8_lossy(&l.stdout);
    assert!(l_out.contains("hello.rs"));
    assert!(l_out.contains(" B)"));
    assert!(!l_out.contains(".hidden.rs"));

    let l_hid = run_cli(&["list", "--hid", sub.to_str().unwrap()], None);
    assert!(l_hid.status.success());
    assert!(String::from_utf8_lossy(&l_hid.stdout).contains(".hidden.rs"));

    // stat, mv, rm
    let st = run_cli(&["stat", file.to_str().unwrap()], None);
    assert!(st.status.success());
    assert!(String::from_utf8_lossy(&st.stdout).contains("exists=true file=true"));

    let mv = run_cli(&["mv", file.to_str().unwrap(), moved.to_str().unwrap()], None);
    assert!(mv.status.success());
    assert!(!file.exists() && moved.exists());

    // rm -r on symlink to dir preserves target contents
    #[cfg(unix)]
    {
        let target_dir = tmp.path().join("real_target");
        fs::create_dir_all(&target_dir).unwrap();
        let keep = target_dir.join("keep.txt");
        fs::write(&keep, "do not delete").unwrap();
        let link = tmp.path().join("dir_link");
        symlink(&target_dir, &link).unwrap();

        let rm = run_cli(&["rm", "-r", link.to_str().unwrap()], None);
        assert!(rm.status.success());
        assert!(!link.exists() && fs::symlink_metadata(&link).is_err());
        assert!(keep.exists(), "rm -r on symlink must preserve target contents");
    }
}

#[test]
fn mcp_protocol_and_error_recovery() {
    let mut input = Vec::new();
    input.extend_from_slice(
        br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
    );
    input.push(b'\n');
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
    input.push(b'\n');
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#);
    input.push(b'\n');
    // Batch array with a notification mixed in
    input.extend_from_slice(
        br#"[{"jsonrpc":"2.0","id":4,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":5,"method":"ping"}]"#,
    );
    input.push(b'\n');
    // Invalid UTF-8 line (should return -32700 and keep running)
    input.extend_from_slice(&[0xff, 0xfe, b'\n']);
    // Missing method (-32600)
    input.extend_from_slice(br#"{"jsonrpc":"2.0"}"#);
    input.push(b'\n');
    // Follow-up ping proves recovery
    input.extend_from_slice(br#"{"jsonrpc":"2.0","id":6,"method":"ping"}"#);
    input.push(b'\n');

    let (out, lines) = run_mcp_raw(&input);
    assert!(out.status.success());
    assert_eq!(lines.len(), 7, "lines: {lines:#?}");

    assert!(lines[0].contains(r#""protocolVersion":"2024-11-05""#));
    assert!(lines[1].contains(r#""id":2,"result":{}"#));

    // tools/list: 5 tools and compact size sanity check
    let tl = &lines[2];
    for name in ["read", "write", "edit", "find", "op"] {
        assert!(
            tl.contains(&format!(r#""name":"{name}""#)),
            "missing tool {name} in {tl}"
        );
    }
    assert!(tl.len() < 2000, "tools/list too large: {} bytes", tl.len());

    // Batch response should contain ids 4 and 5 and start with '['
    assert!(lines[3].starts_with('[') && lines[3].ends_with(']'));
    assert!(lines[3].contains(r#""id":4"#) && lines[3].contains(r#""id":5"#));

    // Invalid UTF-8 -> -32700
    assert!(lines[4].contains("-32700"), "expected -32700: {}", lines[4]);

    // Missing method -> -32600
    assert!(lines[5].contains("-32600"), "expected -32600: {}", lines[5]);

    // Recovered ping
    assert!(lines[6].contains(r#""id":6,"result":{}"#));
}

#[test]
fn mcp_tools_read_write_edit_find_op() {
    let tmp = TempDir::new("mcp_tools");
    let root = tmp.path();
    let root_s = json_escape(root.to_str().unwrap());

    let f_a = root.join("a.rs");
    let f_b = root.join("b.rs");
    let f_emoji = root.join("emoji.txt");
    let f_hidden = root.join(".secret.rs");
    let f_bin = root.join("data.bin");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let f_c = sub.join("c.rs");

    fs::write(&f_a, "pub fn one() {\n  let v = 1;\n}\n").unwrap();
    fs::write(&f_b, "pub fn two() {\n  let v = 2;\n  let v = 3;\n}\n").unwrap();
    fs::write(&f_c, "fn three() {\n  let v = 4;\n}\n").unwrap();
    fs::write(&f_emoji, "😀😃😄\n").unwrap();
    fs::write(&f_hidden, "let v = 99;\n").unwrap();
    fs::write(&f_bin, b"let v = 0;\x00\x01\x02").unwrap();

    let fa = json_escape(f_a.to_str().unwrap());
    let fb = json_escape(f_b.to_str().unwrap());
    let fe = json_escape(f_emoji.to_str().unwrap());
    let missing = json_escape(root.join("missing.rs").to_str().unwrap());
    let ov = json_escape(root.join("ov.txt").to_str().unwrap());
    fs::write(root.join("ov.txt"), "aaa\n").unwrap();
    let mk_p = json_escape(root.join("created_dir").to_str().unwrap());
    let mv_src = json_escape(root.join("mv_src.txt").to_str().unwrap());
    let mv_dst = json_escape(root.join("mv_dst.txt").to_str().unwrap());
    fs::write(root.join("mv_src.txt"), "moved").unwrap();

    let r_batch = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"read","arguments":{{"files":["{fa}","{fb}"]}}}}}}"#
    );
    let r_ol = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"read","arguments":{{"p":"{fa}","ol":true}}}}}}"#
    );
    let r_max = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"read","arguments":{{"p":"{fe}","max":2}}}}}}"#
    );
    let r_eof = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"read","arguments":{{"p":"{fa}","s":100}}}}}}"#
    );
    let r_partial = format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"read","arguments":{{"files":["{fa}","{missing}"]}}}}}}"#
    );
    let r_empty = r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"read","arguments":{"files":[]}}}"#.to_owned();
    let e_dry = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"edit","arguments":{{"p":"{fa}","ops":[{{"o":"one","n":"uno"}}],"dry":true}}}}}}"#
    );
    let e_noop = format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"edit","arguments":{{"p":"{fa}","ops":[]}}}}}}"#
    );
    let e_ov = format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"edit","arguments":{{"p":"{ov}","ops":[{{"o":"aa","n":"bb"}}]}}}}}}"#
    );
    let f_list = format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root_s}","sz":true}}}}}}"#
    );
    let f_list_abs = format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root_s}","abs":true,"hid":true}}}}}}"#
    );
    let f_hits = format!(
        r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root_s}","q":"LET V","ci":true,"pf":1,"max":2}}}}}}"#
    );
    let f_mode_f = format!(
        r#"{{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root_s}","q":"let v","m":"f"}}}}}}"#
    );
    let f_mode_c = format!(
        r#"{{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root_s}","q":"let v","m":"c"}}}}}}"#
    );
    let f_hid = format!(
        r#"{{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{{"name":"find","arguments":{{"p":"{root_s}","q":"let v","hid":true,"m":"f"}}}}}}"#
    );
    let o_stat = format!(
        r#"{{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{{"name":"op","arguments":{{"op":"stat","p":"{fa}"}}}}}}"#
    );
    let o_mkdir = format!(
        r#"{{"jsonrpc":"2.0","id":17,"method":"tools/call","params":{{"name":"op","arguments":{{"op":"mkdir","p":"{mk_p}"}}}}}}"#
    );
    let o_mv = format!(
        r#"{{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{{"name":"op","arguments":{{"op":"mv","p":"{mv_src}","to":"{mv_dst}"}}}}}}"#
    );
    let o_rm = format!(
        r#"{{"jsonrpc":"2.0","id":19,"method":"tools/call","params":{{"name":"op","arguments":{{"op":"rm","p":"{mv_dst}"}}}}}}"#
    );
    let o_stats = r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"op","arguments":{"op":"stats"}}}"#.to_owned();

    let reqs: Vec<&str> = vec![
        &r_batch, &r_ol, &r_max, &r_eof, &r_partial, &r_empty, &e_dry, &e_noop, &e_ov, &f_list,
        &f_list_abs, &f_hits, &f_mode_f, &f_mode_c, &f_hid, &o_stat, &o_mkdir, &o_mv, &o_rm,
        &o_stats,
    ];
    let lines = run_mcp_lines(&reqs);
    assert_eq!(lines.len(), reqs.len());

    // read batch shorthand
    assert!(lines[0].contains("pub fn one()") && lines[0].contains("pub fn two()"));
    assert!(!lines[0].contains("isError"));
    // outline
    assert!(lines[1].contains("pub fn one"));
    // max:2 on emoji must not panic or emit corrupt output
    assert!(lines[2].contains("TRUNC"));
    // start past EOF
    assert!(lines[3].contains("past EOF"));
    // partial failure -> isError:true
    assert!(lines[4].contains(r#""isError":true"#) && lines[4].contains("pub fn one()"));
    // empty files:[] -> isError:true
    assert!(lines[5].contains(r#""isError":true"#) && lines[5].contains("empty files array"));
    // edit dry-run
    assert!(lines[6].contains("dry ") && fs::read_to_string(&f_a).unwrap().contains("one"));
    // edit empty ops no-op
    assert!(lines[7].contains("0r ") && !lines[7].contains("isError"));
    // edit overlap error
    assert!(lines[8].contains(r#""isError":true"#));
    // find list relative/sorted/sz (no .secret.rs)
    assert!(lines[9].contains("a.rs ") && lines[9].contains("B") && !lines[9].contains(".secret.rs"));
    // find list abs + hid
    assert!(lines[10].contains(&root_s) && lines[10].contains(".secret.rs"));
    // find search ci + pf:1 + max:2 truncation, skips binary & hidden
    assert!(lines[11].contains("truncated at 2") && !lines[11].contains("data.bin"));
    // find m:"f"
    assert!(lines[12].contains("a.rs 1") && lines[12].contains("b.rs 2") && !lines[12].contains(".secret.rs"));
    // find m:"c"
    assert!(lines[13].contains("4 hits in 3 files"));
    // find hid:true includes .secret.rs
    assert!(lines[14].contains(".secret.rs 1"));
    // op stat/mkdir/mv/rm/stats
    assert!(lines[15].contains("f ") && lines[15].contains("B m="));
    assert!(lines[16].contains("ok mkdir") && root.join("created_dir").is_dir());
    assert!(lines[17].contains("ok mv") && !root.join("mv_src.txt").exists());
    assert!(lines[18].contains("ok rm") && !root.join("mv_dst.txt").exists());
    assert!(
        lines[19].contains("calls=19")
            && lines[19].contains("est_tok=")
            && lines[19].contains("saved=")
    );
}

#[cfg(unix)]
#[test]
fn mcp_write_symlink_dangling_chain_and_loop() {
    let tmp = TempDir::new("mcp_sym");
    let root = tmp.path();

    // Chained dangling symlink: link1 -> link2 -> target_new
    let target_new = root.join("target_new.txt");
    let link2 = root.join("link2");
    let link1 = root.join("link1");
    symlink(&target_new, &link2).unwrap();
    symlink(&link2, &link1).unwrap();

    // Symlink loop: loop_a -> loop_b -> loop_a
    let loop_a = root.join("loop_a");
    let loop_b = root.join("loop_b");
    symlink(&loop_b, &loop_a).unwrap();
    symlink(&loop_a, &loop_b).unwrap();

    let l1 = json_escape(link1.to_str().unwrap());
    let la = json_escape(loop_a.to_str().unwrap());

    let r1 = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"write","arguments":{{"p":"{l1}","c":"chained ok\n"}}}}}}"#
    );
    let r2 = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"write","arguments":{{"p":"{la}","c":"should fail\n"}}}}}}"#
    );
    let lines = run_mcp_lines(&[&r1, &r2]);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("ok "), "expected ok for dangling chain: {}", lines[0]);
    assert!(
        fs::symlink_metadata(&link1).unwrap().file_type().is_symlink(),
        "link1 should remain a symlink"
    );
    assert_eq!(fs::read_to_string(&target_new).unwrap(), "chained ok\n");
    assert!(
        lines[1].contains(r#""isError":true"#),
        "expected isError for symlink loop: {}",
        lines[1]
    );
}

#[test]
fn install_sh_handles_spaces_in_home_and_matches_repo() {
    let tmp = TempDir::new("install space");
    let fake_home = tmp.path().join("home with spaces");
    fs::create_dir_all(&fake_home).unwrap();

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("install.sh");
    let release_bin = manifest_dir.join("target/release/fastfs");

    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .env("HOME", &fake_home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if release_bin.exists() {
        cmd.env("SKIP_BUILD", "1");
    }
    let out = cmd.output().expect("run install.sh");
    assert!(
        out.status.success(),
        "install.sh failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let dest = fake_home.join(".gemini/config/plugins/fastfs");
    for rel in ["plugin.json", "rules/AGENTS.md", "skills/fastfs/SKILL.md"] {
        let src_bytes = fs::read(manifest_dir.join(rel)).expect("read repo file");
        let dst_bytes = fs::read(dest.join(rel)).expect("read installed file");
        assert_eq!(src_bytes, dst_bytes, "mismatch for installed {rel}");
    }

    let cfg = fs::read_to_string(dest.join("mcp_config.json")).expect("read mcp_config.json");
    let expected_bin = json_escape(release_bin.to_str().unwrap());
    assert!(
        cfg.contains(&format!(r#""command": "{expected_bin}""#)),
        "mcp_config.json did not point to {expected_bin}: {cfg}"
    );
}
