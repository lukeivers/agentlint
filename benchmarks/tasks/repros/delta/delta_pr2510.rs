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
fn eval_delta_pr2510_blame_parens_in_filename() {
    let input = "\
^df7ab82 src/(auth)/page.tsx (Alice Smith           2020-01-02 03:04:05 +0000 1) export default function Page() {
61f180c8 src/(auth)/page.tsx (Kangwook Lee (이강욱) 2021-06-09 23:33:59 +0900 130) code
";
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args([
            "--no-gitconfig",
            "--paging=never",
            "--blame-format",
            "{author:<12} {commit:<8}",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(input.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let plain = strip_sgr(&String::from_utf8_lossy(&out.stdout));
    let lines: Vec<&str> = plain.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 formatted blame lines:\n{plain}");
    // If parsed properly, formatted blame lines start with author, not raw commit+path
    assert!(
        lines[0].starts_with("Alice Smith") && !lines[0].contains("src/(auth)/page.tsx"),
        "blame line with parens in path was not parsed:\n{plain}"
    );
    assert!(
        lines[1].starts_with("Kangwook") && !lines[1].contains("src/(auth)/page.tsx"),
        "blame line with parens in path and author was not parsed:\n{plain}"
    );
}
