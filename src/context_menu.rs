//! エクスプローラーの「ファイルやフォルダを右クリック」メニュー（現在ユーザー向けレジストリ）の登録と解除。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

// `.lnk` を対象外にしたり `*` と `Directory` に分けたりすると、`.lnk` でリンク先のパスが渡ってしまう。
const REG_PATH: &str = r"Software\Classes\AllFilesystemObjects\shell\Yeetdir";
/// フォルダだけを対象にする旧形式の登録先。
const OLD_REG_PATH: &str = r"Software\Classes\Directory\shell\Yeetdir";
const CLSID_PATH: &str = r"Software\Classes\CLSID";
const MENU_LABEL: &str = "yeetdir で削除…";

pub fn install() -> io::Result<()> {
    #[cfg(windows)]
    {
        install_windows()
    }
    #[cfg(not(windows))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "この機能は Windows 専用です",
        ))
    }
}

pub fn uninstall() -> io::Result<()> {
    #[cfg(windows)]
    {
        uninstall_windows()
    }
    #[cfg(not(windows))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "この機能は Windows 専用です",
        ))
    }
}

#[cfg(windows)]
fn install_windows() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    register(&hkcu, &exe.to_string_lossy())?;

    // 以前のバージョンが残したファイルを片付ける。残っても動作に影響はない
    let _ = remove_own_files(&data_dir());
    Ok(())
}

/// メニューより先に COM サーバーを登録し、途中で失敗しても動かないメニューを残さない。
#[cfg(windows)]
fn register(root: &winreg::RegKey, exe: &str) -> io::Result<()> {
    let clsid = crate::com_server::clsid_string();
    let (class, _) = root.create_subkey(format!(r"{CLSID_PATH}\{clsid}"))?;
    class.set_value("", &"yeetdir")?;
    let (server, _) = class.create_subkey("LocalServer32")?;
    server.set_value("", &server_command_line(exe))?;

    let (key, _) = root.create_subkey(REG_PATH)?;
    key.set_value("", &MENU_LABEL)?;
    key.set_value("Icon", &exe)?;
    key.set_value("MultiSelectModel", &"Player")?;
    let (cmd, _) = key.create_subkey("command")?;
    cmd.set_value("DelegateExecute", &clsid)?;
    ok_if_missing(cmd.delete_value(""))?;
    ok_if_missing(root.delete_subkey_all(OLD_REG_PATH))
}

#[cfg(windows)]
fn uninstall_windows() -> io::Result<()> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    unregister(&hkcu).and(remove_own_files(&data_dir()))
}

/// メニューの登録がなければ `NotFound` を返す。
#[cfg(windows)]
fn unregister(root: &winreg::RegKey) -> io::Result<()> {
    let menu = root.delete_subkey_all(REG_PATH);
    let old = root.delete_subkey_all(OLD_REG_PATH);
    let clsid = crate::com_server::clsid_string();
    let class = root.delete_subkey_all(format!(r"{CLSID_PATH}\{clsid}"));
    ok_if_missing(class)?;
    match (menu, old) {
        (Err(e), old) if e.kind() == io::ErrorKind::NotFound => old,
        (menu, old) => menu.and(ok_if_missing(old)),
    }
}

fn ok_if_missing(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// 以前のバージョンの yeetdir が作ったファイルだけを消し、空になったフォルダを片付ける。
/// 同じフォルダに置かれた exe などには触らない。
fn remove_own_files(data: &Path) -> io::Result<()> {
    let queue = data.join("context-menu-queue");
    if let Ok(rd) = fs::read_dir(&queue) {
        for e in rd.filter_map(|e| e.ok()) {
            let p = e.path();
            let ours = p.extension().is_some_and(|x| x == "path" || x == "tmp")
                || p.file_name().is_some_and(|n| n == "leader.lock");
            if ours {
                ok_if_missing(fs::remove_file(&p))?;
            }
        }
    }
    ok_if_missing(fs::remove_file(data.join("context-menu-run.ps1")))?;
    // 空でなければ残す(ユーザーのファイルがある)
    let _ = fs::remove_dir(&queue);
    let _ = fs::remove_dir(data);
    Ok(())
}

/// COM サーバーの起動コマンド。Windows が末尾に `-Embedding` を足す。
fn server_command_line(exe: &str) -> String {
    format!("\"{exe}\" context-menu-server")
}

fn data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("yeetdir")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delete::tests::TempDir;

    #[test]
    fn server_command_line_quotes_exe() {
        assert_eq!(
            server_command_line(r"C:\My Tools\yeetdir.exe"),
            r#""C:\My Tools\yeetdir.exe" context-menu-server"#
        );
    }

    #[cfg(windows)]
    #[test]
    fn register_replaces_old_command_and_unregister_removes_all() {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let base = format!(r"Software\yeetdir-test-{}", std::process::id());
        let (root, _) = hkcu.create_subkey(&base).unwrap();
        let command = format!(r"{REG_PATH}\command");
        for path in [REG_PATH, OLD_REG_PATH] {
            let (old, _) = root.create_subkey(format!(r"{path}\command")).unwrap();
            old.set_value("", &"old").unwrap();
        }

        register(&root, r"C:\a b\yeetdir.exe").unwrap();
        register(&root, r"C:\a b\yeetdir.exe").unwrap();

        assert!(root.open_subkey(OLD_REG_PATH).is_err());
        let clsid = crate::com_server::clsid_string();
        let cmd = root.open_subkey(&command).unwrap();
        assert_eq!(
            cmd.get_value::<String, _>("DelegateExecute").unwrap(),
            clsid
        );
        assert!(cmd.get_value::<String, _>("").is_err());
        let server = format!(r"{CLSID_PATH}\{clsid}\LocalServer32");
        let server = root.open_subkey(server).unwrap();
        assert_eq!(
            server.get_value::<String, _>("").unwrap(),
            server_command_line(r"C:\a b\yeetdir.exe")
        );

        unregister(&root).unwrap();
        assert!(root.open_subkey(REG_PATH).is_err());
        assert!(root.open_subkey(format!(r"{CLSID_PATH}\{clsid}")).is_err());
        assert_eq!(
            unregister(&root).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        root.create_subkey(OLD_REG_PATH).unwrap();
        unregister(&root).unwrap(); // 旧形式だけの登録も解除できる
        assert!(root.open_subkey(OLD_REG_PATH).is_err());
        hkcu.delete_subkey_all(&base).unwrap();
    }

    #[test]
    fn remove_own_files_keeps_foreign_files() {
        let t = TempDir::new("uninstall");
        let data = t.0.join("yeetdir");
        let queue = data.join("context-menu-queue");
        fs::create_dir_all(&queue).unwrap();
        for f in ["a.path", "b.tmp", "leader.lock"] {
            fs::write(queue.join(f), "").unwrap();
        }
        fs::write(data.join("context-menu-run.ps1"), "").unwrap();
        fs::write(data.join("yeetdir.exe"), "").unwrap();
        remove_own_files(&data).unwrap();
        assert!(!queue.exists());
        assert!(!data.join("context-menu-run.ps1").exists());
        assert!(data.join("yeetdir.exe").exists());

        fs::remove_file(data.join("yeetdir.exe")).unwrap();
        remove_own_files(&data).unwrap();
        assert!(!data.exists());
        remove_own_files(&data).unwrap(); // 何もなくても成功
    }
}
