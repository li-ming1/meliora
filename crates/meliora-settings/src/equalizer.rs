use serde::{Deserialize, Deserializer, Serialize};

/// 均衡器频段的最大数量。
pub const MAX_EQ_BANDS: usize = 16;

// 频段取值域：设置层校验与播放层 DSP 共用，唯一属主在设置侧（类型与钳位的
// 定义点），播放层经 crate::settings 反向导入。Phase B1 拆分自
// playback/dsp/equalizer.rs（原注释随迁）。
pub const MIN_FREQUENCY: f64 = 10.0;
/// 计算系数时还会进一步钳位到 0.45 × 采样率。
pub const MAX_FREQUENCY: f64 = 30_000.0;
pub const MAX_GAIN_DB: f64 = 24.0;
pub const MIN_Q: f64 = 0.1;
pub const MAX_Q: f64 = 40.0;

/// 有限值钳位到区间内，非有限值（NaN/±inf，只会来自损坏的设置文件）回落。
/// 播放层 DSP 的 cook 路径用的也是这一条——原先有两份逐字相同的副本，
/// Phase B1 起由这里统一供给。
#[inline]
pub fn clamp_finite(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

/// 单个均衡器频段的滤波器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EqBandKind {
    /// Peaking 滤波器，唯一使用 `gain_db` 的类型。
    #[default]
    Bell,
    LowPass,
    HighPass,
    BandPass,
    Notch,
}

impl EqBandKind {
    /// 该类型的频段是否会施加它的 `gain_db`。
    pub fn has_gain(self) -> bool {
        matches!(self, Self::Bell)
    }

    /// 该类型频段的初始 Q；通带用 Butterworth。
    pub fn default_q(self) -> f64 {
        match self {
            Self::Bell => 1.0,
            Self::LowPass | Self::HighPass => std::f64::consts::FRAC_1_SQRT_2,
            Self::BandPass | Self::Notch => 4.0,
        }
    }
}

/// 单个参数化均衡器频段。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqBandSettings {
    #[serde(deserialize_with = "crate::deserialize_lenient")]
    pub kind: EqBandKind,
    /// 中心/转折频率，单位 Hz。
    pub frequency: f64,
    /// 增益，单位 dB。只有 `Bell` 用到，但无论如何都序列化，好让切换类型时能往返。
    pub gain_db: f64,
    pub q: f64,
    pub enabled: bool,
}

impl EqBandSettings {
    /// 磁盘设置和运行时平滑目标共用的取值域。采样率上限由 DSP 在计算系数时应用。
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            frequency: clamp_finite(self.frequency, MIN_FREQUENCY, MAX_FREQUENCY, MIN_FREQUENCY),
            gain_db: clamp_finite(self.gain_db, -MAX_GAIN_DB, MAX_GAIN_DB, 0.0),
            q: clamp_finite(self.q, MIN_Q, MAX_Q, 1.0),
            ..self
        }
    }
}

impl Default for EqBandSettings {
    fn default() -> Self {
        Self {
            kind: EqBandKind::Bell,
            frequency: 1_000.0,
            gain_db: 0.0,
            q: 1.0,
            enabled: true,
        }
    }
}

/// 参数化均衡器设置。既是给 DSP 的线格式，也是 UI 的工作态。
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct EqualizerSettings {
    /// 全局旁路。
    pub enabled: bool,
    /// 按曲线的峰值提升量对输出做衰减，让频段增益无法造成削波。
    pub volume_compensation: bool,
    pub bands: Vec<EqBandSettings>,
}

impl EqualizerSettings {
    pub fn sanitize(&mut self) {
        for band in &mut self.bands {
            *band = band.sanitized();
        }
    }
}

impl<'de> Deserialize<'de> for EqualizerSettings {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Raw {
            enabled: bool,
            volume_compensation: bool,
            bands: Vec<EqBandSettings>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let mut settings = Self {
            enabled: raw.enabled,
            volume_compensation: raw.volume_compensation,
            bands: raw.bands,
        };
        // 手工编辑过的文件可能带着越界值
        settings.sanitize();
        Ok(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clamps_into_dsp_ranges() {
        let mut config = EqualizerSettings {
            enabled: true,
            bands: vec![EqBandSettings {
                frequency: -5.0,
                gain_db: 90.0,
                q: -1.0,
                ..Default::default()
            }],
            ..Default::default()
        };
        config.sanitize();
        let band = &config.bands[0];
        assert_eq!(band.frequency, MIN_FREQUENCY);
        assert_eq!(band.gain_db, MAX_GAIN_DB);
        assert_eq!(band.q, MIN_Q);
    }

    #[test]
    fn sanitize_repairs_non_finite_values() {
        let mut config = EqualizerSettings {
            enabled: true,
            bands: vec![EqBandSettings {
                frequency: f64::NAN,
                gain_db: f64::INFINITY,
                q: f64::NEG_INFINITY,
                ..Default::default()
            }],
            ..Default::default()
        };
        config.sanitize();
        let band = &config.bands[0];
        assert_eq!(band.frequency, MIN_FREQUENCY);
        assert_eq!(band.gain_db, 0.0);
        assert_eq!(band.q, 1.0);
    }

    #[test]
    fn deserialize_sanitizes_bands() {
        let config: EqualizerSettings =
            serde_json::from_str(r#"{"enabled":true,"bands":[{"frequency":-5.0,"q":-1.0}]}"#)
                .unwrap();
        let band = &config.bands[0];
        assert_eq!(band.frequency, MIN_FREQUENCY);
        assert_eq!(band.q, MIN_Q);
    }

    #[test]
    fn deserialize_defaults_missing_fields() {
        let config: EqualizerSettings = serde_json::from_str("{}").unwrap();
        assert!(!config.enabled);
        assert!(!config.volume_compensation);
        assert!(config.bands.is_empty());
    }

    #[test]
    fn volume_compensation_round_trips() {
        let config = EqualizerSettings {
            volume_compensation: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let parsed: EqualizerSettings = serde_json::from_str(&json).unwrap();
        assert!(parsed.volume_compensation);
    }
}
