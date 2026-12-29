use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn eval_delta_pr2475_blame_mixed_colored_and_uncolored() {
    let a = "aaaaaaa (Dan Davison 2021-08-22 18:20:19 -0700 1) A";
    let b = "bbbbbbb (Dan Davison 2021-08-22 18:20:19 -0700 2) B";
    let c = "ccccccc (Dan Davison 2021-08-22 18:20:19 -0700 3) C";
    let input = format!("{a}\n\x1b[33m{b}\x1b[m\n{a}\n\x1b[32m{c}\x1b[m\n");
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args([
            "--no-gitconfig",
            "--paging=never",
            "--blame-format",
            "{author} {commit}",
            "--blame-palette",
            "1 2",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "delta crashed on mixed colored/uncolored git blame: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("aaaaaaa") && stdout.contains("bbbbbbb") && stdout.contains("ccccccc"));
}
