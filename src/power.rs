use gpui::{AppContext, Entity, Global};

use meliora_playback::events::PlaybackState;

// --- Windows：Win32 PowerRequest（DisplayRequired + SystemRequired）---

#[cfg(target_os = "windows")]
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::{
            Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired,
                PowerRequestSystemRequired, PowerSetRequest,
            },
            SystemServices::POWER_REQUEST_CONTEXT_VERSION,
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    },
    core::{PWSTR, w},
};

#[cfg(target_os = "windows")]
struct PlatformPower {
    handle: Option<HANDLE>,
}

#[cfg(target_os = "windows")]
impl PlatformPower {
    fn new() -> Self {
        Self { handle: None }
    }

    fn inhibit(&mut self) {
        // 与 macOS 分支对齐的重入门：重复 inhibit 会覆盖旧 POWER_REQUEST
        // 句柄，旧句柄从此再无 CloseHandle 机会。
        if self.handle.is_some() {
            return;
        }
        let reason = w!("Playing music");

        // SAFETY: `reason` 是静态 NUL 结尾宽字符串，`PWSTR` 指向它且只在调用期间
        // 使用；`PowerCreateRequest` 不保留指针；返回句柄只在两个请求都成功后
        // 保存，失败路径立即关闭。
        unsafe {
            let context = REASON_CONTEXT {
                Version: POWER_REQUEST_CONTEXT_VERSION,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 {
                    // 真"妙"：字符串从不被修改，接口却硬要一个 mut 指针——Windows API 的风格。
                    SimpleReasonString: PWSTR(reason.as_ptr().cast_mut()),
                },
            };

            let Ok(handle) = PowerCreateRequest(&context) else {
                tracing::error!("Failed to create power request handle, not inhibiting");
                return;
            };

            // DisplayRequired 挡屏保与显示关闭,SystemRequired 挡空闲休眠
            // (DisplayRequired 不覆盖休眠),两个请求叠加在同一句柄上。
            let display = PowerSetRequest(handle, PowerRequestDisplayRequired);
            let system = PowerSetRequest(handle, PowerRequestSystemRequired);

            if let Err(e) = &display {
                tracing::error!("Failed to set display power request: {:?}", e)
            }
            if let Err(e) = &system {
                tracing::error!("Failed to set system power request: {:?}", e)
            }

            if display.is_ok() && system.is_ok() {
                self.handle = Some(handle);
            } else {
                // 任一请求失败立即释放句柄并保持 handle 为 None；本次抑制就此
                // 缺席，不会自动重试——上游 set_state/set_prevent_idle 对未变化
                // 的状态早退，只有播放/抑制状态真正翻转（暂停后再播放、设置
                // 开关往返）才会再次进入 inhibit()。
                if let Err(e) = CloseHandle(handle) {
                    tracing::error!("Failed to close power request handle: {:?}", e)
                }
            }
        }
    }

    fn uninhibit(&mut self) {
        // SAFETY: `handle` 是 `PowerCreateRequest` 返回且两个请求都设置成功的句柄；
        // `take` 后在本块内各调用一次 `PowerClearRequest`/`CloseHandle`，句柄有效
        // 且未移交给其它路径。
        unsafe {
            if let Some(handle) = self.handle.take() {
                for request_type in [PowerRequestDisplayRequired, PowerRequestSystemRequired] {
                    if let Err(e) = PowerClearRequest(handle, request_type) {
                        tracing::error!("Failed to clear power request: {:?}", e)
                    }
                }

                if let Err(e) = CloseHandle(handle) {
                    tracing::error!("Failed to close power request handle: {:?}", e)
                }
            }
        }
    }
}

// --- macOS：NSProcessInfo beginActivity/endActivity ---

#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

#[cfg(target_os = "macos")]
struct PlatformPower {
    activity: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

#[cfg(target_os = "macos")]
impl PlatformPower {
    fn new() -> Self {
        Self { activity: None }
    }

    fn inhibit(&mut self) {
        if self.activity.is_some() {
            return;
        }
        let process_info = NSProcessInfo::processInfo();
        let reason = NSString::from_str("Meliora is playing media");
        self.activity = Some(process_info.beginActivityWithOptions_reason(
            NSActivityOptions::IdleDisplaySleepDisabled
                | NSActivityOptions::IdleSystemSleepDisabled,
            &reason,
        ));
    }

    fn uninhibit(&mut self) {
        let Some(activity) = self.activity.take() else {
            return;
        };
        // SAFETY: `activity` 是 `beginActivityWithOptions:reason:` 返回、由本结构体
        // 独享的活动令牌；`endActivity:` 要求有效令牌且只结束一次，这里 take 后
        // 立即调用，不会重复结束。
        unsafe { NSProcessInfo::processInfo().endActivity(&activity) };
    }
}

// --- Linux：经 zbus 调用 org.freedesktop.ScreenSaver ---

#[cfg(target_os = "linux")]
use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

#[cfg(target_os = "linux")]
use tokio::sync::Mutex;
#[cfg(target_os = "linux")]
use zbus::Connection;

#[cfg(target_os = "linux")]
const SERVICE: &str = "org.freedesktop.ScreenSaver";
#[cfg(target_os = "linux")]
const PATH: &str = "/org/freedesktop/ScreenSaver";

#[cfg(target_os = "linux")]
struct State {
    connection: Option<Connection>,
    cookie: Option<u32>,
}

#[cfg(target_os = "linux")]
static STATE: OnceLock<Mutex<State>> = OnceLock::new();

/// 最后一次期望的抑制态。inhibit/uninhibit 只改这里并唤醒同一个 apply 任务；
/// 两个独立 detached task 在 2-worker runtime 上可能乱序，留下永久抑制。
#[cfg(target_os = "linux")]
static DESIRED_INHIBIT: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "linux")]
fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            connection: None,
            cookie: None,
        })
    })
}

#[cfg(target_os = "linux")]
async fn connection(state: &mut State) -> Option<Connection> {
    if state.connection.is_none() {
        match Connection::session().await {
            Ok(conn) => state.connection = Some(conn),
            Err(e) => {
                tracing::warn!("failed to connect to session bus: {e}");
                return None;
            }
        }
    }
    state.connection.clone()
}

#[cfg(target_os = "linux")]
struct PlatformPower;

#[cfg(target_os = "linux")]
async fn apply_desired() {
    let mut state = state().lock().await;
    // 必须在锁内读：两个任务乱序时，后执行者以最新期望态为准。
    let desired = DESIRED_INHIBIT.load(Ordering::Acquire);
    if desired {
        if state.cookie.is_some() {
            return;
        }
        let Some(conn) = connection(&mut state).await else {
            return;
        };
        let result: Result<u32, _> = conn
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Inhibit",
                &("Meliora", "Playing media"),
            )
            .await
            .and_then(|r| r.body().deserialize());

        match result {
            Ok(cookie) => state.cookie = Some(cookie),
            Err(e) => tracing::warn!("failed to inhibit screen saver: {e}"),
        }
    } else {
        let Some(cookie) = state.cookie.take() else {
            return;
        };
        let Some(conn) = connection(&mut state).await else {
            return;
        };
        if let Err(e) = conn
            .call_method(Some(SERVICE), PATH, Some(SERVICE), "UnInhibit", &(cookie))
            .await
        {
            tracing::warn!("failed to uninhibit screen saver: {e}");
        }
    }
}

#[cfg(target_os = "linux")]
impl PlatformPower {
    fn new() -> Self {
        Self
    }

    fn inhibit(&mut self) {
        DESIRED_INHIBIT.store(true, Ordering::Release);
        meliora_core::RUNTIME.spawn(apply_desired());
    }

    fn uninhibit(&mut self) {
        DESIRED_INHIBIT.store(false, Ordering::Release);
        meliora_core::RUNTIME.spawn(apply_desired());
    }
}

// --- 不支持的平台：空实现桩 ---

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
struct PlatformPower;

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
impl PlatformPower {
    fn new() -> Self {
        Self
    }

    fn inhibit(&mut self) {}

    fn uninhibit(&mut self) {}
}

struct PowerManagerInner {
    platform: PlatformPower,
    playing: bool,
    prevent_idle: bool,
}

impl PowerManagerInner {
    fn new(prevent_idle: bool) -> Self {
        Self {
            platform: PlatformPower::new(),
            playing: false,
            prevent_idle,
        }
    }

    fn set_state(&mut self, state: PlaybackState) {
        let playing = state == PlaybackState::Playing;
        if self.playing == playing {
            return;
        }
        self.playing = playing;
        self.update();
    }

    fn set_prevent_idle(&mut self, prevent_idle: bool) {
        if self.prevent_idle == prevent_idle {
            return;
        }
        self.prevent_idle = prevent_idle;
        self.update();
    }

    fn update(&mut self) {
        if self.playing && self.prevent_idle {
            self.platform.inhibit();
        } else {
            self.platform.uninhibit();
        }
    }
}

#[derive(Clone)]
pub struct PowerManager(Entity<PowerManagerInner>);

impl Global for PowerManager {}

impl PowerManager {
    pub fn new(cx: &mut gpui::App, prevent_idle: bool) -> Self {
        Self(cx.new(|_| PowerManagerInner::new(prevent_idle)))
    }

    pub fn set_state<C: AppContext>(&self, cx: &mut C, state: PlaybackState) {
        self.0.update(cx, |inner, _| inner.set_state(state));
    }

    pub fn set_prevent_idle<C: AppContext>(&self, cx: &mut C, prevent_idle: bool) {
        self.0
            .update(cx, |inner, _| inner.set_prevent_idle(prevent_idle));
    }
}
