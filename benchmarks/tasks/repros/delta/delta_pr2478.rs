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
    let raw = String::from_utf8_lossy(&out.stdout);
    let mut plain = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

#[test]
fn eval_delta_pr2478_absolute_path_rename_single_header() {
    let input = "\
diff --git a/tmp/dir-1/one.rs b/tmp/dir-2/two.rs
similarity index 80%
rename from /tmp/dir-1/one.rs
rename to /tmp/dir-2/two.rs
index 94053253..a82821df 100644
--- a/tmp/dir-1/one.rs
+++ b/tmp/dir-2/two.rs
@@ -1 +1 @@
-b
+c
";
    let plain = run_delta(&["--width=80", "--file-decoration-style=none"], input);
    let header_lines: Vec<&str> = plain
        .lines()
        .filter(|l| l.contains("tmp/dir-1/one.rs") && l.contains("tmp/dir-2/two.rs"))
        .collect();
    assert_eq!(header_lines.len(), 1, "expected exactly 1 rename header, got:\n{plain}");
    assert!(
        header_lines[0].contains("/tmp/dir-1/one.rs") && header_lines[0].contains("/tmp/dir-2/two.rs"),
        "expected leading slash preserved in header:\n{plain}"
    );
}
