use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn eval_delta_pr2504_rg_json_color_only() {
    let data = concat!(
        "{\"type\":\"begin\",\"data\":{\"path\":{\"text\":\"test.c\"}}}\n",
        "{\"type\":\"match\",\"data\":{\"path\":{\"text\":\"test.c\"},\"lines\":{\"text\":\"int f() { return 4; }\\n\"},\"line_number\":2,\"absolute_offset\":9,\"submatches\":[{\"match\":{\"text\":\"int\"},\"start\":0,\"end\":3}]}}\n",
        "{\"type\":\"end\",\"data\":{\"path\":{\"text\":\"test.c\"},\"binary_offset\":null,\"stats\":{\"elapsed\":{\"secs\":0,\"nanos\":26941,\"human\":\"0.000027s\"},\"searches\":1,\"searches_with_match\":1,\"bytes_searched\":71,\"bytes_printed\":670,\"matched_lines\":1,\"matches\":1}}}\n",
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args(["--no-gitconfig", "--paging=never", "--color-only"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(data.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "delta panicked or failed on rg --json with --color-only: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), data);
}
