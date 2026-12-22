//! Persistent state: user settings and the capture history index.

mod config;
mod fs;
mod history;
mod legacy;
mod paths;

pub use config::{
    AnnotationConfig, AnnotationStyle, AnnotationTool, CaptureConfig, Config, ConfigStore,
    GeneralConfig, HistoryConfig, Hotkeys, ImageFormat, ImageWatermarkConfig, OcrConfig,
    RecordingConfig, TextWatermarkConfig, ThemePreference, WatermarkConfig, WatermarkElement,
    WatermarkKind, WatermarkPlacement, WatermarkPreset, WatermarkTarget, WatermarkTemplate,
    watermark_limits,
};
pub use history::{EntryKind, History, HistoryEntry, Limits, NewEntry};
pub use legacy::LegacyRunning;
pub use paths::AppDirs;
