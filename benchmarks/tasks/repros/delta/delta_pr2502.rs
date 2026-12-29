use std::io::Write;
use std::process::{Command, Stdio};

fn run_delta(args: &[&str], input: &str) -> String {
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
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    strip_ansi(&String::from_utf8_lossy(&out.stdout))
}

fn strip_ansi(s: &str) -> String {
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
fn eval_delta_pr2502_quoted_non_ascii_filenames() {
    let input = r#"diff --git "a/\303\274n\303\257.txt" "b/\303\274n\303\257.txt"
index 1111111..2222222 100644
--- "a/\303\274n\303\257.txt"
+++ "b/\303\274n\303\257.txt"
@@ -1 +1 @@
-old
+new
"#;
    let plain = run_delta(&["--width=80", "--file-decoration-style=none"], input);
    assert!(plain.contains("ünï.txt"), "expected decoded UTF-8 filename `ünï.txt`:\n{plain}");
    assert!(!plain.contains(r"\303\274"), "octal escape should be decoded:\n{plain}");

    // Unquoted backslash must stay literal
    let unquoted = r#"diff --git a/\303\274.txt b/\303\274.txt
index 1111111..2222222 100644
--- a/\303\274.txt
+++ b/\303\274.txt
@@ -1 +1 @@
-a
+b
"#;
    let plain_unq = run_delta(&["--width=80", "--file-decoration-style=none"], unquoted);
    assert!(plain_unq.contains(r"\303\274.txt"), "unquoted escapes must not be decoded:\n{plain_unq}");

    // Quoted rename must print only one header with decoded names
    let rename = r#"diff --git "a/\303\274.txt" "b/a \"b\".txt"
similarity index 80%
rename from "\303\274.txt"
rename to "a \"b\".txt"
index 0ddd0f3..b8cb000 100644
--- "a/\303\274.txt"
+++ "b/a \"b\".txt"
@@ -1 +1 @@
-old
+new
"#;
    let plain_ren = run_delta(&["--width=80", "--file-decoration-style=none"], rename);
    let header_hits = plain_ren.lines().filter(|l| l.contains("ü.txt") && l.contains(r#"a "b".txt"#)).count();
    assert_eq!(header_hits, 1, "expected exactly 1 decoded rename header:\n{plain_ren}");
}
