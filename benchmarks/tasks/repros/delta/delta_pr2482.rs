use std::io::Write;
use std::process::{Command, Stdio};

fn run_delta_cli(args: &[&str], input: &str, extra_env: &[(&str, &str)]) -> (bool, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_delta"));
    cmd.arg("--no-gitconfig").arg("--paging=never").args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn delta");
    child.stdin.as_mut().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

const DIFF_WITH_EMPTY_CONTEXT_LINES: &str = "\
commit 1111111111111111111111111111111111111111
Author: Test <test@example.com>
Date:   Mon Jan 1 00:00:00 2024 +0000

    first

diff --git a/a.rs b/a.rs
index 1111111..2222222 100644
--- a/a.rs
+++ b/a.rs
@@ -1,6 +1,6 @@
 fn a() {}

-fn b() {}
+fn b2() {}

 fn c() {}


commit 2222222222222222222222222222222222222222
Author: Test <test@example.com>
Date:   Mon Jan 1 00:00:00 2024 +0000

    second

diff --git a/b.rs b/b.rs
index 3333333..4444444 100644
--- a/b.rs
+++ b/b.rs
@@ -1,3 +1,3 @@

-let x = 1;
+let x = 2;
 let y = 3;
";

const DIFF_WITH_SPACE_CONTEXT_LINES: &str = "\
commit 1111111111111111111111111111111111111111
Author: Test <test@example.com>
Date:   Mon Jan 1 00:00:00 2024 +0000

    first

diff --git a/a.rs b/a.rs
index 1111111..2222222 100644
--- a/a.rs
+++ b/a.rs
@@ -1,6 +1,6 @@
 fn a() {}
 
-fn b() {}
+fn b2() {}
 
 fn c() {}
 

commit 2222222222222222222222222222222222222222
Author: Test <test@example.com>
Date:   Mon Jan 1 00:00:00 2024 +0000

    second

diff --git a/b.rs b/b.rs
index 3333333..4444444 100644
--- a/b.rs
+++ b/b.rs
@@ -1,3 +1,3 @@
 
-let x = 1;
+let x = 2;
 let y = 3;
";

#[test]
fn eval_delta_pr2482_suppress_blank_empty() {
    for args in [
        &["--width=80"][..],
        &["--width=80", "--line-numbers"],
        &["--width=80", "--side-by-side"],
        &["--width=80", "--zero-style=raw", "--line-numbers"],
    ] {
        let (ok1, out1, err1) = run_delta_cli(args, DIFF_WITH_EMPTY_CONTEXT_LINES, &[]);
        let (ok2, out2, err2) = run_delta_cli(args, DIFF_WITH_SPACE_CONTEXT_LINES, &[]);
        assert!(ok1, "empty context failed: {err1}");
        assert!(ok2, "space context failed: {err2}");
        assert_eq!(strip_ansi(&out1), strip_ansi(&out2), "mismatch for args={args:?}");
    }

    let (ok, out, err) = run_delta_cli(&["--color-only"], DIFF_WITH_EMPTY_CONTEXT_LINES, &[]);
    assert!(ok, "color-only failed: {err}");
    assert_eq!(strip_ansi(&out), DIFF_WITH_EMPTY_CONTEXT_LINES);

    let (ok, out, err) = run_delta_cli(
        &["--color-only", "--line-numbers"],
        DIFF_WITH_EMPTY_CONTEXT_LINES,
        &[],
    );
    assert!(ok, "color-only line-numbers failed: {err}");
    let plain = strip_ansi(&out);
    assert!(
        plain.contains("2 ⋮  2 │") && plain.contains("5 ⋮  5 │ fn c() {}") && plain.contains("6 ⋮  6 │"),
        "expected empty context lines to advance line numbers:\n{plain}"
    );
}
