// Baidu Netdisk Rust Library
// 百度网盘 Rust 客户端核心库

// 认证模块
pub mod auth;

// 配置管理模块
pub mod config;

// Web服务器模块
pub mod server;

// 签名算法模块
pub mod sign;

// 🔥 网盘API模块
pub mod netdisk;

// 🔥 媒体在线预览(文本直读 / 视频流 Range / 字幕发现)
pub mod media;

// 下载引擎模块
pub mod downloader;

// 上传引擎模块
pub mod uploader;

// 本地文件系统浏览模块
pub mod filesystem;

// 转存模块
pub mod transfer;

// 🔥 公共模块（CDN刷新检测机制等）
pub mod common;

// 🔥 任务持久化模块
pub mod persistence;

// 🔥 日志系统模块
pub mod logging;

// 🔥 自动备份模块
pub mod autobackup;

// 🔥 加密模块（通用）
pub mod encryption;

// 🔥 任务槽池模块（下载和上传共用）
pub mod task_slot_pool;

// 🔥 Web 访问认证模块
pub mod web_auth;

// 🔥 分享同步模块（订阅第三方分享并持续同步）
pub mod share_sync;

// 应用内更新（检测 / 下载校验 / 替换安装并重启）
pub mod update;

// 🔥 服务器启动模块（可被独立二进制和 Tauri 应用共用）
pub mod server_setup;

// 导出服务器启动函数
pub use server_setup::{bootstrap, start_server, Bootstrap};

// 导出常用类型
pub use auth::{LoginRequest, LoginResponse, QRCode, QRCodeStatus, UserAuth};
pub use config::AppConfig;
pub use downloader::{DownloadManager, DownloadTask, TaskStatus};
pub use netdisk::{FileItem, NetdiskClient};
pub use server::AppState;
pub use sign::{generate_devuid, LocateSign};
pub use uploader::{
    PcsServerHealthManager, RapidUploadChecker, RapidUploadHash, UploadEngine, UploadManager,
    UploadTask, UploadTaskStatus,
};

// 导出转存相关类型
pub use transfer::{
    ShareLink, SharePageInfo, SharedFileInfo, TransferError, TransferManager, TransferResult,
    TransferStatus, TransferTask,
};

// 🔥 导出CDN刷新相关类型
pub use common::{
    ProxyConfig, ProxyType, RefreshCoordinator, RefreshCoordinatorConfig, SpeedAnomalyConfig,
    SpeedAnomalyDetector, StagnationConfig, ThreadStagnationDetector,
};

// 🔥 导出持久化相关类型
pub use config::PersistenceConfig;
pub use persistence::{TaskMetadata, TaskPersistenceInfo, TaskType, WalRecord};

// 🔥 导出任务槽池相关类型
pub use task_slot_pool::{TaskSlot, TaskSlotPool, TaskSlotType, TaskPriority, SlotTouchThrottler, STALE_WARNING_THRESHOLD, STALE_RELEASE_THRESHOLD, CLEANUP_INTERVAL};
