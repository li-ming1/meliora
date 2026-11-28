//! member 自己的词条片段生成器：扫本 member 的 src/，把 tr! 键写进
//! crates/meliora-core/translations/en.json（+meta.json 行号引用）。本 member
//! 的 tr! 编译期校验读这个片段；根 build.rs 会另跑一遍同一生成器并把片段
//! 合并进根 translations/（见根 build.rs 的 merge_member_i18n），两处输出
//! 由同一输入决定，幂等一致。
fn main() {
    let path = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set");
    cntp_i18n_gen::generate_default(std::path::Path::new(&path));
}
