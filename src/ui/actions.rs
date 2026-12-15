//! 全局快捷键和菜单共用的动作类型。视图只依赖动作，处理器由启动装配注册。
use gpui::actions;

actions!(
    meliora,
    [Quit, About, CloseWindow, Search, Settings, OpenEqualizer]
);
actions!(meliora, [OpenThemeFolder]);

// 输入框也派发此动作，共用 ui-core 声明的类型。
pub use meliora_ui_core::components::input::PlayPause;
actions!(
    player,
    [
        Next,
        Previous,
        ShuffleAll,
        StopAfterCurrent,
        ToggleImmersive
    ]
);
actions!(scan, [ForceScan, Scan]);
// 调试演示动作只在 debug 构建注册：keybinds.json 的 alt-shift-t 绑定在
// release 下落到无处理器的动作名上（空操作），普通用户不再可能按出测试 toast
#[cfg(debug_assertions)]
actions!(debug, [TestToast]);
actions!(meliora, [HideSelf, HideOthers, ShowAll]);
actions!(help, [Issues]);
actions!(queue, [Undo]);
actions!(library, [NavigateBack, NavigateForward, EscapeBack]);
