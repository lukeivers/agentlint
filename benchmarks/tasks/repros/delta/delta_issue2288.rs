use std::io::Write;
use std::process::{Command, Stdio};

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
fn eval_delta_issue2288_mode_only_header_not_duplicated_under_next_commit() {
    let input = "\
commit make a.sh executable
diff --git a/a.sh b/a.sh
old mode 100644
new mode 100755

commit add b.txt
diff --git a/b.txt b/b.txt
new file mode 100644
index 0000000..6178079
--- /dev/null
+++ b/b.txt
@@ -0,0 +1 @@
+b

commit add a.sh
diff --git a/a.sh b/a.sh
new file mode 100644
index 0000000..7898192
--- /dev/null
+++ b/a.sh
@@ -0,0 +1 @@
+a
";
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args(["--no-gitconfig", "--paging=never", "--file-decoration-style=none"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let plain = strip_sgr(&String::from_utf8_lossy(&out.stdout));

    // Extract section between "commit add b.txt" and "commit add a.sh"
    let start = plain.find("commit add b.txt").expect("missing commit add b.txt");
    let end = plain.find("commit add a.sh").expect("missing commit add a.sh");
    let b_section = &plain[start..end];
    assert!(
        !b_section.contains("a.sh"),
        "spurious `a.sh` header leaked into `commit add b.txt` section:\n{plain}"
    );
    assert!(
        plain[..start].contains("a.sh"),
        "expected `a.sh` mode change header under `commit make a.sh executable`:\n{plain}"
    );
}
