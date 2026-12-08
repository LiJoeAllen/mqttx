//! MQTTX 核心库：数据模型、持久化、MQTT 引擎与 i18n。
//!
//! 本 crate 不依赖 GPUI / Sentry，供桌面应用与 `mqttx-cli` 共用。

// 语言包编译期内嵌（key = 语义标识符，en/zh-CN 并排）；miss 回退 en。
rust_i18n::i18n!("locales", fallback = "en");

pub mod agent;
pub mod aliyun;
pub mod i18n;
pub mod model;
pub mod mqtt;
pub mod store;
