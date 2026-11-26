//! 配置数据类型 (unit / service / install / win / 加载结果).

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// `SYSD_LOG_FILE_BYTE` 默认值 (100 MB)
pub const SYSD_LOG_FILE_BYTE_DEFAULT: u64 = 100 * 1024 * 1024;

/// `SYSD_LOG_CLEAN_M` 默认值 (60 分钟)
pub const SYSD_LOG_CLEAN_M_DEFAULT: Duration = Duration::from_secs(60 * 60);

/// `SYSD_LOG_CLEAN_SIZE_S` 默认值 (600 秒, 即 10 分钟)
pub const SYSD_LOG_CLEAN_SIZE_S_DEFAULT: Duration = Duration::from_secs(600);

/// `SYSD_LOG_RETENTION_M` 默认值 (4320 分钟, 即 72 小时)
pub const SYSD_LOG_RETENTION_M_DEFAULT: Duration = Duration::from_secs(4320 * 60);

/// `SYSD_LOG_TOTAL_BYTE` 默认值 (2 GB)
pub const SYSD_LOG_TOTAL_BYTE_DEFAULT: u64 = 2 * 1024 * 1024 * 1024;

/// `SYSD_LOG_TOTAL_BYTE` 最小允许值 (4 MB)
pub const SYSD_LOG_TOTAL_BYTE_MIN: u64 = 4 * 1024 * 1024;

/// `SYSD_LOG_RATE_LIMIT_INTERVAL_S` 默认值 (30 秒)
pub const SYSD_LOG_RATE_LIMIT_INTERVAL_S_DEFAULT: u32 = 30;

/// `SYSD_LOG_RATE_LIMIT_BURST_N` 默认值 (10000 条)
pub const SYSD_LOG_RATE_LIMIT_BURST_N_DEFAULT: u32 = 10000;

/// 加载配置文件得到的结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conf {
    /// 所有 unit (service) 配置
    pub units: Vec<Unit>,
    /// 主数据库路径 (绝对路径, 对应 `[env] SYSD_DB`)
    pub db_path: String,
    /// 日志数据库路径 (绝对路径, 对应 `[env] SYSD_DB_LOG`)
    pub db_log_path: String,
    /// 日志表是否不创建索引 (对应 `[env] SYSD_DB_LOG_NO_INDEX`)
    pub db_log_no_index: bool,
    /// 日志文件目录 (绝对路径, 对应 `[env] SYSD_LOG_FILE_DIR`)
    ///
    /// 设置后禁用日志数据库, 改用日志文件模式.
    pub log_file_dir: Option<String>,
    /// 单个日志文件最大大小 (字节, 对应 `[env] SYSD_LOG_FILE_BYTE`)
    pub log_file_byte: u64,
    /// 存储的日志数据总大小 (字节, 对应 `[env] SYSD_LOG_TOTAL_BYTE`)
    pub log_total_byte: u64,
    /// 日志自动清理间隔 (对应 `[env] SYSD_LOG_CLEAN_M`)
    pub log_clean_interval: Duration,
    /// 日志数据大小检查间隔 (对应 `[env] SYSD_LOG_CLEAN_SIZE_S`).
    ///
    /// 每次检查只在日志数据总大小超过 `log_total_byte` 时触发清理.
    pub log_clean_size_interval: Duration,
    /// 日志保留时长 (对应 `[env] SYSD_LOG_RETENTION_M`)
    pub log_retention: Duration,
    /// 日志限流时间窗口 (秒, 对应 `[env] SYSD_LOG_RATE_LIMIT_INTERVAL_S`)
    pub log_rate_limit_interval_sec: u32,
    /// 日志限流次数 (对应 `[env] SYSD_LOG_RATE_LIMIT_BURST_N`)
    pub log_rate_limit_burst: u32,
    /// 加载时产生的警告:
    /// 不支持的 `Unit.` / `Service.` / `Install.` / `Timer.` / `Win.` 前缀 key.
    /// 由调用方通过 `warn!()` 输出并写入日志.
    pub warnings: Vec<String>,
}

/// 一个 unit (service) 的配置 (模仿 systemd unit 文件的节)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Unit {
    /// unit 名称 (例如 `test-run.service`)
    pub name: String,
    /// 描述
    pub description: String,
    /// unit 类型
    pub unit_type: UnitType,
    /// 启动限流时间窗口 (秒)
    pub start_limit_interval_sec: u32,
    /// 启动限流次数
    pub start_limit_burst: u32,
    /// 日志限流时间窗口 (秒, 对应 `Service.LogRateLimitIntervalSec`)
    pub log_rate_limit_interval_sec: u32,
    /// 日志限流次数 (对应 `Service.LogRateLimitBurst`)
    pub log_rate_limit_burst: u32,
    /// `[Service]` 节
    pub service: Service,
    /// `[Install]` 节
    pub install: Install,
    /// `[Win]` 节 (Windows 专属扩展)
    pub win: Win,
}

/// unit 类型 (模仿 systemd).
///
/// pm-sysd-w 只计划支持 `service` / `timer` / `target` 三种.
/// 当前版本只实现 `service`, 不实现 `timer`, 也不支持自定义 `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnitType {
    /// service unit
    Service,
    /// timer unit (未实现)
    Timer,
    /// target unit (不支持自定义 target)
    Target,
}

impl UnitType {
    /// 配置关键字 (用于显示/序列化)
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Timer => "timer",
            Self::Target => "target",
        }
    }
}

/// `[Service]` 节配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Service {
    /// 启动类型
    pub service_type: ServiceType,
    /// 进程退出后是否仍视为 active
    pub remain_after_exit: bool,
    /// 启动命令 (支持 `多行语法`: 每个元素是一条命令的参数列表)
    pub exec_start: Vec<Vec<String>>,
    /// 停止命令 (支持 `多行语法`)
    pub exec_stop: Vec<Vec<String>>,
    /// reload 命令 (支持 `多行语法`)
    pub exec_reload: Vec<Vec<String>>,
    /// 重启策略
    pub restart: RestartPolicy,
    /// 重启间隔 (秒)
    pub restart_sec: u32,
    /// 启动超时 (秒)
    pub timeout_start_sec: u32,
    /// 停止超时 (秒)
    pub timeout_stop_sec: u32,
    /// 工作目录
    pub working_directory: Option<String>,
    /// 环境变量 (`KEY=VALUE` 列表)
    pub environment: Vec<(String, String)>,
}

/// service 启动类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceType {
    /// 默认: 启动即视为 active
    Simple,
    /// 进程退出 (成功) 视为启动完成, 不持续运行
    Oneshot,
}

impl ServiceType {
    /// 配置关键字 (用于显示/序列化)
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Simple => "simple",
            Self::Oneshot => "oneshot",
        }
    }
}

/// 重启策略
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    /// 不自动重启 (默认)
    No,
    /// 退出后总是重启
    Always,
    /// 仅异常退出时重启
    OnFailure,
}

impl RestartPolicy {
    /// 配置关键字 (用于显示/序列化)
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::No => "no",
            Self::Always => "always",
            Self::OnFailure => "on-failure",
        }
    }
}

/// `[Install]` 节
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Install {
    /// 所属 target (支持 `多行语法`, 已去重. 显式设置后此 unit 才可 enable)
    pub wanted_by: Vec<String>,
}

/// `[Win]` 节 (Windows 专属扩展)
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Win {
    /// 启动进程时设置 CREATE_NO_WINDOW 标志 (console 程序不显示黑窗口)
    ///
    /// 仅 Windows 平台有效, Linux 上忽略
    pub create_no_window: bool,
}

#[cfg(test)]
mod test;
