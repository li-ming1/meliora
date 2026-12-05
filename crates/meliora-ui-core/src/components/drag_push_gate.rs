//! 拖动推送的合并闸：鼠标移动以 125–1000 Hz 到达，而每一次向下游推值都要重跑一整条
//! 链——EQ 侧把配置克隆进 DSP 通道并重跑补偿网格与曲线重采样，播放命令侧往播放线程
//! 发一条 SetVolume / 跳转定位。闸把推送合并到约 30 Hz，并去掉重复值。
//!
//! 三条规则（旋钮、EQ 频段图、滑条此前各写一份，且已经互相漂移——频段图每次松手都
//! 无条件补发一次，滑条只按时间节流、不按值去重）：
//!
//! 1. **拖动期间**（[`DragPushGate::admit`]）：距上次推送满一个间隔、且值与上次推送
//!    不同才放行；
//! 2. **松开时补尾**（[`DragPushGate::flush`]）：间隔内被合并掉的最后一次移动要补发
//!    ——这次拖动期间推过、且尾值与上次推送不同才放行，不看间隔；
//! 3. **每次拖动从全新的推送预算开始**（[`DragPushGate::reset`]）。
//!
//! 闸只持有**状态**（最后一次推送），间隔由调用方每次决策时传入——策略归调用方。
//! 滑条的 `change_interval` 是逐帧属性（事件闭包逐帧捕获），它的拖动状态却按 `id`
//! 键控、只创建一次：间隔存进状态就会把首帧的取值冻住。
//!
//! 时间由调用方传入，规则是纯逻辑，测试不需要窗口（见本文件 `mod tests`）。闸自身
//! 不分配：值内联存在 `Option<(Instant, T)>` 里，记一笔只是 `T::clone`（三个调用方的
//! 载荷都是 `Copy`，即一次复制），鼠标移动处理器上零堆分配。
//!
//! 调用约定：在持有状态借用的闭包里只做决策（两个决策方法都借用值、返回 `bool`，
//! 值始终由调用方自己持有），**出了借用再调下游回调**——回调会触发重绘并重入同一份
//! 状态，持着借用调它会撞 `RefCell`。

use std::time::{Duration, Instant};

/// 拖动向下游推送的合并间隔（约 30 Hz）：旋钮与 EQ 频段图每次决策都传它，滑条经
/// `change_interval` 传入。三处共用一个值，调它只改这一处。
pub const DRAG_PUSH_INTERVAL: Duration = Duration::from_millis(33);

/// 一次拖动内的推送合并闸；值的类型 `T` 是推给下游的那份载荷（相等即视为重复）。
#[derive(Clone)]
pub struct DragPushGate<T> {
    /// 本次拖动里最后一次推出去的 `(时刻, 值)`；`None` = 还没推过。
    last: Option<(Instant, T)>,
}

impl<T> Default for DragPushGate<T> {
    /// 还没推过任何值。
    fn default() -> Self {
        Self { last: None }
    }
}

impl<T> DragPushGate<T> {
    pub const fn new() -> Self {
        Self { last: None }
    }

    /// 一次拖动开始时清空：下一次拖动从全新的推送预算开始。
    pub fn reset(&mut self) {
        self.last = None;
    }
}

impl<T: Clone + PartialEq> DragPushGate<T> {
    /// 记下一次已经推出去的值（例如按下时立即发出的那一发），让它参与之后的计时与去重。
    pub fn record(&mut self, now: Instant, value: &T) {
        self.last = Some((now, value.clone()));
    }

    /// 拖动期间的推送决策：距上次推送满 `interval`、且值有变才放行，放行即记账。
    pub fn admit(&mut self, now: Instant, interval: Duration, value: &T) -> bool {
        let due = self
            .last
            .as_ref()
            .is_none_or(|(at, _)| now.duration_since(*at) >= interval);
        self.push_if(due, now, value)
    }

    /// 松开时补尾：这次拖动期间推过、且尾值与上次推送不同才放行（不看间隔）。
    pub fn flush(&mut self, now: Instant, value: &T) -> bool {
        self.push_if(self.last.is_some(), now, value)
    }

    fn push_if(&mut self, allowed: bool, now: Instant, value: &T) -> bool {
        let unchanged = self.last.as_ref().is_some_and(|(_, last)| last == value);
        if !allowed || unchanged {
            return false;
        }
        self.last = Some((now, value.clone()));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// 固定种子的 LCG（不引新依赖）：失败可复现。
    struct Lcg(u64);

    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }
    }

    const INTERVAL: Duration = Duration::from_millis(33);

    #[test]
    fn first_move_pushes_immediately_and_starts_the_clock() {
        let base = Instant::now();
        let mut gate = DragPushGate::<f64>::default();
        assert!(gate.admit(base, INTERVAL, &1.0));
        // 紧接着的第二次移动落在间隔内：合并掉
        assert!(!gate.admit(base + ms(32), INTERVAL, &2.0));
        // 满 33ms（含）即到点
        assert!(gate.admit(base + ms(33), INTERVAL, &2.0));
    }

    #[test]
    fn unchanged_value_is_not_pushed_even_when_due() {
        let base = Instant::now();
        let mut gate = DragPushGate::<u32>::default();
        assert!(gate.admit(base, INTERVAL, &7));
        // 同一像素内抖动：值没变就不重跑下游，哪怕早已到点
        assert!(!gate.admit(base + ms(1_000), INTERVAL, &7));
        assert!(gate.admit(base + ms(1_000), INTERVAL, &8));
    }

    #[test]
    fn the_interval_passed_on_each_call_is_the_one_that_counts() {
        let base = Instant::now();
        let mut gate = DragPushGate::<u8>::default();
        assert!(gate.admit(base, ms(1), &1));
        // 同一个闸，换 2ms 档：按这次传入的间隔判定（滑条逐帧换档依赖这一点）
        assert!(!gate.admit(base + ms(1), ms(2), &2));
        assert!(gate.admit(base + ms(2), ms(2), &2));
    }

    #[test]
    fn flush_emits_the_tail_unless_it_matches_the_last_push() {
        let base = Instant::now();
        let mut gate = DragPushGate::<f64>::default();
        assert!(gate.admit(base, INTERVAL, &0.25));
        // 间隔内的最后一次移动被合并掉了，松手时必须补发（不看间隔）
        assert!(!gate.admit(base + ms(5), INTERVAL, &0.5));
        assert!(gate.flush(base + ms(6), &0.5));
        // 尾值与上次推送相同：没有东西被合并掉，不补
        assert!(!gate.flush(base + ms(7), &0.5));
    }

    #[test]
    fn flush_without_a_push_in_this_drag_emits_nothing() {
        let base = Instant::now();
        let mut gate = DragPushGate::<f64>::default();
        // 按下即松开（没有可推的移动）：不凭空放行一个值
        assert!(!gate.flush(base, &0.5));
    }

    #[test]
    fn reset_gives_the_next_drag_a_fresh_budget() {
        let base = Instant::now();
        let mut gate = DragPushGate::<f64>::default();
        assert!(gate.admit(base, INTERVAL, &1.0));
        gate.reset();
        // 新一次拖动的第一下移动立即放行，不受上一次拖动的时间与值影响
        assert!(gate.admit(base + ms(1), INTERVAL, &1.0));
    }

    #[test]
    fn record_seeds_the_clock_and_dedupe_for_press_then_drag() {
        let base = Instant::now();
        let mut gate = DragPushGate::<f64>::default();
        // 按下时控件已经直接发过 0.4；之后的移动要按它计时与去重
        gate.record(base, &0.4);
        assert!(!gate.admit(base + ms(1), INTERVAL, &0.4));
        assert!(!gate.admit(base + ms(1), INTERVAL, &0.6));
        // 松手：0.6 从没发出去过，必须补
        assert!(gate.flush(base + ms(2), &0.6));
        assert!(!gate.flush(base + ms(3), &0.6));
    }

    /// 载荷不必是 `Copy`：频段图推的是三元组，这里用 `String` 再压一遍借用签名。
    #[test]
    fn non_copy_payloads_are_supported() {
        let base = Instant::now();
        let mut gate = DragPushGate::<String>::default();
        let first = String::from("a");
        assert!(gate.admit(base, INTERVAL, &first));
        assert!(!gate.admit(base + ms(100), INTERVAL, &String::from("a")));
        assert!(gate.flush(base + ms(101), &String::from("b")));
    }

    /// 模型对照：随机操作流下，闸的每次决策与「按三条规则从头推演」的模型逐条一致。
    /// 模型只看自己的推送历史、不读闸的输出；它保存整段历史而闸只留最后一笔，
    /// 逐条相等即说明「只留最后一笔」是够的。
    #[test]
    fn randomized_operations_match_the_written_rules() {
        let interval = ms(20);
        let base = Instant::now();
        let mut gate = DragPushGate::<f64>::new();
        // (时刻, 值) 的整段推送历史；reset 即清空。
        let mut history: Vec<(Instant, f64)> = Vec::new();
        let mut rng = Lcg(0x5EED_1234_ABCD_0001);
        let mut clock = Duration::ZERO;
        let mut pushes = 0usize;

        for _ in 0..4_000 {
            // 时间只往前走：每步推进 0..=60ms
            clock += ms(u64::from(rng.next_u32() % 61));
            let now = base + clock;
            // 值取自很小的集合，制造大量重复
            let value = f64::from(rng.next_u32() % 4);
            if rng.next_u32().is_multiple_of(8) {
                gate.reset();
                history.clear();
                continue;
            }
            if rng.next_u32().is_multiple_of(8) {
                gate.record(now, &value);
                history.push((now, value));
                continue;
            }
            let is_flush = rng.next_u32() % 2 == 1;
            let pushed = if is_flush {
                gate.flush(now, &value)
            } else {
                gate.admit(now, interval, &value)
            };

            // 模型：规则 1（admit 要到点）、规则 2（flush 要推过），两者都要求值有变
            let last = history.last().copied();
            let changed = last.is_none_or(|(_, v)| v != value);
            let allowed = if is_flush {
                last.is_some()
            } else {
                last.is_none_or(|(at, _)| now.duration_since(at) >= interval)
            };
            assert_eq!(
                pushed,
                changed && allowed,
                "op={} clock={clock:?} value={value}",
                if is_flush { "flush" } else { "admit" }
            );
            if pushed {
                history.push((now, value));
                pushes += 1;
            }
        }
        // 随机流确实走到了「放行」分支，而不是两边恒 false 的空对照
        assert!(pushes > 500, "随机流放行次数过少：{pushes}");
    }
}
