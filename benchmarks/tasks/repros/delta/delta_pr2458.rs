use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn eval_delta_pr2458_custom_git_config_style_no_false_cycle() {
    let tmp = std::env::temp_dir().join(format!("delta_eval_2458_{}.gitconfig", std::process::id()));
    std::fs::write(
        &tmp,
        "[delta]\n    my-red-style = red\n    minus-style = my-red-style\n",
    )
    .unwrap();

    let diff = "\
diff --git a/a.txt b/a.txt
index 111..222 100644
--- a/a.txt
+++ b/a.txt
@@ -1 +1 @@
-old
+new
";
    let mut child = Command::new(env!("CARGO_BIN_EXE_delta"))
        .args(["--paging=never", "--width=80"])
        .env("GIT_CONFIG_GLOBAL", &tmp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(diff.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_file(&tmp);
    assert!(
        out.status.success(),
        "delta failed on custom style reference in [delta] (false style cycle?): {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
