use clap::{Args, Parser, Subcommand};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use rayon::prelude::*;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[cfg(windows)]
mod com_server;
mod context_menu;
mod delete;
mod launch;
mod update;

#[derive(Subcommand, Debug, Clone)]
enum MenuCmd {
    /// ファイルとフォルダの右クリックに「yeetdir で削除…」を追加
    InstallContextMenu,
    /// 右クリックの登録を削除
    UninstallContextMenu,
    /// GitHub Releases の最新バージョンに自分自身を置き換える
    SelfUpdate,
    /// v0.4.0 以前に登録した右クリックメニューから呼ばれる。再登録を案内するだけで、何も削除しない
    #[command(hide = true)]
    ContextMenuRun {
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        _paths: Vec<PathBuf>,
    },
    /// 右クリックメニューの COM サーバーとして、Windows から起動される
    #[cfg(windows)]
    #[command(hide = true)]
    ContextMenuServer {
        /// Windows が付ける `-Embedding`
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        com_args: Vec<String>,
    },
}

#[derive(Parser, Debug)]
#[command(
    name = "yeetdir",
    version,
    about = "ファイルと、フォルダの中身を並列で削除します（ゴミ箱には入りません）",
    args_conflicts_with_subcommands = true,
    after_help = "削除の前に対象を表示して確認します。確認なしで消すには --yes を付けてください。\n\
ジャンクション/シンボリックリンクはたどらず、リンク自体だけを消します。\n\
ドライブのルートやユーザーフォルダなどの保護対象と、その祖先は削除できません。\n\
\n\
Windows: エクスプローラーで yeetdir.exe にファイルやフォルダをドラッグすると、フォルダごと削除できます。\n\
コンテキストメニューへの登録: yeetdir install-context-menu で登録、uninstall-context-menu で解除。
最新バージョンへの更新: yeetdir self-update"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<MenuCmd>,
    #[command(flatten)]
    del: DeleteOptions,
}

#[derive(Args, Debug, Default)]
struct DeleteOptions {
    /// 削除対象のファイルやフォルダ（複数可）
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
    /// 中身が空になったあと、指定したディレクトリ自体も消す
    #[arg(short = 'r', long, conflicts_with = "contents_only")]
    remove_root: bool,
    /// エクスプローラー経由の起動でも、中身だけ消してルートフォルダは残す（ファイルには使えない）
    #[arg(long, conflicts_with = "remove_root")]
    contents_only: bool,
    /// 削除前の確認を省略する
    #[arg(short = 'y', long)]
    yes: bool,
    /// 失敗したとき、Enter キーが押されるまでウィンドウを閉じない
    #[arg(long)]
    pause: bool,
    /// 使うスレッド数。省略時は CPU の並列度に合わせる
    #[arg(short = 'j', long)]
    jobs: Option<usize>,
    /// 標準エラーがターミナル以外に渡されたときでも進捗を出す
    #[arg(short = 'p', long, conflicts_with = "no_progress")]
    progress: bool,
    /// 進捗を出さない
    #[arg(short = 'q', long, conflicts_with = "progress")]
    no_progress: bool,
    /// 右クリックメニューから渡されたパスか
    #[arg(skip)]
    from_menu: bool,
}

const OK: u8 = 0;
const FAILED: u8 = 1;
const USAGE: u8 = 2;
const ABORTED: u8 = 3;

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    let from_explorer = launch::launched_from_explorer();

    let code = match cli.command {
        Some(MenuCmd::InstallContextMenu) => {
            match context_menu::install() {
                Ok(()) => {
                    eprintln!("登録しました。エクスプローラーでファイルやフォルダを右クリックしてください。");
                    eprintln!(
                        "（Windows 11 では [その他のオプションを確認] の中に出ることがあります）"
                    );
                    eprintln!("実行ファイルを移動した際は、もう一度 install-context-menu を実行してください。");
                    OK
                }
                Err(e) => {
                    eprintln!("登録に失敗しました: {e}");
                    FAILED
                }
            }
        }
        Some(MenuCmd::UninstallContextMenu) => match context_menu::uninstall() {
            Ok(()) => {
                eprintln!("右クリックの登録を消しました。");
                OK
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("登録が見つかりませんでした（未登録か、すでに削除済み）。");
                OK
            }
            Err(e) => {
                eprintln!("登録の削除に失敗しました: {e}");
                FAILED
            }
        },
        Some(MenuCmd::SelfUpdate) => match update::run() {
            Ok(()) => OK,
            Err(e) => {
                eprintln!("更新に失敗しました: {e}");
                FAILED
            }
        },
        Some(MenuCmd::ContextMenuRun { .. }) => {
            eprintln!("右クリックメニューの登録が古いため、何も削除しませんでした。");
            eprintln!("次のコマンドで登録し直してください: yeetdir install-context-menu");
            // 選んだ数だけ起動されるので、Enter を待たずに閉じる
            if std::io::stderr().is_terminal() {
                std::thread::sleep(Duration::from_secs(10));
            }
            FAILED
        }
        #[cfg(windows)]
        Some(MenuCmd::ContextMenuServer { .. }) => match com_server::receive_selection() {
            Ok(paths) => run_menu_delete(paths),
            // 指示が来ないまま終わるときは、ウィンドウを残さない
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => FAILED,
            Err(e) => {
                eprintln!("右クリックからの起動に失敗しました: {e}");
                pause();
                FAILED
            }
        },
        None => run_delete(&cli.del, from_explorer),
    };
    std::process::ExitCode::from(code)
}

/// 右クリックで選ばれたものを、フォルダはフォルダごと削除する。
fn run_menu_delete(paths: Vec<PathBuf>) -> u8 {
    let del = DeleteOptions {
        paths,
        remove_root: true,
        pause: true,
        from_menu: true,
        ..Default::default()
    };
    run_delete(&del, false)
}

fn run_delete(del: &DeleteOptions, from_explorer: bool) -> u8 {
    let code = delete_flow(del, from_explorer);
    if (del.pause || from_explorer) && (code == FAILED || code == USAGE) {
        pause();
    }
    code
}

fn pause() {
    eprint!("Enter キーで閉じます…");
    let _ = std::io::stdin().lock().read_line(&mut String::new());
}

fn delete_flow(del: &DeleteOptions, from_explorer: bool) -> u8 {
    if del.paths.is_empty() {
        eprintln!("削除するファイルやフォルダの PATH を 1 つ以上指定するか、サブコマンドを使ってください。");
        eprintln!("例: yeetdir install-context-menu");
        return USAGE;
    }

    // 確認を省くときは、起動元の判定だけで削除範囲を広げない
    let remove_root = del.remove_root || (from_explorer && !del.yes && !del.contents_only);

    let mut any_fail = false;
    let protected = delete::protected_dirs();
    let mut targets = Vec::new();
    let mut lookalikes = delete::Lookalikes::default();
    let mut cache = delete::SubtreeCache::new();
    for p in &del.paths {
        if (from_explorer || del.from_menu) && lookalikes.has(p) {
            eprintln!(
                "末尾のドットや空白だけが違う名前の項目があり、どちらを選んだか判別できないため対象外です: {}",
                delete::display(p)
            );
            any_fail = true;
            continue;
        }
        match delete::check_target_cached(p, &protected, &mut cache) {
            Ok(t) if !t.is_dir && del.contents_only => {
                eprintln!(
                    "--contents-only はファイルには使えません: {}",
                    delete::display(p)
                );
                any_fail = true;
            }
            Ok(t) => targets.push(t),
            Err(msg) => {
                eprintln!("{msg}: {}", delete::display(p));
                any_fail = true;
            }
        }
    }
    if targets.is_empty() {
        return FAILED;
    }

    let mut targets = delete::without_nested(targets);
    // 影響の大きいフォルダが、確認の一覧で省略されにくいようにする
    targets.sort_by_key(|t| !t.is_dir);

    if !del.yes && !confirm(&targets, remove_root) {
        eprintln!("中止しました。");
        return ABORTED;
    }

    let threads = del
        .jobs
        .or_else(|| std::thread::available_parallelism().ok().map(|n| n.get()))
        .unwrap_or(4)
        .max(1);
    let pool = match new_pool(threads) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("スレッドプールを起動できませんでした: {e}");
            return FAILED;
        }
    };

    let use_progress = !del.no_progress && (del.progress || std::io::stderr().is_terminal());

    let new_progress = |message: String| {
        use_progress.then(|| {
            // 全体の件数は、削除と並行して数えながら増えていく
            let pb = ProgressBar::new(0);
            pb.set_style(
                ProgressStyle::with_template(
                    "{spinner:.green.bold} [{elapsed_precise}] [{bar:30.cyan/blue}] 削除 {human_pos} / {human_len} 件 {wide_msg}",
                )
                .unwrap()
                .progress_chars("=>-"),
            );
            if !std::io::stderr().is_terminal() {
                // 既定の出力先は端末でないと描画しないので、--progress のときは無条件に描く出力先にする
                pb.set_draw_target(ProgressDrawTarget::term_like(Box::new(
                    console::Term::stderr(),
                )));
            }
            pb.set_message(message);
            pb.enable_steady_tick(Duration::from_millis(80));
            delete::Progress::new(pb)
        })
    };
    // 確認を待つ間に差し替えられていないか、消す直前にもう一度見る
    let unchanged =
        |t: &delete::Target| delete::check_target(&t.path, &protected).as_ref() == Ok(t);

    let (dirs, files): (Vec<_>, Vec<_>) = targets.into_iter().partition(|t| t.is_dir);

    if !files.is_empty() {
        let shown = format!("ファイル {} 件", files.len());
        let pb = new_progress(shown.clone()).map(|p| p.bar);
        if let Some(pb) = &pb {
            pb.set_length(files.len() as u64);
        }
        let errors: Vec<_> = pool.install(|| {
            files
                .par_iter()
                .filter_map(|t| {
                    let result = if unchanged(t) {
                        delete::remove_file(&t.path)
                    } else {
                        Err(std::io::Error::other("確認のあとでファイルが変わりました"))
                    };
                    if let (Ok(()), Some(pb)) = (&result, &pb) {
                        pb.inc(1);
                    }
                    result.err().map(|e| (t.path.clone(), e))
                })
                .collect()
        });
        report(&shown, pb, &errors);
        any_fail |= !errors.is_empty();
    }

    for target in &dirs {
        let root = &target.path;
        let shown = delete::display(root);
        if !unchanged(target) {
            eprintln!("確認のあとでフォルダが変わったため、削除しませんでした: {shown}");
            any_fail = true;
            continue;
        }
        let pb = new_progress(shown.clone());

        let errors = delete::Errors::default();
        let stop = AtomicBool::new(false);
        let mut ok = std::thread::scope(|s| {
            if let Some(p) = &pb {
                s.spawn(|| delete::count_tree(root, p, &stop));
            }
            let ok = pool.install(|| delete::remove_contents(root, pb.as_ref(), &errors));
            stop.store(true, Ordering::Relaxed);
            ok
        });
        let mut errors = errors.into_inner().unwrap();
        if ok && remove_root {
            if let Err(e) = delete::remove_dir(root) {
                errors.push((root.clone(), e));
                ok = false;
            }
        }

        report(&shown, pb.map(|p| p.bar), &errors);
        any_fail |= !ok;
    }

    if any_fail {
        FAILED
    } else {
        if use_progress {
            eprintln!("完了");
        }
        OK
    }
}

/// 再帰で深く潜るので、パス長の上限(約 16,000 階層)まで足りるスタックをとる(予約だけで実メモリは使わない)。
fn new_pool(threads: usize) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .stack_size(256 << 20)
        .build()
}

/// 進捗バーを閉じ、失敗した項目を表示する。
fn report(shown: &str, pb: Option<ProgressBar>, errors: &[(PathBuf, std::io::Error)]) {
    if let Some(pb) = pb {
        if errors.is_empty() {
            pb.set_length(pb.position()); // 見積もりを確定値にする
            pb.finish_with_message(format!("{shown} — 削除しました"));
        } else {
            pb.abandon_with_message(format!("{shown} — {} 件失敗", errors.len()));
        }
    }
    for (p, e) in errors {
        eprintln!("削除できませんでした — {}\n    {e}", delete::display(p));
    }
}

/// 確認の一覧に出す最大の件数。
const MAX_LISTED: usize = 20;

/// 確認に出す文面。多いときは一覧を省略し、流れて見えなくならないよう合計を最後に出す。
fn summary(targets: &[delete::Target], remove_root: bool) -> String {
    let mut lines = vec!["次の項目を削除します。ゴミ箱には入りません。".to_string()];
    for t in targets.iter().take(MAX_LISTED) {
        let path = delete::display(&t.path);
        lines.push(if t.is_dir {
            format!("  [フォルダ] {path}")
        } else if is_shortcut(&t.path) {
            format!("  [ショートカット] {path} (リンク先は残ります)")
        } else {
            format!("  [ファイル] {path}")
        });
    }
    if targets.len() > MAX_LISTED {
        lines.push(format!("  …ほか {} 件", targets.len() - MAX_LISTED));
    }
    let dirs = targets.iter().filter(|t| t.is_dir).count();
    let files = targets.len() - dirs;
    let what = if remove_root {
        "フォルダごと"
    } else {
        "中身だけ"
    };
    let mut total = Vec::new();
    if dirs > 0 {
        total.push(format!("フォルダ {dirs} 件({what})"));
    }
    if files > 0 {
        total.push(format!("ファイル {files} 件"));
    }
    lines.push(format!("合計: {}", total.join("、")));
    lines.join("\n")
}

fn is_shortcut(path: &Path) -> bool {
    path.extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
}

/// 対象を表示して y/N を聞く。入力できない環境では安全側に倒して中止する。
fn confirm(targets: &[delete::Target], remove_root: bool) -> bool {
    eprintln!("{}", summary(targets, remove_root));
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        eprintln!(
            "確認の入力ができないため中止します。確認なしで消すには --yes を付けてください。"
        );
        return false;
    }
    discard_typeahead();
    eprint!("よろしいですか? [y/N]: ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    stdin.lock().read_line(&mut answer).is_ok() && is_yes(&answer)
}

/// 質問を出す前に打たれたキーを、答えとして扱わないように捨てる。
fn discard_typeahead() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{
            FlushConsoleInputBuffer, GetStdHandle, STD_INPUT_HANDLE,
        };
        FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE));
    }
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delete::tests::TempDir;

    #[test]
    fn is_yes_accepts_only_explicit_yes() {
        assert!(is_yes("y\r\n"));
        assert!(is_yes(" YES "));
        assert!(!is_yes(""));
        assert!(!is_yes("n"));
        assert!(!is_yes("yeah"));
    }

    #[test]
    fn delete_flow_with_yes_removes_root_or_contents() {
        let t = TempDir::new("flow");
        let a = t.0.join("a");
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::write(a.join("sub/f"), "x").unwrap();
        let opts = |remove_root| DeleteOptions {
            paths: vec![a.clone()],
            remove_root,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts(false), false), OK);
        assert!(a.exists());
        assert_eq!(std::fs::read_dir(&a).unwrap().count(), 0);
        assert_eq!(delete_flow(&opts(true), false), OK);
        assert!(!a.exists());
    }

    #[test]
    fn delete_flow_fails_for_missing_path_and_empty_args() {
        let t = TempDir::new("flow-missing");
        let opts = DeleteOptions {
            paths: vec![t.0.join("nope")],
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), FAILED);
        assert_eq!(delete_flow(&DeleteOptions::default(), false), USAGE);
    }

    #[test]
    fn delete_flow_removes_files_and_dirs_together() {
        let t = TempDir::new("flow-files");
        let dir = t.0.join("d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("in"), "x").unwrap();
        let mut paths = vec![dir.clone()];
        for i in 0..50 {
            paths.push(t.0.join(format!("{i}.txt")));
            std::fs::write(&paths[i + 1], "x").unwrap();
        }
        std::fs::write(t.0.join("keep.txt"), "x").unwrap();
        let opts = DeleteOptions {
            paths,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), OK);
        let mut left: Vec<_> = std::fs::read_dir(&t.0)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["d", "keep.txt"]); // -r なしではフォルダ自体は残る
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn delete_flow_succeeds_for_nested_and_duplicate_targets() {
        let t = TempDir::new("flow-nested");
        let a = t.0.join("a");
        std::fs::create_dir_all(a.join("b")).unwrap();
        std::fs::write(a.join("b/f"), "x").unwrap();
        let opts = DeleteOptions {
            paths: vec![a.join("b"), a.clone(), a.join("b/f"), a.clone()],
            remove_root: true,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), OK);
        assert!(!a.exists());
    }

    #[cfg(windows)]
    #[test]
    fn delete_flow_from_menu_refuses_lookalike() {
        let t = TempDir::new("flow-lookalike");
        std::fs::write(t.0.join("foo"), "x").unwrap();
        std::fs::write(t.0.join("foo."), "x").unwrap();
        let opts = |from_menu| DeleteOptions {
            paths: vec![delete::display(&t.0.join("foo")).into()],
            yes: true,
            no_progress: true,
            from_menu,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts(true), false), FAILED);
        assert_eq!(delete_flow(&opts(false), true), FAILED);
        assert!(t.0.join("foo").exists());
        assert_eq!(delete_flow(&opts(false), false), OK);
        assert!(!t.0.join("foo").exists());
        assert!(t.0.join("foo.").exists());
    }

    #[test]
    fn delete_flow_from_explorer_with_yes_keeps_root() {
        let t = TempDir::new("flow-explorer-yes");
        let a = t.0.join("a");
        std::fs::create_dir(&a).unwrap();
        std::fs::write(a.join("f"), "x").unwrap();
        let opts = |remove_root| DeleteOptions {
            paths: vec![a.clone()],
            remove_root,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts(false), true), OK);
        assert_eq!(std::fs::read_dir(&a).unwrap().count(), 0);
        assert_eq!(delete_flow(&opts(true), true), OK);
        assert!(!a.exists());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "深い木の作成と削除に 1 分ほどかかる"]
    fn delete_flow_removes_very_deep_tree() {
        let t = TempDir::new("flow-deep");
        let root = t.0.join("r");
        let mut p = root.clone();
        for _ in 0..5000 {
            std::fs::create_dir(&p).unwrap();
            p.push("d");
        }
        let opts = DeleteOptions {
            paths: vec![root.clone()],
            remove_root: true,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), OK);
        assert!(!root.exists());
    }

    #[test]
    fn delete_flow_refuses_file_with_contents_only() {
        let t = TempDir::new("flow-contents-only");
        let f = t.0.join("f.txt");
        std::fs::write(&f, "x").unwrap();
        let opts = DeleteOptions {
            paths: vec![f.clone()],
            contents_only: true,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, true), FAILED);
        assert!(f.exists());
    }

    #[cfg(windows)]
    #[test]
    fn delete_flow_reports_failure_when_file_is_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = TempDir::new("flow-busy-file");
        let (busy, free) = (t.0.join("busy"), t.0.join("free"));
        std::fs::write(&busy, "x").unwrap();
        std::fs::write(&free, "x").unwrap();
        let _hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2) // READ | WRITE(DELETE なし)
            .open(&busy)
            .unwrap();
        let opts = DeleteOptions {
            paths: vec![busy.clone(), free.clone()],
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), FAILED);
        assert!(busy.exists());
        assert!(!free.exists());
    }

    #[test]
    fn summary_shows_kinds_and_truncates_long_list() {
        let target = |path: String, is_dir| delete::Target {
            path: path.into(),
            is_dir,
            id: None,
        };
        let mut targets = vec![target("d".into(), true), target("a.LNK".into(), false)];
        let s = summary(&targets, true);
        assert!(s.contains("[フォルダ] d"));
        assert!(s.contains("[ショートカット] a.LNK (リンク先は残ります)"));
        assert!(!s.contains("ほか"));
        assert!(s.ends_with("合計: フォルダ 1 件(フォルダごと)、ファイル 1 件"));

        targets.extend((0..MAX_LISTED).map(|i| target(format!("{i}.txt"), false)));
        let s = summary(&targets, false);
        assert!(s.contains("…ほか 2 件"));
        assert_eq!(s.lines().count(), MAX_LISTED + 3);
        assert!(s.ends_with("合計: フォルダ 1 件(中身だけ)、ファイル 21 件"));
    }

    #[cfg(windows)]
    #[test]
    fn delete_flow_refuses_junction_root_and_keeps_target() {
        let t = TempDir::new("flow-junc");
        let target = t.0.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "x").unwrap();
        let st = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(t.0.join("link"))
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
        let opts = DeleteOptions {
            paths: vec![t.0.join("link")],
            remove_root: true,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), FAILED);
        assert!(target.join("keep.txt").exists());
        assert!(t.0.join("link").exists());
    }

    #[cfg(windows)]
    #[test]
    fn delete_flow_reports_failure_when_root_cannot_be_removed() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let t = TempDir::new("flow-busy");
        let a = t.0.join("busy");
        std::fs::create_dir(&a).unwrap();
        // 削除を許さない共有モードでフォルダを開いたままにする
        let _hold = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1 | 2) // READ | WRITE(DELETE なし)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&a)
            .unwrap();
        let opts = DeleteOptions {
            paths: vec![a.clone()],
            remove_root: true,
            yes: true,
            no_progress: true,
            ..Default::default()
        };
        assert_eq!(delete_flow(&opts, false), FAILED);
        assert!(a.exists());
    }

    #[test]
    fn cli_parses_flags_and_hidden_subcommand() {
        let cli = Cli::try_parse_from(["yeetdir", "-y", "-r", "--pause", "C:\\x"]).unwrap();
        assert!(cli.del.yes && cli.del.remove_root && cli.del.pause);
        let cli = Cli::try_parse_from(["yeetdir", "context-menu-run", "C:\\x"]).unwrap();
        assert!(matches!(cli.command, Some(MenuCmd::ContextMenuRun { .. })));
        #[cfg(windows)]
        for args in [
            &["context-menu-server"][..],
            &["context-menu-server", "-Embedding"],
        ] {
            let cli = Cli::try_parse_from(["yeetdir"].iter().chain(args)).unwrap();
            assert!(matches!(
                cli.command,
                Some(MenuCmd::ContextMenuServer { .. })
            ));
        }
        let cli = Cli::try_parse_from(["yeetdir", "self-update"]).unwrap();
        assert!(matches!(cli.command, Some(MenuCmd::SelfUpdate)));
        assert!(Cli::try_parse_from(["yeetdir", "-r", "--contents-only", "C:\\x"]).is_err());
    }

    #[test]
    fn version_flag_prints_package_version() {
        for flag in ["--version", "-V"] {
            let err = Cli::try_parse_from(["yeetdir", flag]).unwrap_err();
            assert_eq!(err.kind(), clap::error::ErrorKind::DisplayVersion);
            assert!(err.to_string().contains(env!("CARGO_PKG_VERSION")));
        }
    }
}
