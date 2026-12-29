use std::io::Write;
use std::process::{Command, Stdio};

fn run_delta(args: &[&str], input: &str) -> (bool, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .arg("--no-gitconfig")
        .arg("--paging=never")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn strip_sgr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn eval_delta_pr2500_normal_diff_r_passthrough() {
    let input = "\
Only in a: just_a
diff -r a/changed b/changed
2c2
< old
---
> new
diff -r a/more b/more
1a2,3
> added 1
> added 2
";
    let (ok, out, err) = run_delta(&["--width=30"], input);
    assert!(ok, "delta failed: {err}");
    let plain = strip_sgr(&out);
    for expected in ["Only in a: just_a", "2c2", "< old", "> new", "1a2,3", "> added 1", "> added 2"] {
        assert!(plain.contains(expected), "missing `{expected}` in output:\n{plain}");
    }
}
