//! exe にアイコン(assets/icon/yeetdir.ico)を埋め込む。
//! 右クリックメニューの `Icon` は exe 自身を指すので、メニューにもこのアイコンが出る。

const ICON: &str = "assets/icon/yeetdir.ico";

fn main() {
    println!("cargo:rerun-if-changed={ICON}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ICON);
        res.compile()
            .expect("アイコンリソースのコンパイルに失敗しました");
    }
}
