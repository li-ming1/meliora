//! 酷狗设置分区：扫码登录、账号信息展示与登出。受 `kugou` cargo feature 门控。

use std::{future::Future, sync::Arc, time::Duration};

use crate::ui::design::{ICON_SM, SPACE_LG, SPACE_SM, SPACE_XS};
use cntp_i18n::tr;
use gpui::{
    App, AppContext, Context, Entity, FontWeight, IntoElement, ParentElement, Render, RenderImage,
    SharedString, Styled, Window, div, prelude::FluentBuilder,
};

use crate::ui::{
    components::{
        button::{ButtonIntent, button},
        checkbox::checkbox,
        icons::{FOLDER, icon},
        label::label,
        section_header::section_header,
        tooltip::build_tooltip,
    },
    settings::online_common::{
        DownloadDirField, QrLogin, QrLoginHost, QrPhase, QrPoll, render_qr_modal,
    },
    theme::Theme,
};
use meliora_core::{
    kugou::{self, api::QrStatus},
    toasts::Toast,
};
use meliora_settings::{Settings, SettingsGlobal, playback::OnlineQuality, update_settings};

/// profile 拉取瞬态失败的补试上限：86fc0b8b49 的分区缓存让设置窗存活期内
/// 不再重建实体，失败态此前会固化到重开设置窗；上限 3 次、间隔 10s 给网络
/// 抖动一个自愈窗口，避免无限重试风暴（I-4，第四轮审计）。
const PROFILE_FETCH_RETRY_CAP: u32 = 3;
const PROFILE_FETCH_RETRY_DELAY: Duration = Duration::from_secs(10);

pub struct KugouSettings {
    settings: Entity<Settings>,
    logged_in: bool,
    nickname: Option<SharedString>,
    /// 人类可读的 VIP 状态行（"VIP · till 2026-08-24" / "No VIP"）。
    vip_line: Option<SharedString>,
    profile_failed: bool,
    /// 已连续失败的补试次数：成功归零，达到 [`PROFILE_FETCH_RETRY_CAP`] 停手。
    profile_retries: u32,
    qr: QrLogin,
    download_dir: DownloadDirField,
}

impl KugouSettings {
    pub fn new(cx: &mut App) -> Entity<Self> {
        let logged_in = kugou::shared_client().logged_in();
        let settings = cx.global::<SettingsGlobal>().model.clone();

        cx.new(|cx| {
            cx.observe(&settings, |_, _, cx| cx.notify()).detach();

            // 分区实体自 2026-11-12 起跨切换缓存（settings.rs 的 cache），本页会活过
            // 账号身份变化：以登录用户为键的挂载视图必须 observe 代纪（AGENTS.md
            // 契约）。本页自己的登录/登出已同步完状态，这条只在身份被别处改动时
            // 生效——守卫让它在常规流程里恒为无操作。
            cx.observe_global::<crate::ui::kugou::account::KugouAccountEpoch>(
                |this: &mut Self, cx: &mut Context<Self>| {
                    let logged_in = kugou::shared_client().logged_in();
                    if this.logged_in == logged_in {
                        return;
                    }
                    this.logged_in = logged_in;
                    this.nickname = None;
                    this.profile_failed = false;
                    // 身份变化即重置补试账本：旧账号的失败预算不该吃掉新账号
                    // 的自愈窗口（与 I-4 重试配对）。
                    this.profile_retries = 0;
                    this.vip_line = Some(crate::ui::kugou::vip_status_line());
                    if logged_in {
                        this.fetch_profile(cx);
                    } else {
                        this.qr.close();
                    }
                    cx.notify();
                },
            )
            .detach();

            let mut this = Self {
                settings,
                logged_in,
                nickname: None,
                vip_line: Some(crate::ui::kugou::vip_status_line()),
                profile_failed: false,
                profile_retries: 0,
                qr: QrLogin::new(),
                download_dir: DownloadDirField::new(),
            };

            if logged_in {
                this.fetch_profile(cx);
            }

            this
        })
    }

    fn fetch_profile(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let client = kugou::shared_client();
            let detail_client = client.clone();
            // 两个请求互不依赖（不同端点、写 session 不相交字段），先全部
            // spawn 再按序 await：登录 Loading 时长从 RTT1+RTT2 变为 max。
            let request = meliora_core::RUNTIME.spawn(async move { client.user_profile().await });
            let vip_refreshed = meliora_core::RUNTIME
                .spawn(async move { detail_client.refresh_vip_detail().await });
            let (request, vip_refreshed) = (request.await, vip_refreshed.await);

            this.update(cx, |this, cx| {
                match request {
                    Ok(Ok(profile)) => {
                        this.nickname = Some(profile.nickname.into());
                        this.profile_failed = false;
                        this.profile_retries = 0;
                    }
                    _ => {
                        this.profile_failed = true;
                        this.profile_retries += 1;
                        // 瞬态失败重试（I-4）：分区缓存让失败态在设置窗存活期
                        // 内固化——上限内按 10s 间隔补试，条件守卫覆盖等待期间
                        // 登出/重开的竞态；上限耗尽后停手（登出/登入或重开设
                        // 置窗手动触发）。
                        if this.profile_retries <= PROFILE_FETCH_RETRY_CAP {
                            let delay = PROFILE_FETCH_RETRY_DELAY;
                            cx.spawn(async move |this, cx| {
                                // gpui 执行器没有 tokio reactor；这里必须用 gpui 计时器
                                // （same idiom as online_common::spawn_login）。
                                cx.background_executor().timer(delay).await;
                                this.update(cx, |this, cx| {
                                    if this.profile_failed && kugou::shared_client().logged_in() {
                                        this.fetch_profile(cx);
                                    }
                                })
                                .ok();
                            })
                            .detach();
                        }
                    }
                }
                // refresh_vip_detail 已把响应缓存在会话上，于是 VIP 行现在可以从它
                // 渲染——除非这次抓取本身失败，那不能读成 "No VIP"。
                this.vip_line = Some(match vip_refreshed {
                    Ok(Ok(())) => crate::ui::kugou::vip_status_line(),
                    _ => tr!(
                        "KUGOU_VIP_STATUS_FETCH_FAILED",
                        "Could not fetch VIP status"
                    )
                    .into(),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn logout(&mut self, cx: &mut Context<Self>) {
        kugou::shared_client().logout();
        // 播放列表概要是会话级缓存：把它丢掉，好让之后的登录（可能是另一个账号）
        // 永远不会被喂到旧数据。
        crate::ui::kugou::account::invalidate_online_account_caches(cx);
        self.logged_in = false;
        self.nickname = None;
        self.profile_failed = false;
        // logout() 会丢掉缓存的 VIP 详情；这里立即反映这一点，而不是继续挂着上一个
        // 账号的状态行。
        self.vip_line = Some(crate::ui::kugou::vip_status_line());
        self.qr.close();
        cx.notify();
    }
}

/// 本地化的"选择下载目录"标签，只定义一次，好让 i18n 生成器永远不会看到重复的
/// `SELECT_DOWNLOAD_DIR` 键。
fn select_download_dir_label() -> cntp_i18n::I18nString {
    tr!("SELECT_DOWNLOAD_DIR", "Select the download folder...")
}

impl QrLoginHost for KugouSettings {
    const POLL_INTERVAL: Duration = Duration::from_secs(3);

    // 显式写 `impl Future + Send` 而不是 `async fn`：trait 契约要求 Send 的 future
    // （调用方会把它们 spawn 到 runtime 上），而只有 RPITIT 形式能表达这个 bound。
    #[allow(clippy::manual_async_fn)]
    fn create_key() -> impl Future<Output = Result<String, String>> + Send {
        async move {
            kugou::shared_client()
                .qr_create_key()
                .await
                .map_err(|err| err.to_string())
        }
    }

    fn build_qr(key: &str) -> Result<Arc<RenderImage>, String> {
        crate::ui::online_common::build_qr_render_image(&kugou::api::qr_login_url(key))
            .map_err(|err| err.to_string())
    }

    #[allow(clippy::manual_async_fn)] // trait 契约要求 Send bound，见 create_key
    fn poll(key: String) -> impl Future<Output = Result<QrPoll, String>> + Send {
        async move {
            let status = kugou::shared_client()
                .qr_check(&key)
                .await
                .map_err(|err| err.to_string())?;
            Ok(match status {
                QrStatus::Waiting => QrPoll::Waiting,
                QrStatus::Scanned => QrPoll::Scanned,
                QrStatus::Expired => QrPoll::Expired,
                // 凭据原样返回，由驱动方在世代检查之后 commit_login 落盘（见 QrPoll）
                QrStatus::Success { token, userid } => QrPoll::Success { token, userid },
            })
        }
    }

    fn failed_toast(err: String) -> Toast {
        Toast::error(tr!(
            "KUGOU_QR_FAILED",
            "Failed to generate QR code: {{err}}",
            err = err
        ))
    }

    fn commit_login(token: String, userid: i64) {
        kugou::shared_client().store_login(token, userid);
    }

    fn phase_label(phase: QrPhase) -> SharedString {
        match phase {
            QrPhase::Generating => tr!("KUGOU_QR_LOADING", "Generating QR code...").into(),
            QrPhase::Waiting => tr!("KUGOU_QR_WAITING", "Waiting for scan...").into(),
            QrPhase::Scanned => tr!("KUGOU_QR_SCANNED", "Scanned. Confirm on your phone...").into(),
            QrPhase::Expired => tr!("KUGOU_QR_EXPIRED", "QR code expired.").into(),
        }
    }

    fn on_login(&mut self, cx: &mut Context<Self>) {
        self.logged_in = true;
        // 与 logout() 同理：缓存的概览绝不能跨越账号身份的变化，包括服务端会话过期
        // 之后的静默重新登录。
        crate::ui::kugou::account::invalidate_online_account_caches(cx);
        self.nickname = None;
        self.profile_failed = false;
        crate::ui::kugou::claim_daily_vip_async();
        self.fetch_profile(cx);
    }

    fn qr_login(&mut self) -> &mut QrLogin {
        &mut self.qr
    }
}

impl Render for KugouSettings {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();

        let mut content = div()
            .flex()
            .flex_col()
            .gap(SPACE_LG)
            .child(section_header(tr!("KUGOU_SECTION")));

        if self.logged_in {
            content = content
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(SPACE_XS)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr!("KUGOU_LOGGED_IN", "Logged in")),
                        )
                        .child(
                            div().text_sm().text_color(theme.text_secondary).child(
                                match (&self.nickname, self.profile_failed) {
                                    (Some(name), _) => name.clone(),
                                    (None, true) => tr!(
                                        "KUGOU_NICKNAME_UNAVAILABLE",
                                        "Logged in (profile unavailable)"
                                    )
                                    .into(),
                                    (None, false) => tr!("KUGOU_LOADING", "Loading...").into(),
                                },
                            ),
                        )
                        .when_some(self.vip_line.clone(), |this, vip| {
                            this.child(div().text_sm().text_color(theme.text_secondary).child(vip))
                        }),
                )
                .child(
                    button()
                        .id("kugou-logout")
                        .intent(ButtonIntent::Danger)
                        .child(tr!("KUGOU_LOGOUT", "Log Out"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.logout(cx);
                        })),
                );
        } else {
            content = content
                .child(
                    div().text_sm().text_color(theme.text_secondary).child(tr!(
                        "KUGOU_SETTINGS_INTRO",
                        "Log in with the KuGou mobile app to play tracks online and access your cloud playlists."
                    )),
                )
                .child(
                    button()
                        .id("kugou-login")
                        .intent(ButtonIntent::Primary)
                        .child(tr!("KUGOU_LOGIN", "Log In with QR Code"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.start_login(cx);
                        })),
                );
        }

        let playback = self.settings.read(cx).playback.clone();

        content = content
            .child(
                div().pt(SPACE_XS).child(
                    label(
                        "kugou-online-quality",
                        tr!("PLAYBACK_ONLINE_QUALITY", "KuGou online sound quality"),
                    )
                    .subtext(tr!(
                        "PLAYBACK_ONLINE_QUALITY_SUBTEXT",
                        "Only affects online KuGou playback; higher tiers usually require KuGou VIP."
                    )),
                ),
            )
            .children(
                [
                    (
                        "128",
                        tr!("ONLINE_QUALITY_128", "128 kbps"),
                        OnlineQuality::Standard,
                    ),
                    (
                        "320",
                        tr!("ONLINE_QUALITY_320", "320 kbps"),
                        OnlineQuality::High,
                    ),
                    (
                        "flac",
                        tr!("ONLINE_QUALITY_FLAC", "FLAC (lossless)"),
                        OnlineQuality::Lossless,
                    ),
                    (
                        "hires",
                        tr!("ONLINE_QUALITY_HIRES", "Hi-Res"),
                        OnlineQuality::HiRes,
                    ),
                ]
                .into_iter()
                .map(|(id, name, quality)| {
                    label(
                        SharedString::from(format!("kugou-online-quality-{id}")),
                        name,
                    )
                    .cursor_pointer()
                    .w_full()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        update_settings(&this.settings, cx, move |settings| {
                            settings.playback.online_quality = quality;
                        });
                    }))
                    .child(checkbox(
                        SharedString::from(format!("kugou-online-quality-{id}-check")),
                        playback.online_quality == quality,
                    ))
                }),
            )
            .child(
                div().pt(SPACE_XS).child(
                    label(
                        "kugou-download-dir",
                        tr!("PLAYBACK_DOWNLOAD_DIR", "KuGou download folder"),
                    )
                    .subtext(tr!(
                        "PLAYBACK_DOWNLOAD_DIR_SUBTEXT",
                        "Where downloaded KuGou tracks are saved. Leave empty for the system Downloads folder."
                    )),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(SPACE_SM)
                    .w_full()
                    .child(div().flex_1().child(self.download_dir.input(cx)))
                    .child(
                        button()
                            .id("kugou-download-dir-browse")
                            .child(icon(FOLDER).size(ICON_SM))
                            .tooltip(build_tooltip(select_download_dir_label()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.download_dir.browse(select_download_dir_label().into(), cx);
                            })),
                    ),
            );

        let mut root = div().child(content);
        if let Some(qr) = self.qr.state().cloned() {
            root = root.child(render_qr_modal(
                &qr,
                tr!("KUGOU_QR_TITLE", "KuGou Login").into(),
                Some(tr!("KUGOU_QR_HINT", "Scan with the KuGou mobile app").into()),
                tr!("KUGOU_QR_REGENERATE", "New QR Code").into(),
                tr!("KUGOU_QR_CANCEL", "Cancel").into(),
                &theme,
                cx,
            ));
        }
        root
    }
}
