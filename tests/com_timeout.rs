//! 選択だけ渡されて実行の指示が来ないとき、時間切れでクラッシュせずに終わることを確かめる。
#![cfg(windows)]

use std::os::windows::ffi::OsStrExt;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::core::{GUID, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    IObjectWithSelection, IShellItemArray, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
};

#[test]
#[cfg_attr(not(debug_assertions), ignore = "ID の差し替えはデバッグビルドだけ")]
fn timeout_with_selection_exits_cleanly() {
    // 登録済みの exe につながらないよう、毎回別の ID を使う
    let id = 0x6f0c2b0e_93d4_4c59_a1f8_000000000000_u128 | u128::from(std::process::id());
    let mut server = Command::new(env!("CARGO_BIN_EXE_yeetdir"))
        .args(["context-menu-server", "-Embedding"])
        .env("YEETDIR_TEST_CLSID", format!("{id:x}"))
        .env("YEETDIR_TEST_TIMEOUT_MS", "3000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let command: IObjectWithSelection = loop {
            match CoCreateInstance(&GUID::from_u128(id), None, CLSCTX_LOCAL_SERVER) {
                Ok(c) => break c,
                Err(e) if Instant::now() > deadline => panic!("サーバーにつながらない: {e}"),
                Err(_) => sleep(Duration::from_millis(50)),
            }
        };
        let dir = std::env::temp_dir();
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut id = std::ptr::null_mut();
        SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut id, 0, None).unwrap();
        let items = SHCreateShellItemArrayFromIDLists(&[id.cast_const()]).unwrap();
        command.SetSelection(&items).unwrap();
        let held: IShellItemArray = command.GetSelection().unwrap();
        assert_eq!(held.GetCount().unwrap(), 1);
        CoTaskMemFree(Some(id.cast()));
        assert_eq!(server.wait().unwrap().code(), Some(1));
    }
}
