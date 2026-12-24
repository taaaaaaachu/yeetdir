//! リンクをたどらない並列削除と、削除してはいけないパスの判定。

use indicatif::ProgressBar;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{self, FileType};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub type Errors = Mutex<Vec<(PathBuf, io::Error)>>;

/// 進捗バーと、全体の件数の 2 つの見積もり。
/// 全体の件数は「削除側が見つけた数」と「数える専用スレッドの数」の大きい方にする
/// (足すと二重に数えてしまうため)。
pub struct Progress {
    pub bar: ProgressBar,
    found: AtomicU64,
    counted: AtomicU64,
}

impl Progress {
    pub fn new(bar: ProgressBar) -> Self {
        Progress {
            bar,
            found: AtomicU64::new(0),
            counted: AtomicU64::new(0),
        }
    }

    fn found(&self, n: u64) {
        self.found.fetch_add(n, Ordering::Relaxed);
        self.update_length();
    }

    fn update_length(&self) {
        let len = self
            .found
            .load(Ordering::Relaxed)
            .max(self.counted.load(Ordering::Relaxed));
        // 別スレッドが小さい値で上書きしても、次の更新で直る
        if self.bar.length().is_none_or(|l| l < len) {
            self.bar.set_length(len);
        }
    }
}

/// `root` の下を件数だけ数える(削除と並行して走らせる)。`stop` が立ったら途中でやめる。
/// 幅優先なので、深さ優先で進む削除側より先に、浅い所から全体を見渡せる。
/// 削除側が先に消したフォルダは読めないが、その分は削除側が見つけているので問題ない。
pub fn count_tree(root: &Path, progress: &Progress, stop: &AtomicBool) {
    let mut queue = std::collections::VecDeque::from([root.to_path_buf()]);
    while let Some(dir) = queue.pop_front() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut n = 0;
        for e in rd.filter_map(|e| e.ok()) {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            n += 1;
            if e.file_type().is_ok_and(|ft| ft.is_dir()) {
                queue.push_back(e.path());
            }
        }
        progress.counted.fetch_add(n, Ordering::Relaxed);
        progress.update_length();
    }
}

/// ボリュームとファイルの番号。別の経路(共有など)で開いても、同じ実体なら一致する。
type FileId = (u64, u64);

/// 検査を通った削除対象。`path` は正規化した絶対パス(`\\?\` 形式)。
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub path: PathBuf,
    pub is_dir: bool,
    /// 確認のあとで同名の別物に替わったことを見抜くためのもの。
    pub id: Option<FileId>,
}

/// 削除させない場所。
pub struct Protected {
    exact: Vec<PathBuf>,
    subtree: Vec<PathBuf>,
    /// `exact` と `subtree`、およびそれらの祖先。
    self_or_ancestor_ids: HashSet<FileId>,
    subtree_ids: HashSet<FileId>,
    /// 各ユーザーのプロファイルが並ぶフォルダ(`C:\Users`)。
    users_id: Option<FileId>,
}

impl Protected {
    fn new(exact: Vec<PathBuf>, subtree: Vec<PathBuf>, users: Option<&Path>) -> Self {
        let id = |p: &Path| file_id(p).ok().flatten();
        Protected {
            self_or_ancestor_ids: exact
                .iter()
                .chain(&subtree)
                .flat_map(|p| p.ancestors())
                .collect::<HashSet<_>>()
                .into_iter()
                .filter_map(id)
                .collect(),
            subtree_ids: subtree.iter().filter_map(|p| id(p)).collect(),
            users_id: users.and_then(id),
            exact,
            subtree,
        }
    }
}

/// 実体の番号を返す。番号を持たないファイルシステムでは `None`。リンクはたどらない。
#[cfg(windows)]
fn file_id(path: &Path) -> io::Result<Option<FileId>> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    Ok((index != 0).then_some((u64::from(info.dwVolumeSerialNumber), index)))
}

#[cfg(not(windows))]
fn file_id(path: &Path) -> io::Result<Option<FileId>> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path).map(|m| Some((m.dev(), m.ino())))
}

/// 削除対象として指定されたパスを検査する。
/// リンク・保護対象のフォルダ(とその祖先)・システムが使うファイルは拒否する。
pub fn check_target(path: &Path, protected: &Protected) -> Result<Target, String> {
    check_target_cached(path, protected, &mut SubtreeCache::new())
}

/// 親フォルダが `subtree` の中にあるかどうか。同じフォルダの項目を大量に調べるときに使い回す。
pub type SubtreeCache = HashMap<PathBuf, bool>;

/// `check_target` と同じ。`cache` は確認前の検査だけで使い、消す直前の検査には使わないこと。
pub fn check_target_cached(
    path: &Path,
    protected: &Protected,
    cache: &mut SubtreeCache,
) -> Result<Target, String> {
    if has_ambiguous_name(path) {
        return Err(
            r"名前の末尾がドットか空白だと別の項目を指すことがあるため、対象外です(\\?\ で始まる絶対パスなら指定できます)"
                .into(),
        );
    }
    let meta = fs::symlink_metadata(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => "そのパスはありません".to_string(),
        _ => format!("パスを確認できませんでした({e})"),
    })?;
    if meta.file_type().is_symlink() {
        return Err("リンク(ジャンクション/シンボリックリンク)は対象外です".into());
    }
    if !meta.is_dir() && !meta.is_file() {
        return Err("ファイルかフォルダを指定してください".into());
    }
    let canon = fs::canonicalize(path).map_err(|e| format!("パスを解決できませんでした({e})"))?;
    if let Some(p) = protected_hit(&canon, &protected.exact, &protected.subtree) {
        return Err(format!(
            "保護対象のフォルダ({})を含むため削除できません",
            display(&p)
        ));
    }
    let id = file_id(&canon).map_err(|e| format!("パスを確認できませんでした({e})"))?;
    if is_protected_id(&canon, id, protected, cache) {
        return Err("保護対象のフォルダと同じ場所を指すため削除できません".into());
    }
    if meta.is_file()
        && is_hidden_or_system(&meta)
        && in_root_or_profile(&canon, protected.users_id)
    {
        return Err("システムやユーザー設定のファイルなので削除できません".into());
    }
    Ok(Target {
        path: canon,
        is_dir: meta.is_dir(),
        id,
    })
}

/// `\\localhost\C$` のような別の経路で保護対象を指していないか、実体の番号で調べる。
fn is_protected_id(
    canon: &Path,
    id: Option<FileId>,
    protected: &Protected,
    cache: &mut SubtreeCache,
) -> bool {
    if id.is_some_and(|id| protected.self_or_ancestor_ids.contains(&id)) {
        return true;
    }
    let Some(parent) = canon.parent() else {
        return false;
    };
    if let Some(&hit) = cache.get(parent) {
        return hit;
    }
    let hit = parent
        .ancestors()
        .filter_map(|p| file_id(p).ok().flatten())
        .any(|id| protected.subtree_ids.contains(&id));
    cache.insert(parent.to_path_buf(), hit);
    hit
}

/// Windows が末尾のドットや空白を落として、別の名前として扱いうるパスか。
fn has_ambiguous_name(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    let verbatim = matches!(
        path.components().next(),
        Some(Component::Prefix(p)) if matches!(
            p.kind(),
            Prefix::Verbatim(_) | Prefix::VerbatimUNC(..) | Prefix::VerbatimDisk(_)
        )
    );
    cfg!(windows)
        && !verbatim
        && components
            .any(|c| matches!(c, Component::Normal(n) if n.to_string_lossy().ends_with(['.', ' '])))
}

/// エクスプローラーは `foo.` を選んでも `foo` というパスを渡す。
/// 渡されたパスの各階層に、末尾のドットや空白だけが違う項目が並んでいないかを調べる。
#[derive(Default)]
pub struct Lookalikes {
    /// フォルダごとの、末尾にドットか空白が付いた項目の名前(末尾を除いた小文字)。
    seen: HashMap<PathBuf, HashSet<String>>,
}

impl Lookalikes {
    pub fn has(&mut self, path: &Path) -> bool {
        let Ok(path) = std::path::absolute(path) else {
            return true;
        };
        path.ancestors().any(|p| {
            let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else {
                return false;
            };
            self.seen
                .entry(dir.to_path_buf())
                .or_insert_with(|| ambiguous_names(dir))
                .contains(&name.to_string_lossy().to_lowercase())
        })
    }
}

fn ambiguous_names(dir: &Path) -> HashSet<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return HashSet::new();
    };
    rd.filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let trimmed = name.trim_end_matches(['.', ' ']);
            (trimmed.len() < name.len()).then(|| trimmed.to_string())
        })
        .collect()
}

/// 重複と、ほかの対象フォルダの中にあるものを除く。
pub fn without_nested(targets: Vec<Target>) -> Vec<Target> {
    let dirs: HashSet<PathBuf> = targets
        .iter()
        .filter(|t| t.is_dir)
        .map(|t| t.path.clone())
        .collect();
    let mut seen = HashSet::new();
    targets
        .into_iter()
        .filter(|t| !t.path.ancestors().skip(1).any(|p| dirs.contains(p)))
        .filter(|t| seen.insert(t.path.clone()))
        .collect()
}

fn is_hidden_or_system(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        meta.file_attributes() & (HIDDEN | SYSTEM) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// ドライブ/共有のルートか、だれかのプロファイルの直下にあるか。
fn in_root_or_profile(file: &Path, users_id: Option<FileId>) -> bool {
    match file.parent().and_then(Path::parent) {
        None => true,
        Some(p) => users_id.is_some() && file_id(p).ok().flatten() == users_id,
    }
}

/// 次のどれかに当たれば、当たった保護対象を返す。
/// - ドライブ/共有のルート
/// - `exact` のどれかそのもの、またはその祖先
/// - `subtree` のどれかそのもの、その祖先、またはその子孫
pub fn protected_hit(target: &Path, exact: &[PathBuf], subtree: &[PathBuf]) -> Option<PathBuf> {
    if target.parent().is_none() {
        return Some(target.to_path_buf());
    }
    exact
        .iter()
        .chain(subtree)
        .find(|p| p.starts_with(target))
        .or_else(|| subtree.iter().find(|p| target.starts_with(p)))
        .cloned()
}

/// 保護対象を環境変数から作る。
// ponytail: Known Folder は既定の名前で決め打ち。D: などへリダイレクトしている環境では
// SHGetKnownFolderPath で引くようにする。
pub fn protected_dirs() -> Protected {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut exact: Vec<PathBuf> = [
        "USERPROFILE",
        "HOME",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
        "APPDATA",
        "LOCALAPPDATA",
        "OneDrive",
        "PUBLIC",
    ]
    .iter()
    .filter_map(|k| env(k))
    .collect();
    if let Some(home) = env("USERPROFILE") {
        for name in [
            "Desktop",
            "Documents",
            "Downloads",
            "Pictures",
            "Music",
            "Videos",
        ] {
            exact.push(home.join(name));
        }
        // ほかのユーザーのプロファイル(Public / Default も含む)
        if let Some(Ok(rd)) = home.parent().map(fs::read_dir) {
            exact.extend(rd.filter_map(|e| e.ok()).map(|e| e.path()));
        }
    }
    let subtree: Vec<PathBuf> = ["SystemRoot", "windir"]
        .iter()
        .filter_map(|k| env(k))
        .collect();
    if cfg!(windows) && (subtree.is_empty() || env("USERPROFILE").is_none()) {
        eprintln!("警告: SystemRoot / USERPROFILE が取れないため、保護対象の判定が不完全です。");
    }
    let canon = |v: Vec<PathBuf>| {
        v.into_iter()
            .filter_map(|p| fs::canonicalize(p).ok())
            .collect()
    };
    let users = env("USERPROFILE")
        .and_then(|p| fs::canonicalize(p).ok())
        .and_then(|p| p.parent().map(Path::to_path_buf));
    Protected::new(canon(exact), canon(subtree), users.as_deref())
}

/// 表示用に `\\?\` / `\\?\UNC\` を外し、表示を偽装できる文字を `\u{...}` にする。
pub fn display(p: &Path) -> String {
    let s = p.to_string_lossy();
    let s = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
    };
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if is_deceptive(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// 制御文字、書字方向を変える文字、幅のない文字か。
fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        )
}

/// `dir` の中身を並列で消す(`dir` 自体は残す)。全部消せたら `true`。
/// リンクはたどらず、リンク自体だけを消す。失敗は `errors` に積む。
/// 子が消せなかったフォルダは削除を試みない(「空ではありません」の連鎖を出さないため)。
// ponytail: パス基準の削除なので、列挙後に途中のフォルダをリンクへ差し替えられると木の外を消せる(TOCTOU)。
// 他人が書き込めるフォルダを管理者権限で消す用途が出たら、ハンドル相対の削除にする。
pub fn remove_contents(dir: &Path, pb: Option<&Progress>, errors: &Errors) -> bool {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) => {
            push(errors, dir, e);
            return false;
        }
    };
    let mut ok = true;
    let mut items = Vec::new();
    for entry in entries {
        match entry.and_then(|e| Ok((e.path(), e.file_type()?))) {
            Ok(x) => items.push(x),
            Err(e) => {
                push(errors, dir, e);
                ok = false;
            }
        }
    }
    // 見つけた分を全体の件数に反映する
    if let Some(pb) = pb {
        pb.found(items.len() as u64);
    }
    let all = items
        .par_iter()
        .map(|(path, ft)| remove_entry(path, *ft, pb, errors))
        .reduce(|| true, |a, b| a && b);
    ok && all
}

/// 空のフォルダ(リンクではないこと)を消す。一時的な失敗はリトライし、
/// 読み取り専用属性で拒否されたら属性を外してやり直す。
pub fn remove_dir(path: &Path) -> io::Result<()> {
    retry(|| clear_readonly_on_denied(path, || fs::remove_dir(path)))
}

/// 普通のファイルを消す。リトライと読み取り専用の扱いは `remove_dir` と同じ。
pub fn remove_file(path: &Path) -> io::Result<()> {
    retry(|| clear_readonly_on_denied(path, || fs::remove_file(path)))
}

fn remove_entry(path: &Path, ft: FileType, pb: Option<&Progress>, errors: &Errors) -> bool {
    // FileType はリンクをたどらないので、リンクの is_dir() は false になる
    let result = if ft.is_dir() {
        if !remove_contents(path, pb, errors) {
            return false;
        }
        remove_dir(path)
    } else {
        retry(|| remove_link_or_file(path, ft))
    };
    match result {
        Ok(()) => {
            if let Some(pb) = pb {
                pb.bar.inc(1);
            }
            true
        }
        Err(e) => {
            push(errors, path, e);
            false
        }
    }
}

fn remove_link_or_file(path: &Path, ft: FileType) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        // フォルダへのシンボリックリンクとジャンクションは remove_dir でリンクだけ消える
        if ft.is_symlink_dir() {
            return clear_readonly_on_denied(path, || fs::remove_dir(path));
        }
    }
    let _ = ft;
    clear_readonly_on_denied(path, || fs::remove_file(path))
}

/// アクセス拒否のとき、読み取り専用属性が付いていれば外して 1 回だけやり直す。
fn clear_readonly_on_denied(path: &Path, f: impl Fn() -> io::Result<()>) -> io::Result<()> {
    match f() {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let readonly = fs::symlink_metadata(path).is_ok_and(|m| m.permissions().readonly());
            if !readonly {
                return Err(e);
            }
            clear_readonly(path)?;
            f()
        }
        r => r,
    }
}

/// 読み取り専用属性を外す。リンクならリンク自体の属性だけを変え、リンク先には触らない。
#[cfg(windows)]
fn clear_readonly(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, SetFileInformationByHandle, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES,
    };
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let attributes = file.metadata()?.file_attributes() & !FILE_ATTRIBUTE_READONLY;
    // 0 の項目は「変更しない」の意味になる
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    info.FileAttributes = if attributes == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        attributes
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn clear_readonly(_: &Path) -> io::Result<()> {
    Ok(())
}

/// 共有違反と「空でない」(削除保留の残り)は少し待って 3 回まで、アクセス拒否は 1 回だけやり直す。
/// 既に無いものは成功扱い。ただし `NotFound` には、共有の切断や親フォルダの移動でパスが見えなくなった場合も
/// 含まれるので、項目そのものが無いときだけに限る。
// ponytail: 握っているプロセス名は出さない。必要になったら Restart Manager API で調べる。
fn retry(mut f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let mut wait = 50;
    let mut denied_retried = false;
    loop {
        match f() {
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => return Ok(()),
            Err(e)
                if wait <= 200
                    && (e.kind() == io::ErrorKind::DirectoryNotEmpty
                        || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)) => {}
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && !denied_retried => {
                denied_retried = true;
            }
            r => return r,
        }
        std::thread::sleep(Duration::from_millis(wait));
        wait *= 2;
    }
}

fn push(errors: &Errors, path: &Path, e: io::Error) {
    errors.lock().unwrap().push((path.to_path_buf(), e));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// テスト用の一時フォルダ(drop で消える)。
    pub(crate) struct TempDir(pub PathBuf);
    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "yeetdir-test-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(fs::canonicalize(&p).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(dir: &Path) -> (bool, Vec<(PathBuf, io::Error)>) {
        let errors = Errors::default();
        let ok = remove_contents(dir, None, &errors);
        (ok, errors.into_inner().unwrap())
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) {
        let st = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
    }

    #[test]
    fn removes_nested_tree_and_keeps_root() {
        let t = TempDir::new("nested");
        fs::create_dir_all(t.0.join("a/b/c")).unwrap();
        fs::write(t.0.join("a/b/c/f.txt"), "x").unwrap();
        fs::write(t.0.join("top.txt"), "x").unwrap();
        let (ok, errs) = run(&t.0);
        assert!(ok, "{errs:?}");
        assert!(t.0.exists());
        assert_eq!(fs::read_dir(&t.0).unwrap().count(), 0);
    }

    #[test]
    fn progress_length_grows_with_discovered_entries() {
        let t = TempDir::new("progress");
        fs::create_dir_all(t.0.join("a/b")).unwrap();
        fs::write(t.0.join("a/b/f1"), "x").unwrap();
        fs::write(t.0.join("a/f2"), "x").unwrap();
        fs::write(t.0.join("f3"), "x").unwrap();
        let hidden = || {
            Progress::new(ProgressBar::with_draw_target(
                Some(0),
                indicatif::ProgressDrawTarget::hidden(),
            ))
        };

        // 数える専用スレッドは、消さずに全体(a, a/b, a/b/f1, a/f2, f3)を数える
        let counted = hidden();
        count_tree(&t.0, &counted, &AtomicBool::new(false));
        assert_eq!(counted.bar.length(), Some(5));

        // 停止の合図が立っていれば何も数えない
        let stopped = hidden();
        count_tree(&t.0, &stopped, &AtomicBool::new(true));
        assert_eq!(stopped.bar.length(), Some(0));

        // 削除側が見つけた数と大きい方が全体になる(二重に数えない)
        let pb = hidden();
        pb.counted.store(5, Ordering::Relaxed);
        let errors = Errors::default();
        assert!(remove_contents(&t.0, Some(&pb), &errors));
        assert_eq!(pb.bar.length(), Some(5));
        assert_eq!(pb.bar.position(), 5);
    }

    #[test]
    fn removes_readonly_file() {
        let t = TempDir::new("ro");
        let f = t.0.join("ro.txt");
        fs::write(&f, "x").unwrap();
        let mut perm = fs::metadata(&f).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&f, perm).unwrap();
        let (ok, errs) = run(&t.0);
        assert!(ok, "{errs:?}");
        assert!(!f.exists());
    }

    #[cfg(windows)]
    #[test]
    fn removes_trailing_dot_name_via_canonical_root() {
        let t = TempDir::new("dot");
        let root = check(&t.0).unwrap().path;
        fs::write(root.join("foo."), "x").unwrap();
        let (ok, errs) = run(&root);
        assert!(ok, "{errs:?}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn junction_inside_tree_removes_only_link() {
        let t = TempDir::new("junc-in");
        let outside = t.0.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "x").unwrap();
        let root = t.0.join("root");
        fs::create_dir(&root).unwrap();
        junction(&root.join("link"), &outside);
        let (ok, errs) = run(&root);
        assert!(ok, "{errs:?}");
        assert!(!root.join("link").exists());
        assert!(outside.join("keep.txt").exists());
    }

    #[cfg(windows)]
    #[test]
    fn check_target_rejects_junction() {
        let t = TempDir::new("junc-root");
        let target = t.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep.txt"), "x").unwrap();
        junction(&t.0.join("link"), &target);
        assert!(check(&t.0.join("link")).unwrap_err().contains("リンク"));
        assert!(target.join("keep.txt").exists());
    }

    #[test]
    fn check_target_accepts_file_and_dir_but_not_missing() {
        let t = TempDir::new("check");
        assert!(check(&t.0.join("nope")).is_err());
        fs::write(t.0.join("f"), "x").unwrap();
        assert!(!check(&t.0.join("f")).unwrap().is_dir);
        assert!(check(&t.0).unwrap().is_dir);
    }

    fn check(p: &Path) -> Result<Target, String> {
        check_target(p, &protected_dirs())
    }

    #[test]
    fn in_root_or_profile_matches_direct_children_only() {
        let t = TempDir::new("profile");
        let deep = t.0.join("me").join("work");
        fs::create_dir_all(&deep).unwrap();
        let users = file_id(&t.0).unwrap();
        assert!(users.is_some());
        assert!(in_root_or_profile(Path::new(r"C:\pagefile.sys"), users));
        assert!(in_root_or_profile(&t.0.join("me").join("a"), users));
        assert!(!in_root_or_profile(&deep.join("a"), users));
        assert!(!in_root_or_profile(&t.0.join("me").join("a"), None));
    }

    #[cfg(windows)]
    #[test]
    fn ambiguous_names_are_rejected_unless_verbatim() {
        for p in [r"C:\a\foo.", r"C:\a\foo ", r"C:\p.\in", r"a \b", r"..."] {
            assert!(has_ambiguous_name(Path::new(p)), "{p}");
        }
        for p in [
            r"C:\a\foo",
            r".\foo",
            r"..\foo",
            ".",
            r"\\?\C:\a\foo.",
            r"C:\a.b\c d",
        ] {
            assert!(!has_ambiguous_name(Path::new(p)), "{p}");
        }
        let t = TempDir::new("ambiguous");
        for n in ["foo", "foo."] {
            fs::write(t.0.join(n), "x").unwrap();
        }
        let dotted = PathBuf::from(display(&t.0)).join("foo.");
        assert!(check(&dotted).is_err());
        let target = check(&t.0.join("foo.")).unwrap();
        remove_file(&target.path).unwrap();
        assert!(t.0.join("foo").exists());
        assert!(!t.0.join("foo.").exists());
    }

    #[cfg(windows)]
    #[test]
    fn lookalikes_are_found_at_any_level() {
        let t = TempDir::new("lookalike");
        for d in ["p", "p.", "q"] {
            fs::create_dir(t.0.join(d)).unwrap();
            fs::write(t.0.join(d).join("in"), "x").unwrap();
        }
        for f in ["Foo", "foo. ", "bar"] {
            fs::write(t.0.join(f), "x").unwrap();
        }
        let base = PathBuf::from(display(&t.0));
        let mut l = Lookalikes::default();
        assert!(l.has(&base.join("Foo")));
        assert!(l.has(&base.join("p").join("in")));
        assert!(!l.has(&base.join("bar")));
        assert!(!l.has(&base.join("q").join("in")));
    }

    #[test]
    fn replaced_item_with_same_name_is_not_equal() {
        let t = TempDir::new("swap");
        let (d, other) = (t.0.join("d"), t.0.join("other"));
        fs::create_dir(&d).unwrap();
        fs::create_dir(&other).unwrap();
        let before = check(&d).unwrap();
        assert_eq!(check(&d).unwrap(), before);
        fs::rename(&d, t.0.join("old")).unwrap();
        fs::rename(&other, &d).unwrap();
        assert_ne!(check(&d).unwrap(), before);
    }

    #[cfg(windows)]
    #[test]
    fn protected_dirs_are_rejected_via_admin_share() {
        let unc = |p: &str| PathBuf::from(format!(r"\\localhost\{}", p.replacen(':', "$", 1)));
        let home = std::env::var("USERPROFILE").unwrap();
        let root = std::env::var("SystemRoot").unwrap();
        if fs::metadata(unc(&root)).is_err() {
            eprintln!("管理共有を開けないため省略");
            return;
        }
        let users = Path::new(&home).parent().unwrap().to_str().unwrap();
        for p in [&home, &root, users, &format!(r"{root}\System32")] {
            assert!(check(&unc(p)).is_err(), "{p}");
        }
        let hive = unc(&format!(r"{home}\NTUSER.DAT"));
        assert!(check(&hive).is_err());
        let t = TempDir::new("share");
        assert!(check(&unc(&display(&t.0))).is_ok());
    }

    #[test]
    fn subtree_is_detected_by_id_with_and_without_cache() {
        let t = TempDir::new("subtree-id");
        let (sys, other) = (t.0.join("sys"), t.0.join("other"));
        for d in [&sys, &other] {
            fs::create_dir_all(d.join("sub")).unwrap();
            for f in ["a", "b"] {
                fs::write(d.join("sub").join(f), "x").unwrap();
            }
        }
        // 文字列では一致しないよう、番号だけを登録する
        let mut protected = Protected::new(vec![], vec![], None);
        protected
            .subtree_ids
            .insert(file_id(&sys).unwrap().unwrap());
        let mut cache = SubtreeCache::new();
        for f in ["a", "b"] {
            let (inside, outside) = (sys.join("sub").join(f), other.join("sub").join(f));
            assert!(check_target(&inside, &protected).is_err());
            assert!(check_target(&outside, &protected).is_ok());
            assert!(check_target_cached(&inside, &protected, &mut cache).is_err());
            assert!(check_target_cached(&outside, &protected, &mut cache).is_ok());
        }
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn without_nested_drops_duplicates_and_descendants() {
        let target = |p: &str, is_dir| Target {
            path: p.into(),
            is_dir,
            id: None,
        };
        let a = target("/r/a", true);
        let kept = without_nested(vec![
            target("/r/a/b", true),
            a.clone(),
            target("/r/a/b/f", false),
            a.clone(),
            target("/r/ab", false),
        ]);
        assert_eq!(kept, [a, target("/r/ab", false)]);
    }

    #[test]
    fn display_escapes_deceptive_characters() {
        assert_eq!(
            display(Path::new("a\u{202e}txt.exe\u{9b}2J\u{200b}")),
            r"a\u{202e}txt.exe\u{9b}2J\u{200b}"
        );
        assert_eq!(display(Path::new("対象 é.txt")), "対象 é.txt");
    }

    #[cfg(windows)]
    #[test]
    fn hidden_file_is_rejected_only_directly_under_profile() {
        let t = TempDir::new("hidden");
        let f = t.0.join("me").join("h.dat");
        fs::create_dir(f.parent().unwrap()).unwrap();
        fs::write(&f, "x").unwrap();
        let mut protected = protected_dirs();
        protected.users_id = file_id(&t.0).unwrap();
        assert!(check_target(&f, &protected).is_ok());
        let st = std::process::Command::new("attrib")
            .arg("+h")
            .arg(&f)
            .status()
            .unwrap();
        assert!(st.success());
        assert!(check_target(&f, &protected).is_err());
        assert!(check(&f).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn real_user_registry_and_system_file_are_rejected() {
        let hive = PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("NTUSER.DAT");
        if hive.exists() {
            assert!(check(&hive).is_err());
        }
        let ini = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("win.ini");
        if ini.exists() {
            assert!(check(&ini).is_err());
        }
    }

    #[test]
    fn remove_file_deletes_readonly_file() {
        let t = TempDir::new("rofile");
        let f = t.0.join("ro.txt");
        fs::write(&f, "x").unwrap();
        let mut perm = fs::metadata(&f).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&f, perm).unwrap();
        remove_file(&f).unwrap();
        assert!(!f.exists());
    }

    #[test]
    fn protected_hit_blocks_roots_ancestors_and_system_subtree() {
        let home = PathBuf::from(r"C:\Users\me");
        let win = PathBuf::from(r"C:\Windows");
        let (ex, sub) = (vec![home.clone()], vec![win.clone()]);
        let hit = |p: &str| protected_hit(Path::new(p), &ex, &sub);
        assert_eq!(hit(r"C:\"), Some(PathBuf::from(r"C:\")));
        assert_eq!(hit(r"C:\Users"), Some(home.clone()));
        assert_eq!(hit(r"C:\Users\me"), Some(home.clone()));
        assert_eq!(hit(r"C:\Users\me\work"), None);
        assert_eq!(hit(r"C:\Users\meow"), None);
        assert_eq!(hit(r"C:\Windows"), Some(win.clone()));
        assert_eq!(hit(r"C:\Windows\System32"), Some(win.clone()));
        assert_eq!(hit(r"C:\WindowsApps"), None);
    }

    #[cfg(windows)]
    #[test]
    fn real_protected_dirs_are_rejected() {
        for k in ["USERPROFILE", "SystemRoot"] {
            let p = PathBuf::from(std::env::var_os(k).unwrap());
            assert!(check(&p).is_err(), "{k}");
        }
        let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        assert!(check(&sys32).is_err());
        let docs = PathBuf::from(std::env::var_os("USERPROFILE").unwrap()).join("Documents");
        if docs.exists() {
            assert!(check(&docs).is_err());
        }
    }

    #[test]
    fn removes_readonly_dir() {
        let t = TempDir::new("rodir");
        let d = t.0.join("ro");
        fs::create_dir(&d).unwrap();
        let mut perm = fs::metadata(&d).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&d, perm).unwrap();
        let (ok, errs) = run(&t.0);
        assert!(ok, "{errs:?}");
        assert!(!d.exists());
    }

    #[cfg(windows)]
    #[test]
    fn removes_tree_deeper_than_max_path() {
        let t = TempDir::new("long");
        let root = check(&t.0).unwrap().path;
        let mut deep = root.clone();
        for _ in 0..30 {
            deep.push("a_fairly_long_directory_name");
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f.txt"), "x").unwrap();
        assert!(deep.as_os_str().len() > 800);
        let (ok, errs) = run(&root);
        assert!(ok, "{errs:?}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn unreadable_subdir_is_reported_and_parent_kept() {
        let t = TempDir::new("denied");
        let sub = t.0.join("locked");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("f"), "x").unwrap();
        let user = std::env::var("USERNAME").unwrap();
        let icacls = |args: &[&str]| {
            std::process::Command::new("icacls")
                .arg(&sub)
                .args(args)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
        };
        assert!(icacls(&["/deny", &format!("{user}:(RD)")]).success());
        let (ok, errs) = run(&t.0);
        icacls(&["/remove:d", &user]);
        assert!(!ok);
        assert!(errs.iter().any(|(p, _)| p == &sub), "{errs:?}");
        assert!(sub.join("f").exists());
    }

    #[test]
    fn display_strips_verbatim_prefix() {
        assert_eq!(display(Path::new(r"\\?\C:\a\b")), r"C:\a\b");
        assert_eq!(display(Path::new(r"\\?\UNC\srv\share\x")), r"\\srv\share\x");
        assert_eq!(display(Path::new(r"C:\a")), r"C:\a");
    }

    #[cfg(windows)]
    #[test]
    fn vanished_parent_is_reported_as_failure() {
        // パスなし、ネットワークパスなし、共有名なし
        for code in [3, 53, 67] {
            assert!(
                retry(|| Err(io::Error::from_raw_os_error(code))).is_err(),
                "{code}"
            );
        }
        let t = TempDir::new("vanished");
        let d = t.0.join("d");
        fs::create_dir(&d).unwrap();
        assert!(remove_file(&d.join("gone")).is_ok()); // その項目だけが無い
        fs::rename(&d, t.0.join("moved")).unwrap();
        assert!(remove_file(&d.join("f")).is_err());
        assert!(remove_dir(&d.join("sub")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn readonly_junction_is_removed_and_target_keeps_attribute() {
        let t = TempDir::new("rojunc");
        let (tree, target) = (t.0.join("tree"), t.0.join("target"));
        fs::create_dir(&tree).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), "x").unwrap();
        let run_cmd = |program: &str, args: &[&str], paths: &[&Path]| {
            let st = std::process::Command::new(program)
                .args(args)
                .args(paths.iter().map(|p| display(p)))
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(st.success());
        };
        let link = tree.join("link");
        run_cmd("cmd", &["/c", "mklink", "/J"], &[&link, &target]);
        run_cmd("attrib", &["+r"], &[&target]);
        run_cmd("attrib", &["+r", "/l"], &[&link]);
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .permissions()
            .readonly());

        let (ok, errs) = run(&tree);
        assert!(ok, "{errs:?}");
        assert_eq!(fs::read_dir(&tree).unwrap().count(), 0);
        assert!(target.join("keep").exists());
        assert!(fs::metadata(&target).unwrap().permissions().readonly());
    }

    #[test]
    fn retry_treats_not_found_as_success_and_retries_transient() {
        assert!(retry(|| Err(io::Error::from_raw_os_error(2))).is_ok());
        let mut n = 0;
        let r = retry(|| {
            n += 1;
            if n < 3 {
                Err(io::Error::from_raw_os_error(32))
            } else {
                Ok(())
            }
        });
        assert!(r.is_ok());
        assert_eq!(n, 3);
        let mut m = 0;
        let r = retry(|| {
            m += 1;
            Err(io::ErrorKind::InvalidInput.into())
        });
        assert!(r.is_err());
        assert_eq!(m, 1);
    }
}
