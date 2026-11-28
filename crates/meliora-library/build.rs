//! member 自己的词条片段生成器（190 个 tr! 键，机制见根 build.rs 的
//! merge_member_i18n 与 meliora-core/build.rs 同款注释）。
fn main() {
    let path = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set");
    cntp_i18n_gen::generate_default(std::path::Path::new(&path));
}
