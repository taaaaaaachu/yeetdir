//! ビルドした exe にアイコンが埋め込まれていて、右クリックメニュー用の小さいサイズも取り出せることを確かめる。
#![cfg(windows)]

use std::os::windows::ffi::OsStrExt;
use std::ptr;

use windows_sys::Win32::UI::Shell::ExtractIconExW;
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

fn exe_wide() -> Vec<u16> {
    std::ffi::OsStr::new(env!("CARGO_BIN_EXE_yeetdir"))
        .encode_wide()
        .chain(Some(0))
        .collect()
}

#[test]
fn exe_has_embedded_icon() {
    let path = exe_wide();
    // nIconIndex = -1 で、ファイルに入っているアイコンの数を返す
    let count = unsafe { ExtractIconExW(path.as_ptr(), -1, ptr::null_mut(), ptr::null_mut(), 0) };
    assert_eq!(count, 1, "exe に埋め込まれたアイコンの数");

    let mut large: HICON = ptr::null_mut();
    let mut small: HICON = ptr::null_mut();
    let got = unsafe { ExtractIconExW(path.as_ptr(), 0, &mut large, &mut small, 1) };
    assert!(got > 0, "アイコンを取り出せない");
    assert!(!large.is_null(), "大きいアイコンがない");
    assert!(!small.is_null(), "小さいアイコン(メニュー用)がない");
    unsafe {
        DestroyIcon(large);
        DestroyIcon(small);
    }
}
