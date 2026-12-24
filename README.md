# yeetdir

[![CI](https://github.com/taaaaaaachu/yeetdir/actions/workflows/ci.yml/badge.svg)](https://github.com/taaaaaaachu/yeetdir/actions/workflows/ci.yml)

`yeetdir` は、指定したファイルや、フォルダの中身を並列で削除する Windows 向け CLI です。
エクスプローラーの右クリックメニューに登録すると、ファイルやフォルダを選んでそのまま削除できます。

## 注意

削除したファイルやフォルダはゴミ箱に入りません。OneDrive などの同期フォルダで消すと、クラウド側や他の端末からも消えます。

安全のため、次のようにしています。

- 削除の前に対象と合計の件数を表示し(一覧は 20 件まで)、`y` と答えたときだけ削除します。確認を省略するには `--yes` を付けます。入力ができない環境(パイプやスクリプトから実行した場合など)では、`--yes` がないと中止します。
- ジャンクションやシンボリックリンクはたどらず、リンク自体だけを消します。リンクを削除対象として直接指定した場合は拒否します。
- ドライブのルート、ユーザーフォルダ、`C:\Windows`、`Program Files`、`ProgramData`、`AppData` と、それらの祖先(`C:\Users` など)は削除できません。
- `C:\Windows` の中のファイルと、ドライブやユーザーフォルダの直下にある隠しファイル・システムファイル(`NTUSER.DAT` など)は削除できません。`\\localhost\C$` のような共有経由で同じ場所を指しても拒否します。
- 名前の末尾がドットか空白の項目は、Windows が末尾を落として別の項目として扱うことがあるため拒否します。CLI で `\\?\` から始まる絶対パスを渡せば指定できます。エクスプローラーから実行した場合は、同じ場所に `foo` と `foo.` のような紛らわしい名前が並んでいると、`foo` のほうも拒否します。
- 確認の間に対象が同じ名前の別のものに替わったときは、削除しません。
- ファイルの一覧を取ってから消すまでの間に、途中のフォルダをリンクへ差し替えられると、木の外を消せてしまいます。ほかのユーザーが書き込めるフォルダを、管理者権限で消すことは避けてください。

## 入手

[Releases](https://github.com/taaaaaaachu/yeetdir/releases) から `yeetdir-<バージョン>-x86_64-pc-windows-msvc.zip` をダウンロードし、中の `yeetdir.exe` を好きな場所に置いてください。

v0.3.0 以降は、次のコマンドで最新バージョンに更新できます。ダウンロードした zip の署名を確かめてから、実行ファイルを置き換えます。v0.4.0 以前から更新した場合は、`yeetdir install-context-menu` で右クリックメニューを登録し直してください。

```powershell
yeetdir self-update
```

## ビルド

Rust 1.88 以降が必要です。

```powershell
cargo build --release
```

生成された実行ファイルは `target\release\yeetdir.exe` です。

## CLI で使う

フォルダの中身だけを削除します。対象を表示して確認を求めます。

```powershell
yeetdir C:\path\to\dir
```

確認なしで削除する場合は `--yes` を付けます。

```powershell
yeetdir --yes C:\path\to\dir
```

`yeetdir.exe` にフォルダをドラッグしたときは、確認のあとフォルダごと削除します。`--yes` を付けたショートカットなどから起動したときは、`--remove-root` も付けない限り中身だけを削除します。

ファイルも指定できます。`--remove-root` がなくても、確認のあとファイル自体を削除します。

```powershell
yeetdir C:\path\to\file.txt
```

複数のファイルやフォルダも指定できます。ファイルをまとめて削除したあと、フォルダを指定した順番に処理します。

```powershell
yeetdir C:\path\to\dir1 C:\path\to\dir2
```

中身を削除したあと、指定したフォルダ自体も削除します。

```powershell
yeetdir --remove-root C:\path\to\dir
```

スレッド数を指定する場合は `--jobs` を使います。

```powershell
yeetdir --jobs 8 C:\path\to\dir
```

## エクスプローラーの右クリックに登録する

```powershell
yeetdir install-context-menu
```

登録後、ファイルやフォルダを右クリックすると `yeetdir で削除…` が表示されます。
Windows 11 では `その他のオプションを確認` の中に表示されることがあります。

右クリックから実行した場合は、確認のあと、選んだファイルや、フォルダ自体も削除します。失敗したときは、Enter キーを押すまでウィンドウを閉じません。フォルダの中身だけを削除したい場合は CLI で `--contents-only` を指定してください(ファイルには使えません)。

```powershell
yeetdir --contents-only C:\path\to\dir
```

## 複数のファイルやフォルダを選んだ場合

選んだファイルやフォルダは、COM(`DelegateExecute`)を通じて 1 つの `yeetdir.exe` にまとめて渡されます。確認は 1 回で、選べる数に上限はありません。

v0.4.0 以前に登録したメニューは使えなくなりました。実行しても何も削除せず、再登録の案内だけを表示します。`self-update` などで更新したあとは、もう一度 `yeetdir install-context-menu` を実行してください。

`yeetdir.exe` へのドラッグ&ドロップでは、パスの合計が長すぎると(約 32,000 文字)、Windows が「ファイル名または拡張子が長すぎます」と表示して起動しません。たくさん選ぶときは右クリックを使ってください。

## ショートカットの扱い

ショートカット(`.lnk`)を選ぶと、ショートカット自体を削除します。リンク先は残ります。

## 登録を解除する

```powershell
yeetdir uninstall-context-menu
```

右クリックメニューの登録と、以前のバージョンが `%LOCALAPPDATA%\yeetdir` に作ったファイルを削除します。

## オプション

```text
PATH...          削除対象のファイルやフォルダ
-r, --remove-root
                 中身を削除したあと、指定したディレクトリ自体も削除する
--contents-only  エクスプローラー経由でもルートフォルダを残す(ファイルには使えない)
-y, --yes        削除前の確認を省略する
--pause          失敗したとき、Enter キーが押されるまでウィンドウを閉じない
-j, --jobs <N>   使うスレッド数
-p, --progress   標準エラーがターミナル以外でも進捗を出す
-q, --no-progress
                 進捗を出さない
-V, --version    バージョンを表示する
```


## ライセンス

MIT
