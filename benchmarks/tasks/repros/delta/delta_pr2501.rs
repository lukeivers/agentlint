use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

fn assert_cat_stops_at_last_line(color: &str) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args([
            "--no-gitconfig",
            "--paging=never",
            "--color-only",
            "cat",
            color,
            "--lines=2",
            "--lines=4",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"one\ntwo\nthree\nfour\n").unwrap();
    stdin.flush().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("delta cat {color} stalled waiting for EOF past last requested line");
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(strip_sgr(&String::from_utf8_lossy(&out.stdout)), "two\nfour\n");
}

#[test]
fn eval_delta_pr2501_cat_stops_without_color() {
    assert_cat_stops_at_last_line("--color=never");
}

#[test]
fn eval_delta_pr2501_cat_stops_with_color() {
    assert_cat_stops_at_last_line("--color=always");
}
