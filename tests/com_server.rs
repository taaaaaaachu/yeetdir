//! エクスプローラーの代わりに COM で `yeetdir context-menu-server` を呼び、
//! 100 個を超える選択が 1 つのプロセスに届くこと・何も消えないこと(入力がないので中止)を確かめる。
#![cfg(windows)]

use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IExecuteCommand, IObjectWithSelection, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
};

const COUNT: usize = 150;

#[test]
#[cfg_attr(not(debug_assertions), ignore = "ID の差し替えはデバッグビルドだけ")]
fn one_process_receives_more_than_100_items() {
    let base = std::env::temp_dir().join(format!("yeetdir-com-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let dirs: Vec<_> = (0..COUNT).map(|i| base.join(format!("対象 {i}"))).collect();
    for d in &dirs {
        fs::create_dir_all(d).unwrap();
        fs::write(d.join("f.txt"), "x").unwrap();
    }

    // 登録済みの exe につながらないよう、毎回別の ID を使う
    let id = 0x6f0c2b0e_93d4_4c58_a1f8_000000000000_u128 | u128::from(std::process::id());
    let server = Command::new(env!("CARGO_BIN_EXE_yeetdir"))
        .args(["context-menu-server", "-Embedding"])
        .env("YEETDIR_TEST_CLSID", format!("{id:x}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let command: IExecuteCommand = loop {
            match CoCreateInstance(&GUID::from_u128(id), None, CLSCTX_LOCAL_SERVER) {
                Ok(c) => break c,
                Err(e) if Instant::now() > deadline => panic!("サーバーにつながらない: {e}"),
                Err(_) => sleep(Duration::from_millis(50)),
            }
        };
        let ids: Vec<_> = dirs
            .iter()
            .map(|d| {
                let wide: Vec<u16> = d.as_os_str().encode_wide().chain(Some(0)).collect();
                let mut id = std::ptr::null_mut();
                SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut id, 0, None).unwrap();
                id.cast_const()
            })
            .collect();
        let items = SHCreateShellItemArrayFromIDLists(&ids).unwrap();
        command
            .cast::<IObjectWithSelection>()
            .unwrap()
            .SetSelection(&items)
            .unwrap();
        command.Execute().unwrap();
        for id in ids {
            CoTaskMemFree(Some(id.cast()));
        }
    }

    let out = server.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}"); // 入力がないので中止
    assert!(
        stderr.contains(&format!("合計: フォルダ {COUNT} 件")),
        "{stderr}"
    );
    for d in dirs.iter().take(20) {
        let shown = fs::canonicalize(d).unwrap();
        let shown = shown.to_string_lossy().replace(r"\\?\", "");
        let n = stderr
            .lines()
            .filter(|l| l.trim() == format!("[フォルダ] {shown}"))
            .count();
        assert_eq!(n, 1, "{shown} が確認に出た回数\n{stderr}");
    }
    assert!(dirs.iter().all(|d| d.join("f.txt").exists()));
    let _ = fs::remove_dir_all(&base);
}
