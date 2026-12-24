//! v0.4.0 以前に登録した右クリックメニューからの起動では、何も消さずに再登録を案内することを確かめる。

use std::fs;
use std::process::{Command, Stdio};

#[test]
fn old_menu_command_deletes_nothing_and_shows_guidance() {
    let dir = std::env::temp_dir().join(format!("yeetdir-old-menu-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("f.txt"), "x").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_yeetdir"))
        .arg("context-menu-run")
        .arg(&dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("yeetdir install-context-menu"), "{stderr}");
    assert!(dir.join("f.txt").exists());
    let _ = fs::remove_dir_all(&dir);
}
