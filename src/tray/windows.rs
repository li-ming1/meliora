//! Windows 托盘壳：`Shell_NotifyIconW` + message-only 窗口。
//!
//! 为什么是 message-only 窗口（`HWND_MESSAGE` 父）：托盘回调消息需要一个
//! WndProc 接收端，但它不属于任何可见窗口、不进任务栏、不参与 gpui 的
//! 窗口管理。主线程创建，gpui 的 GetMessage 泵顺带派发它的消息
//! （`DispatchMessage` 对 message-only 窗口与普通窗口一视同仁），因此
//! **不需要给 gpui 打任何补丁**。它同时充当第二次启动的激活消息靶点
//! （经 `FindWindowExW` 以 `HWND_MESSAGE` 为父定位：message-only 窗口不进
//! 顶层窗口表，`FindWindowW` 查不到——MSDN「Window Features → Message-Only
//! Windows」原文 *To find message-only windows, specify HWND_MESSAGE in the
//! hwndParent parameter of FindWindowEx*）。
//!
//! 图标丢失的自愈**不**依赖 `TaskbarCreated`：message-only 窗口收不到广播
//! 消息（MSDN「Window Features → Message-Only Windows」原文
//! *does not receive broadcast messages*），explorer 重启发的那条广播到不了
//! 本进程。检测改为自己发现，见 `ShellRecovery`。

use meliora_core::sync::RecoveredMutex;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::Sender,
};
use std::time::{Duration, Instant};

use windows::{
    Win32::{
        Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_MESSAGE, NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW,
                DefWindowProcW, DestroyMenu, DestroyWindow, FindWindowExW, GetCursorPos,
                GetSystemMetrics, GetWindowThreadProcessId, HICON, HMENU, HWND_MESSAGE, IMAGE_ICON,
                IsIconic, IsWindow, IsWindowVisible, LR_SHARED, LoadImageW, MF_SEPARATOR,
                MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
                SM_CYSMICON, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindowAsync,
                TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WM_CONTEXTMENU,
                WM_DESTROY, WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
                WS_OVERLAPPED,
            },
        },
    },
    core::PCWSTR,
    core::w,
};

use super::menu::{self, TrayCommand};
use cntp_i18n::tr;

/// 壳 → 应用命令的发送端（唯一托盘实例，进程级静态）。
static TRAY_TX: OnceLock<Sender<TrayCommand>> = OnceLock::new();

/// 主窗口 HWND（供菜单标签判断显隐）。显隐/轮询命令经 gpui 路径刷新。
static MAIN_HWND: AtomicUsize = AtomicUsize::new(0);

/// 右键菜单是否已打开。`TrackPopupMenu` 在 WndProc 内跑嵌套模态消息循环，
/// 菜单开着时再次右键会经 `WM_APP_CALLBACK` 重入 `open_menu`——用它在入口
/// 吞掉重入（第二张菜单不再弹）。WndProc 单线程，该旗标只为把「理论可重
/// 入」钉死为结构不可重入。
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// `open_menu` 的重入守卫：Drop 复位 `MENU_OPEN`，覆盖全部早退路径。
struct MenuOpenGuard;
impl Drop for MenuOpenGuard {
    fn drop(&mut self) {
        MENU_OPEN.store(false, Ordering::Release);
    }
}

/// explorer 重启时广播的 `TaskbarCreated` 消息 id。message-only 窗口收不到广播，
/// 登记它只是窗口类型若变更时的保险。
static TASKBAR_CREATED_MSG: OnceLock<u32> = OnceLock::new();

/// 最近一次 tooltip 文本。壳侧图标丢失期间 UI 侧不会再有成功的 notify，而
/// 重注册的 `NIM_ADD` 与心跳探针都要发文本——若回落应用名，tooltip 就会一直
/// 错到下一次切歌；这里让两者都带上最新内容。
static LAST_TOOLTIP: Mutex<Option<String>> = Mutex::new(None);

/// 图标丢失后的自愈状态。**不**依赖 `TaskbarCreated`：message-only 窗口收不到
/// 广播消息（模块文档引了 MSDN 原文），`tray_wndproc` 里保留的那个分支只是
/// 「窗口类型若改成顶层隐藏窗」时的保险。
///
/// 实测事故（2026-10-19 从轮转日志取证）：一次 `NIM_MODIFY` 在跨进程 IPC 里阻塞
/// 7.06s 后返回 FALSE / `E_FAIL`，此后 107 次刷新全在 0.3ms 内被拒（注册已不在
/// 壳的表里），从 3474s 一路到 20110s（4.6h）直到进程结束，图标再无出现。形态与
/// explorer／通知区重建一致，但日志里没有那条重启事件本身——所以自愈不能指望
/// 知道原因，只能认「这次 IPC 没被接受」。
#[derive(Debug)]
struct ShellRecovery {
    /// `Some` = 注册已丢，值为下一次 `NIM_ADD` 的时刻；`None` = 注册在位。
    retry_at: Option<Instant>,
    attempts: u32,
    /// 上一次心跳探针的时刻；`None` = 尚未探过（首次服务即探一次）。
    last_probe: Option<Instant>,
}

impl ShellRecovery {
    const INIT: Self = Self {
        retry_at: None,
        attempts: 0,
        last_probe: None,
    };

    /// 回到空闲：不再重注册，但心跳探针继续盯着（下一次 `NIM_MODIFY` 被拒会
    /// 重新挂起）。`now` 记为最近一次探针时刻——刚发过一次成功的 IPC。
    fn idle_at(now: Instant) -> Self {
        Self {
            last_probe: Some(now),
            ..Self::INIT
        }
    }
}

static RECOVERY: Mutex<ShellRecovery> = Mutex::new(ShellRecovery::INIT);

/// 心跳探针间隔：丢失后最迟 30s 发现，覆盖「丢失后一直没人切歌」的情形。
/// 一次 `NIM_MODIFY` 的开销与每次切歌的刷新同量级，30s 一档可忽略。
const SHELL_PROBE_INTERVAL: Duration = Duration::from_secs(30);

/// `Shell_NotifyIconW` 慢调用告警线：跨进程 IPC 实测可阻塞到秒级
/// （2026-10-19 取证单次 7.06s），50ms ≈ 三个帧预算，超线说明调用方
/// （主线程）被壳侧卡住——攒频率面数据，供「托盘 IPC 挪出主线程」
/// 路线图项裁决。
const SHELL_NOTIFY_SLOW: Duration = Duration::from_millis(50);
/// 首次重注册延迟。**不是实测值**——我们没量过壳多久才开始接受 `NIM_ADD`，这一
/// 档只是「别在同一瞬间连环重发」的下限。实测的是那次事故里「一次都不重试」的
/// 代价（4.6h 无图标），所以这里的纪律是：一定要重试，但退避有界（见
/// `REREGISTER_MAX_ATTEMPTS`）。
const REREGISTER_FIRST_DELAY: Duration = Duration::from_millis(200);
const REREGISTER_BACKOFF_MAX: Duration = Duration::from_secs(10);
/// 放弃本轮自愈的尝试次数。200ms 起步、倍增、10s 封顶，60 次累计实测 562s
/// （约 9.4 分钟）——必须明显长于 explorer 重启的实际耗时，否则自愈会在壳回来
/// 之前就停手。放弃是安全的：心跳探针仍在跑，下一次 `NIM_MODIFY` 被拒会重新挂起。
const REREGISTER_MAX_ATTEMPTS: u32 = 60;

/// 第 `attempts` 次失败后再等待多久重试。纯函数，便于单测。
fn reregister_delay(attempts: u32) -> Duration {
    (REREGISTER_FIRST_DELAY * (1u32 << attempts.min(6))).min(REREGISTER_BACKOFF_MAX)
}

fn tooltip_cache_text() -> String {
    LAST_TOOLTIP
        .lock_recovered()
        .clone()
        .unwrap_or_else(menu::app_name_label)
}

fn recovery_pending() -> bool {
    RECOVERY.lock_recovered().retry_at.is_some()
}

/// 把图标标记为「已丢、待重注册」。幂等：已在挂起中就不动退避时刻，否则每次
/// 刷新都会把首次延迟往后推。
fn arm_reregister() {
    let mut state = RECOVERY.lock_recovered();
    if state.retry_at.is_none() {
        state.attempts = 0;
        state.retry_at = Some(Instant::now() + REREGISTER_FIRST_DELAY);
        tracing::warn!("tray shell: icon registration lost, re-registering");
    }
}

const TRAY_CLASS: windows::core::PCWSTR = w!("MelioraTrayHost");
const TRAY_ID: u32 = 1;
/// 托盘回调消息（`NOTIFYICONDATAW::uCallbackMessage`）与二次启动激活消息。
const WM_APP_CALLBACK: u32 = 0x8000 + 1;
const WM_APP_ACTIVATE: u32 = 0x8000 + 2;

const IDM_PLAY_PAUSE: usize = 1001;
const IDM_PREVIOUS: usize = 1002;
const IDM_NEXT: usize = 1003;
const IDM_TOGGLE: usize = 1004;
const IDM_QUIT: usize = 1005;
const IDM_SETTINGS: usize = 1006;

/// 托盘壳句柄。Drop 时摘除图标并销毁 message-only 窗口。
pub(super) struct WindowsTray {
    hwnd: HWND,
    /// ADD 时的图标句柄（`LR_SHARED`，无需销毁）。NIM_MODIFY 重发完整
    /// flags 时需要它——只发 NIF_TIP 在部分 shell 版本上不可靠。
    icon: Option<HICON>,
}

impl WindowsTray {
    /// 与 ADD 同一套完整 flags（参考实现的 GetData() 模式）：只发 NIF_TIP 时
    /// 部分 shell 版本不会更新 infotip。
    fn modify(&self, text: &str) -> bool {
        // SAFETY: `self.hwnd` 是本结构体持有的 message-only 窗口句柄（`init` 创建、
        // `Drop` 前有效）；`notify` 只构造本地 `NOTIFYICONDATAW` 并调用
        // `Shell_NotifyIconW`，不保留指针。
        unsafe {
            notify(
                "modify",
                self.hwnd,
                NIM_MODIFY,
                NIF_ICON | NIF_MESSAGE | NIF_TIP,
                Some(text),
                self.icon,
            )
        }
    }

    pub(super) fn set_tooltip(&self, text: &str) {
        // 先记文本再走 IPC：挂起期间这次 MODIFY 必然被拒，缓存下来由重注册的
        // `NIM_ADD` 代发（也免掉被拒日志刷屏）。
        *LAST_TOOLTIP.lock_recovered() = Some(text.to_owned());
        if recovery_pending() {
            return;
        }
        if !self.modify(text) {
            arm_reregister();
        }
    }

    /// 壳侧自愈，由 gpui drain 任务每 100ms 调一次。与 `set_tooltip` 同为主
    /// 线程，`RECOVERY` 只是跨调用点的状态盒，没有竞争。
    ///
    /// 两条职责：挂起中按退避阶梯重发 `NIM_ADD`；注册在位时每
    /// `SHELL_PROBE_INTERVAL` 发一次内容不变的 `NIM_MODIFY` 作心跳探针——它唯一
    /// 的用途是拿回「壳还认不认这个注册」这个答复。
    pub(super) fn service_shell_recovery(&self) {
        let now = Instant::now();
        let retry_at = RECOVERY.lock_recovered().retry_at;
        if let Some(at) = retry_at {
            if now < at {
                return;
            }
            let attempts = {
                let mut state = RECOVERY.lock_recovered();
                state.attempts += 1;
                state.attempts
            };
            // 图标句柄也重取：旧 explorer 的共享句柄不再可信。
            // Shell_NotifyIconW 可能阻塞数秒，不能持 RECOVERY 锁调用。
            // SAFETY: `self.hwnd` 在 `Drop` 前有效；tip 来自拥有所有权的临时
            // `String`，在调用期间存活；`notify` 的契约见其定义。
            let added = unsafe {
                notify(
                    "add",
                    self.hwnd,
                    NIM_ADD,
                    NIF_ICON | NIF_MESSAGE | NIF_TIP,
                    Some(&tooltip_cache_text()),
                    load_icon(),
                )
            };
            let mut state = RECOVERY.lock_recovered();
            if added {
                tracing::warn!(attempts, "tray shell: icon re-registered");
                *state = ShellRecovery::idle_at(now);
            } else if attempts >= REREGISTER_MAX_ATTEMPTS {
                tracing::error!(
                    attempts,
                    "tray shell: re-registration gave up, heartbeat keeps watching"
                );
                *state = ShellRecovery::idle_at(now);
            } else {
                state.retry_at = Some(now + reregister_delay(attempts));
            }
            return;
        }
        {
            let mut state = RECOVERY.lock_recovered();
            if state
                .last_probe
                .is_some_and(|at| now - at < SHELL_PROBE_INTERVAL)
            {
                return;
            }
            state.last_probe = Some(now);
        }
        if !self.modify(&tooltip_cache_text()) {
            arm_reregister();
        }
    }
}

impl Drop for WindowsTray {
    fn drop(&mut self) {
        // SAFETY: `self.hwnd` 由 `init` 的 `CreateWindowExW` 创建，且只在本 `Drop`
        // 中销毁一次；`notify` 只读句柄，`DestroyWindow` 后不再使用它。
        unsafe {
            notify(
                "delete",
                self.hwnd,
                NIM_DELETE,
                NOTIFY_ICON_DATA_FLAGS(0),
                None,
                None,
            );
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub(super) fn init(tx: Sender<TrayCommand>) -> Option<WindowsTray> {
    let _ = TRAY_TX.set(tx);
    // SAFETY: `PCWSTR(null)` 请求当前模块句柄，无指针前置条件；返回 `Result`
    // 由 `?` 检查。
    let hinstance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null()).ok()?.0 });

    let wnd_class = WNDCLASSW {
        lpfnWndProc: Some(tray_wndproc),
        hInstance: hinstance,
        lpszClassName: TRAY_CLASS,
        ..Default::default()
    };
    // atom == 0 也可能是类已注册（重复 init 的防御），不视为失败——
    // CreateWindowExW 对已注册类照样可用。
    // SAFETY: `wnd_class` 是栈上完整初始化的 `WNDCLASSW`，window proc 是有效的
    // `extern "system"` 函数指针，类名指向静态字符串；调用期间结构体存活。
    unsafe { RegisterClassW(&wnd_class) };

    // SAFETY: 类名/窗口名是静态 NUL 结尾宽字符串，`hinstance` 来自成功的
    // `GetModuleHandleW`，父窗口为 `HWND_MESSAGE`；返回 `Result` 由 `.ok()?` 检查。
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            TRAY_CLASS,
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        )
    }
    .ok()?;
    // 0 = 注册失败。必须挡掉：`tray_wndproc` 用「消息号 == 存储值」匹配，而
    // `open_menu` 会自发 `WM_NULL`(=0)，两者一旦相等每次右键菜单收尾都会误触发
    // 一次重注册。
    // SAFETY: `w!` 是静态 NUL 结尾宽字符串；返回 0 表示注册失败（下一行判断）。
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    if taskbar_created != 0 {
        let _ = TASKBAR_CREATED_MSG.set(taskbar_created);
    }

    // SAFETY: `load_icon` 只做无指针前置条件的 Win32 查询，返回共享图标句柄。
    let icon = unsafe { load_icon() };
    // SAFETY: `hwnd` 来自成功的 `CreateWindowExW`；tip 的临时 `String` 在调用
    // 期间存活；`icon` 来自 `load_icon`；`notify` 的契约见其定义。
    let added = unsafe {
        notify(
            "add",
            hwnd,
            NIM_ADD,
            NIF_ICON | NIF_MESSAGE | NIF_TIP,
            Some(&menu::app_name_label()),
            icon,
        )
    };
    if !added {
        // 壳拒绝（explorer 未就绪等）：销毁窗口，返回 None 降级。
        // SAFETY: `hwnd` 来自成功的 `CreateWindowExW` 且尚未移交；只在此处销毁一次。
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return None;
    }
    // 不调 NIM_SETVERSION：v0（经典行为）的 tooltip 路径最可靠，
    // 而我们用不到 v4 的焦点语义。
    Some(WindowsTray { hwnd, icon })
}

/// 记录主窗口句柄（菜单标签的显隐判断用；不改变任何行为）。
pub(super) fn note_main_window(window: &gpui::Window) {
    if let Some(hwnd) = window_hwnd(window) {
        MAIN_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
    }
}

pub(super) fn show_window(window: &mut gpui::Window) {
    let Some(hwnd) = window_hwnd(window) else {
        return;
    };
    MAIN_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
    // 异步显示：`ShowWindow` 会在同线程**同步派发** WM_ACTIVATE / WM_SIZE /
    // WM_MOVE / WM_MOUSEMOVE 进我们自己的 wndproc，而本函数处在 App 借用期内
    // （托盘命令经 `cx.update(|cx| handle_command(..))` 执行）——gpui 的
    // on_input / on_resize / on_moved 会 `try_borrow_mut` 失败并被静默丢弃
    // （audit-2026-10-22 P3-19 实测 window.rs:1749/1685/1677）。
    // `ShowWindowAsync` 只把 show 请求 post 到消息队列，那些消息在消息循环里
    // 重新排队，届时没有任何借用。激活由调用方在下一拍补做（窗口那时才真的
    // 可见，SetForegroundWindow 才有效）。
    // SAFETY: `hwnd` 来自 `window_hwnd(window)` 的已验证 Win32 句柄；
    // `IsIconic`/`ShowWindowAsync` 只查询/投递该句柄，不保留指针。
    unsafe {
        // 最小化用 SW_RESTORE；最大化时不能用它——MSDN 规定 SW_RESTORE 会把
        // 目标还原到最大化之前的尺寸，最大化 + 关闭到托盘的用户每次唤回都会
        // 缩水。非最小化一律 SW_SHOW，保留最大化状态。
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindowAsync(hwnd, SW_SHOW);
        }
    }
}

pub(super) fn hide_window(window: &mut gpui::Window) {
    let Some(hwnd) = window_hwnd(window) else {
        return;
    };
    MAIN_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
    // 同 `show_window`：隐藏也是异步投递，避免同步派发在 App 借用期内重入
    // gpui 回调并被丢弃（audit-2026-10-22 P3-19）。隐藏的可见性判断
    // （`window_visible` / 菜单标签）都发生在用户操作时，晚一拍无妨。
    // SAFETY: `hwnd` 来自 `window_hwnd(window)` 的已验证 Win32 句柄；
    // `ShowWindowAsync` 只投递隐藏请求。
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

pub(super) fn window_visible(window: &mut gpui::Window) -> bool {
    let Some(hwnd) = window_hwnd(window) else {
        return false;
    };
    // SAFETY: `hwnd` 来自 `window_hwnd(window)` 的已验证 Win32 句柄；两个 API
    // 都只查询窗口状态，不解引用、不保留指针。
    unsafe { treat_as_visible(IsWindowVisible(hwnd).as_bool(), IsIconic(hwnd).as_bool()) }
}

/// 托盘显隐决策与菜单标签的**唯一**可见性口径。
///
/// `IsWindowVisible` 只看 `WS_VISIBLE`：最小化的窗口照样返回 true。把最小化当成
/// 可见，第一次点托盘图标会走「隐藏」（窗口本已最小化+隐藏，表现为点了没反应，
/// 要点两次才回来），菜单标签也会误报「隐藏窗口」。
fn treat_as_visible(visible: bool, iconic: bool) -> bool {
    visible && !iconic
}

/// 把主窗口拿到前台。只在**没有 App 借用**的主线程上下文调用（托盘显隐的
/// 下一拍任务）：此刻调用 `SetForegroundWindow` 同步派发进来的 WM_ACTIVATE
/// 会被 gpui 正常处理（借用拿得到），而不是像在 `cx.update` 里那样被丢弃。
/// 用主线程直调而不是 `Window::activate_window()`：后者在 gpui 里是
/// `executor.spawn` 到线程池上调 `SetActiveWindow`/`SetFocus`，跨线程的
/// SetFocus 对别的消息队列无效，前台并不可靠。
pub(super) fn focus_main_window() {
    let hwnd = HWND(MAIN_HWND.load(Ordering::Relaxed) as *mut _);
    // 缓存的句柄可能已陈旧（主窗被销毁后重建、或退出期）且句柄值会被同进程其它
    // 窗口复用：不校验就会把前台给到无关窗口。
    // SAFETY: `hwnd` 是 `MAIN_HWND` 缓存值（null 已先判）；`IsWindow` 只查询
    // 句柄是否有效，不解引用、不保留指针。
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    // SAFETY: `hwnd` 刚经 `IsWindow` 验证仍有效；调用不保留指针。
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
}

/// 第二次启动：定位运行中实例的 message-only 窗口并投递激活消息。
/// 定位必须走 `FindWindowExW` 且父窗口给 `HWND_MESSAGE`——message-only 窗口
/// 不在顶层窗口表里，`FindWindowW` 对它永远查空（2026-10-25 修复的正是
/// 这个：唤回失效回落到弹窗）。
/// 前台锁处理：本进程（用户刚启动、是前台）授权目标进程设置前台。
pub(super) fn activate_existing_instance() -> bool {
    // SAFETY: `FindWindowExW` 以 `HWND_MESSAGE` 父窗口与静态类名查询，句柄来自
    // 系统查询；`GetWindowThreadProcessId` 写栈上 `pid`；`AllowSetForegroundWindow`
    // 只接受进程 id；`PostMessageW` 只投递消息，不保留指针。
    unsafe {
        // 首实例的托盘壳要等主窗创建后的延迟任务才注册（装配窗口 ~1-2s）：
        // 二次启动撞进窗口期时 FindWindowExW 查空——短暂重试几轮越过装配窗
        // 口，而不是把用户引到误导性的「已在运行」对话框然后 exit(0)（R30
        // main.rs 深审；互斥量在 main_inner 一开始就被首实例占住，查到即是
        // 真在运行）。重试耗尽仍查空才回落对话框。
        let mut hwnd = None;
        for _ in 0..7 {
            match FindWindowExW(Some(HWND_MESSAGE), None, TRAY_CLASS, PCWSTR::null()) {
                Ok(found) => {
                    hwnd = Some(found);
                    break;
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(300)),
            }
        }
        let Some(hwnd) = hwnd else {
            return false;
        };
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        PostMessageW(Some(hwnd), WM_APP_ACTIVATE, WPARAM(0), LPARAM(0)).is_ok()
    }
}

fn window_hwnd(window: &gpui::Window) -> Option<HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // UFCS 显式选 trait 方法：gpui::Window 另有同名 inherent 方法
    // （返回 AnyWindowHandle），直接点调用会解析到它。
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    Some(HWND(win32.hwnd.get() as *mut _))
}

unsafe fn load_icon() -> Option<HICON> {
    // SAFETY: `PCWSTR(null)` 请求当前模块句柄；返回 `Result` 由 `?` 检查。
    let hinstance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null()).ok()?.0 });
    // SAFETY: 常量索引查询系统度量，无指针前置条件。
    let cx = unsafe { GetSystemMetrics(SM_CXSMICON) };
    // SAFETY: 同上。
    let cy = unsafe { GetSystemMetrics(SM_CYSMICON) };
    // 资源 id 1 = assets/icon.rc 的 `1 ICON "app.ico"`（embed-resource 已
    // 把它链进 exe）。LR_SHARED：共享图标无需 DestroyIcon。
    //
    // `PCWSTR(1 as *const u16)` 是 MAKEINTRESOURCE(1)：指针位置承载的是
    // 整数资源 id 而非地址，windows-rsc文档里的标准写法。
    // clippy::manual_dangling_ptr 在此为误报（建议的
    // `std::ptr::dangling::<u16>()` 语义是"对齐地址 2"，会传错 id）。
    #[allow(clippy::manual_dangling_ptr)]
    // SAFETY: `hinstance` 来自 `GetModuleHandleW`；`PCWSTR(1 as *const u16)` 是
    // MAKEINTRESOURCE(1) 的标准写法（资源 id 1 由 `icon.rc` 链入 exe）；尺寸是
    // 系统小图标；`LR_SHARED` 表示共享图标、无需 `DestroyIcon`；返回 `Result`
    // 由 `.ok()?` 检查。
    let icon = unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            cx,
            cy,
            LR_SHARED,
        )
    }
    .ok()?;
    Some(HICON(icon.0))
}

/// `Shell_NotifyIconW` 薄封装：统一填公共字段，按需写 tip / icon。
///
/// `kind` 只进日志。之前没有它，事故取证时无法区分「`NIM_ADD` 被拒」与
/// 「`NIM_MODIFY` 被拒」，只能靠 `tip_len` 与相邻日志反推（见 `ShellRecovery`）。
unsafe fn notify(
    kind: &'static str,
    hwnd: HWND,
    message: NOTIFY_ICON_MESSAGE,
    flags: NOTIFY_ICON_DATA_FLAGS,
    tip: Option<&str>,
    icon: Option<HICON>,
) -> bool {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ID,
        uFlags: flags,
        uCallbackMessage: WM_APP_CALLBACK,
        ..Default::default()
    };
    if let Some(icon) = icon {
        nid.hIcon = icon;
    }
    if let Some(tip) = tip {
        write_tip(&mut nid.szTip, tip);
    }
    let started = Instant::now();
    // SAFETY: `nid` 是栈上完整初始化的 `NOTIFYICONDATAW`（`cbSize` 正确、
    // `hwnd` 有效、tip 已写入），调用期间存活；返回 bool。
    let ok = unsafe { Shell_NotifyIconW(message, &nid).as_bool() };
    let elapsed = started.elapsed();
    // 诊断：tooltip 不显示的排查靠这几行（kind/flags/tip 长度 + 结果）。
    // meliora.log 里 grep "tray shell"。失败意味着这次 IPC 没被壳接受（最常见
    // 是注册已不在），必须到 warn 才不会被淹没在每次切歌的刷新日志中。
    if !ok {
        // SAFETY: Win32 线程局部查询，无参数；必须在失败的
        // `Shell_NotifyIconW` 之后立即读，这里正是如此。
        let err = unsafe { GetLastError() };
        tracing::warn!(
            target: "tray",
            ?err,
            kind,
            flags = flags.0,
            tip_len = tip.map(str::len),
            "tray shell: Shell_NotifyIconW failed"
        );
    } else {
        // elapsed 进成功日志：每条既有 ok 行都成为计时样本，慢调用频率面
        // 不用等超线告警也能从分布里读出来。
        tracing::debug!(
            target: "tray",
            kind,
            tip_len = tip.map(str::len),
            elapsed_ms = elapsed.as_secs_f64() * 1000.0,
            "tray shell: Shell_NotifyIconW ok"
        );
    }
    if elapsed >= SHELL_NOTIFY_SLOW {
        tracing::warn!(
            target: "tray",
            kind,
            elapsed_ms = elapsed.as_secs_f64() * 1000.0,
            "tray shell: Shell_NotifyIconW blocked the caller"
        );
    }
    ok
}

fn write_tip(buf: &mut [u16; 128], text: &str) {
    let mut count = 0;
    // take(127)：末位留给 NUL。非 BMP 字符（如 emoji）在 UTF-16 里是代理对，
    // 第 127 位恰好是高代理时整对放下不——宁可少一个字也不留下拆半的孤立
    // 代理（tooltip 会渲染成替换符）。
    for unit in text.encode_utf16().take(127) {
        if count + 1 == 127 && (0xD800..0xDC00).contains(&unit) {
            break;
        }
        buf[count] = unit;
        count += 1;
    }
    buf[count] = 0;
}

fn send(command: TrayCommand) {
    if let Some(tx) = TRAY_TX.get() {
        let _ = tx.send(command);
    }
}

/// message-only 窗口的 WndProc（主线程）。
unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: WndProc 由系统在拥有窗口的线程调用，参数由系统保证有效；
    // `wparam`/`lparam` 按消息类型解释；`DefWindowProcW` 兜底未处理消息；
    // 不保留指针到调用外。
    unsafe {
        match msg {
            WM_APP_CALLBACK => {
                // lparam 的低位字是鼠标事件。
                match lparam.0 as u32 & 0xFFFF {
                    x if x == WM_LBUTTONUP => send(TrayCommand::ToggleWindow),
                    x if x == WM_MBUTTONUP => send(TrayCommand::PlayPause),
                    x if x == WM_RBUTTONUP => open_menu(hwnd),
                    // 键盘路径（Shift+F10 / 菜单键）走的不是鼠标抬起：不映射就只剩
                    // 鼠标能开菜单，纯键盘用户的「设置/退出」入口丢失。
                    x if x == WM_CONTEXTMENU => open_menu(hwnd),
                    _ => {}
                }
                LRESULT(0)
            }
            // explorer 重启的广播。message-only 窗口收不到它（模块文档引了 MSDN
            // 原文），所以这条只是保险：窗口类型若改成顶层隐藏窗它会立即生效。
            // 真正的检测在 `service_shell_recovery` 的心跳探针里。
            m if Some(m) == TASKBAR_CREATED_MSG.get().copied() => {
                arm_reregister();
                LRESULT(0)
            }
            // 第二次启动的唤回请求。
            WM_APP_ACTIVATE => {
                send(TrayCommand::ShowWindow);
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// 右键菜单：`TPM_RETURNCMD` 同步返回选中项 id（免去 WM_COMMAND 与消息
/// 循环时序问题），配合前台舞蹈保证菜单点击窗外能正确消失。
unsafe fn open_menu(hwnd: HWND) {
    // 菜单开着时的再次右键不弹第二张（TrackPopupMenu 嵌套模态循环重入面，
    // 见 MENU_OPEN）。
    if MENU_OPEN
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let _menu_guard = MenuOpenGuard;
    // SAFETY: `CreatePopupMenu` 无参数，返回 `Result` 由 let-else 检查。
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    append_item(menu, &menu::play_pause_label(), IDM_PLAY_PAUSE);
    append_item(menu, &menu::previous_label(), IDM_PREVIOUS);
    append_item(menu, &menu::next_label(), IDM_NEXT);
    // SAFETY: `menu` 来自成功的 `CreatePopupMenu`；分隔符无文本，null
    // `PCWSTR` 合法。
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    let toggle_label = if main_window_visible() {
        tr!("TRAY_HIDE", "Hide Window").to_string()
    } else {
        tr!("TRAY_SHOW", "Show Window").to_string()
    };
    append_item(menu, &toggle_label, IDM_TOGGLE);
    // SAFETY: 同上；分隔符无文本。
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    append_item(menu, &menu::settings_label(), IDM_SETTINGS);
    append_item(menu, &menu::quit_label(), IDM_QUIT);

    let mut point = POINT::default();
    // SAFETY: `point` 是栈上可写 `POINT`，调用期间有效。
    let _ = unsafe { GetCursorPos(&mut point) };
    // TrackPopupMenu 要求 owner 窗口暂时成为前台，否则菜单不消失/不吃点击；
    // 收尾的 WM_NULL 是配套的标准动作。
    // SAFETY: `hwnd` 是有效的 message-only owner 窗口句柄；调用不保留指针。
    let _ = unsafe { SetForegroundWindow(hwnd) };
    // SAFETY: `menu` 来自成功的 `CreatePopupMenu`；坐标来自 `GetCursorPos`；
    // owner `hwnd` 有效；`TPM_RETURNCMD` 同步返回，不保留指针。
    let chosen = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            hwnd,
            None,
        )
    };
    // SAFETY: owner `hwnd` 有效；消息/参数为常量，不保留指针。
    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    // SAFETY: `menu` 来自 `CreatePopupMenu` 且只在这里销毁一次。
    let _ = unsafe { DestroyMenu(menu) };

    match chosen.0 as usize {
        IDM_PLAY_PAUSE => send(TrayCommand::PlayPause),
        IDM_PREVIOUS => send(TrayCommand::Previous),
        IDM_NEXT => send(TrayCommand::Next),
        IDM_TOGGLE => send(TrayCommand::ToggleWindow),
        IDM_SETTINGS => send(TrayCommand::OpenSettings),
        IDM_QUIT => send(TrayCommand::Quit),
        _ => {}
    }
}

fn append_item(menu: HMENU, text: &str, id: usize) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` 是本地 NUL 结尾 UTF-16 缓冲，调用期间存活；`AppendMenuW`
    // 复制字符串，不保留指针。
    let _ = unsafe { AppendMenuW(menu, MF_STRING, id, PCWSTR(wide.as_ptr())) };
}

fn main_window_visible() -> bool {
    let raw = MAIN_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    let hwnd = HWND(raw as *mut _);
    // 与 `window_visible` 同一口径；句柄失活则当不可见（菜单标签回退到安全方向）。
    // SAFETY: `hwnd` 来自 `MAIN_HWND` 缓存且刚经 `IsWindow` 校验；两个 API
    // 都只查询窗口状态，不解引用、不保留指针。
    unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && treat_as_visible(IsWindowVisible(hwnd).as_bool(), IsIconic(hwnd).as_bool())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最小化不得被当成可见：否则第一次点托盘图标走「隐藏」而不是唤回，
    /// 用户看到的是「点了没反应，要点两次」。
    #[test]
    fn minimized_window_is_not_visible() {
        assert!(treat_as_visible(true, false));
        assert!(!treat_as_visible(true, true));
        assert!(!treat_as_visible(false, false));
        assert!(!treat_as_visible(false, true));
    }

    /// 退避阶梯：200ms 起步、倍增、10s 封顶；放弃前累计 562.4s（约 9.4 分钟），
    /// 必须明显长于 explorer 重启的实际耗时，否则自愈会在壳回来之前就停手。
    #[test]
    fn reregister_backoff_ladder_is_bounded() {
        assert_eq!(reregister_delay(0), Duration::from_millis(200));
        assert_eq!(reregister_delay(1), Duration::from_millis(400));
        assert_eq!(reregister_delay(5), Duration::from_millis(6400));
        assert_eq!(reregister_delay(6), REREGISTER_BACKOFF_MAX);
        assert_eq!(reregister_delay(u32::MAX), REREGISTER_BACKOFF_MAX);

        let total: Duration = (1..=REREGISTER_MAX_ATTEMPTS)
            .map(reregister_delay)
            .fold(Duration::ZERO, |acc, delay| acc + delay);
        assert_eq!(total.as_millis(), 562_400);
    }

    #[test]
    fn write_tip_terminates_truncates_and_keeps_surrogate_pairs_whole() {
        let mut buf = [7u16; 128];

        // 短文本：NUL 紧随内容，其余缓冲原样
        write_tip(&mut buf, "音乐");
        assert_eq!(&buf[..5], &['音' as u16, '乐' as u16, 0, 7, 7]);

        // 恰好 127 单元：NUL 落在末位
        let text: String = "曲".repeat(127); // BMP 字符，每字 1 单元
        write_tip(&mut buf, &text);
        assert_eq!(buf[126], '曲' as u16);
        assert_eq!(buf[127], 0);

        // 长文本截断：UTF-16 单元数封顶 127 + NUL，不 panic
        let long: String = "长".repeat(300);
        write_tip(&mut buf, &long);
        assert_eq!(buf[126], '长' as u16);
        assert_eq!(buf[127], 0);

        // 代理对完整性：第 127 位是高代理时整对放弃（🎶 是 2 单元的非 BMP 字符）
        let mut buf2 = [0u16; 128];
        let text = format!("{}🎶", "曲".repeat(126));
        write_tip(&mut buf2, &text);
        assert_eq!(buf2[125], '曲' as u16);
        // 高代理不得出现在 126 位（那会把代理对拆半）
        assert!(
            !(0xD800..0xDC00).contains(&buf2[126]),
            "代理对被拆半: {:#x}",
            buf2[126]
        );
        assert_eq!(buf2[126], 0);
    }
}
