//! member 词条片段生成器（playback 的 tr! 调用，机制见根 build.rs）。
fn main() {
    let path = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set");
    cntp_i18n_gen::generate_default(std::path::Path::new(&path));
}
