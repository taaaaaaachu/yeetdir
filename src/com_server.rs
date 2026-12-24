//! 右クリックメニューの COM ローカルサーバー。
//! エクスプローラーが `DelegateExecute` 経由で起動し、選択項目を 1 回でまとめて渡す。

use std::cell::RefCell;
use std::ffi::{c_void, OsString};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, PCWSTR};
use windows::Win32::Foundation::{CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_POINTER, POINT};
use windows::Win32::System::Com::{
    CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemFree, CoUninitialize,
    IClassFactory, IClassFactory_Impl, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    REGCLS_SINGLEUSE,
};
use windows::Win32::UI::Shell::{
    IExecuteCommand, IExecuteCommand_Impl, IObjectWithSelection, IObjectWithSelection_Impl,
    IShellItemArray, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PostQuitMessage, SetTimer, MSG, WM_TIMER,
};

const CLSID: GUID = GUID::from_u128(0x6f0c2b0e_93d4_4c57_a1f8_2d7be5490c3a);
/// テストが、登録済みの別の exe につながらないようにするための ID と、待ち時間の差し替え。
#[cfg(debug_assertions)]
fn settings() -> (GUID, u32) {
    let var = |k: &str| std::env::var(k).ok();
    (
        var("YEETDIR_TEST_CLSID")
            .and_then(|s| u128::from_str_radix(&s, 16).ok())
            .map_or(CLSID, GUID::from_u128),
        var("YEETDIR_TEST_TIMEOUT_MS")
            .and_then(|s| s.parse().ok())
            .unwrap_or(IDLE_TIMEOUT_MS),
    )
}

#[cfg(not(debug_assertions))]
fn settings() -> (GUID, u32) {
    (CLSID, IDLE_TIMEOUT_MS)
}

/// 起動されたのに実行の指示が来ないとき、あきらめて終了するまでの時間。
const IDLE_TIMEOUT_MS: u32 = 30_000;

/// レジストリに書く形(`{...}`)の CLSID。
pub fn clsid_string() -> String {
    format!("{{{CLSID:?}}}")
}

// COM の呼び出しはすべて STA のスレッドで処理され、1 プロセスが扱う操作は 1 回だけ。
thread_local! {
    static SELECTION: RefCell<Option<IShellItemArray>> = const { RefCell::new(None) };
    /// 実行の指示で受け取ったパス。指示が来るまでは `None`。
    static RECEIVED: RefCell<Option<Result<Vec<PathBuf>>>> = const { RefCell::new(None) };
}

#[implement(IExecuteCommand, IObjectWithSelection, Agile = false)]
struct DeleteCommand;

impl IObjectWithSelection_Impl for DeleteCommand_Impl {
    fn SetSelection(&self, items: Ref<IShellItemArray>) -> Result<()> {
        SELECTION.set(items.cloned());
        Ok(())
    }

    fn GetSelection(&self, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        match SELECTION.with_borrow(|s| s.clone()) {
            Some(items) => unsafe { items.query(riid, ppv).ok() },
            None => Err(E_NOINTERFACE.into()),
        }
    }
}

impl IExecuteCommand_Impl for DeleteCommand_Impl {
    fn SetKeyState(&self, _: u32) -> Result<()> {
        Ok(())
    }
    fn SetParameters(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn SetPosition(&self, _: &POINT) -> Result<()> {
        Ok(())
    }
    fn SetShowWindow(&self, _: i32) -> Result<()> {
        Ok(())
    }
    fn SetNoShowUI(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
    fn SetDirectory(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }

    /// パスを受け取ってすぐ返る。削除はメッセージループを抜けたあとなので、エクスプローラーを待たせない。
    fn Execute(&self) -> Result<()> {
        let items = SELECTION.take();
        let paths = items.ok_or_else(|| E_FAIL.into()).and_then(|i| paths(&i));
        RECEIVED.set(Some(paths));
        unsafe { PostQuitMessage(0) };
        Ok(())
    }
}

/// 1 件でもパスを取れなければ全体を失敗にする(一部だけ消さないため)。
fn paths(items: &IShellItemArray) -> Result<Vec<PathBuf>> {
    unsafe {
        (0..items.GetCount()?)
            .map(|i| {
                let name = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = OsString::from_wide(name.as_wide()).into();
                CoTaskMemFree(Some(name.0.cast()));
                Ok(path)
            })
            .collect()
    }
}

#[implement(IClassFactory, Agile = false)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IUnknown = DeleteCommand.into();
        unsafe { command.query(riid, ppv).ok() }
    }

    fn LockServer(&self, _: BOOL) -> Result<()> {
        Ok(())
    }
}

/// エクスプローラーからの指示を 1 回だけ待ち、選択された項目のパスを返す。
pub fn receive_selection() -> io::Result<Vec<PathBuf>> {
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // COM を閉じたあとで解放するとクラッシュする
            drop(SELECTION.take());
            unsafe { CoUninitialize() }
        }
    }

    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let _com = Com;
    let (clsid, timeout) = settings();
    let factory: IClassFactory = Factory.into();
    unsafe {
        // SINGLEUSE なので、次の操作には別のプロセスが起動される
        let cookie =
            CoRegisterClassObject(&clsid, &factory, CLSCTX_LOCAL_SERVER, REGCLS_SINGLEUSE)?;
        let timer = SetTimer(None, 0, timeout, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_TIMER && msg.hwnd.is_invalid() && msg.wParam.0 == timer {
                break;
            }
            DispatchMessageW(&msg);
        }
        let _ = CoRevokeClassObject(cookie);
    }
    match RECEIVED.take() {
        Some(paths) => Ok(paths?),
        None => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "エクスプローラーから削除の指示が来ませんでした",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delete::tests::TempDir;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{SHCreateShellItemArrayFromIDLists, SHParseDisplayName};

    #[test]
    fn paths_keeps_every_item_of_mixed_selection() {
        let t = TempDir::new("com-paths");
        // シェルの API は `\\?\` 形式を受け付けない
        let base = PathBuf::from(crate::delete::display(&t.0));
        let mut want: Vec<_> = (0..150).map(|i| base.join(format!("{i}.txt"))).collect();
        want.push(base.join("s.lnk"));
        for f in &want {
            std::fs::write(f, "x").unwrap();
        }
        want.push(base.join("d"));
        std::fs::create_dir(want.last().unwrap()).unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let ids: Vec<_> = want
                .iter()
                .map(|p| {
                    let wide: Vec<u16> = p.as_os_str().encode_wide().chain(Some(0)).collect();
                    let mut id = std::ptr::null_mut();
                    SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut id, 0, None).unwrap();
                    id.cast_const()
                })
                .collect();
            let items = SHCreateShellItemArrayFromIDLists(&ids).unwrap();
            assert_eq!(paths(&items).unwrap(), want);
            for id in ids {
                CoTaskMemFree(Some(id.cast()));
            }
        }
    }
}
