use std::io::Write;
use std::process::{Command, Stdio};

fn run_delta(input: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args(["--no-gitconfig", "--paging=never", "--width=80", "--file-decoration-style=none"])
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
fn eval_delta_pr2484_added_triple_plus_in_unified_hunk() {
    let input = "\
--- a.txt
+++ b.txt
@@ -1,4 +1,5 @@
 first
 second
+++ added line
 third
 fourth
";
    let plain = run_delta(input);
    assert!(plain.contains("++ added line"), "expected `++ added line` rendered as hunk line:\n{plain}");
    assert!(!plain.contains("added line ⟶") && !plain.contains("⟶   added line"), "must not treat +++ line as header:\n{plain}");

    let input_ru = "\
diff -ru dir1/a.txt dir2/a.txt
--- dir1/a.txt
+++ dir2/a.txt
@@ -1,2 +1,3 @@
 first
+++ added line
 second
";
    let plain_ru = run_delta(input_ru);
    assert!(plain_ru.contains("++ added line"), "expected `++ added line` rendered in diff -ru hunk:\n{plain_ru}");
    assert!(!plain_ru.contains("added: added line"), "must not treat +++ line as file header in diff -ru:\n{plain_ru}");
}
