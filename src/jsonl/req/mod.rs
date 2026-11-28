//! ctl / log 发给 init 的请求消息 (结构化).

use std::fmt::Debug;

use serde::{Deserialize, Serialize};

use super::{SdReqLog, SdReqLogRO};

/// ctl 发给 init 的请求.
///
/// 外层按处理组件与是否只读分组 (`t` 字段), 内层为各组的具体操作
/// (`op` 字段).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", content = "req", rename_all = "kebab-case")]
pub enum SdReq {
    /// 由 `sysd::server::route` 处理 (soft-reboot / exit)
    SysD(SdReqSysd),
    /// LogD 只读查询
    LogRO(SdReqLogRO),
    /// LogD 修改操作
    Log(SdReqLog),
    /// UnitD 只读查询
    UnitdRO(SdReqUnitdRO),
    /// UnitD 修改操作
    UnitD(SdReqUnitd),
    /// 单个 unit 只读查询
    UnitRO(SdReqUnitRO),
    /// 单个 unit 修改操作
    Unit(SdReqUnit),
    /// whoami 查询 (按 pid 查 service, 或查询 init 自身信息)
    Whoami(SdReqWhoami),
}

impl SdReq {
    /// 是否为只读请求 (允许从只读连接发出).
    pub fn is_readonly(&self) -> bool {
        matches!(
            self,
            SdReq::LogRO(_) | SdReq::UnitdRO(_) | SdReq::UnitRO(_) | SdReq::Whoami(_)
        )
    }
}

/// `whoami` 请求.
///
/// `pid` 为 `None` 时查询 pm-sysd-init 自身信息; `Some(pid)` 时查询此 pid
/// 是否属于某个正在运行的 service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdReqWhoami {
    /// 要查询的 pid (省略则查询 init 自身)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

/// 分页查询条件: 开始位置 (通用).
///
/// `开始位置` 表示应返回结果的第一条数据.
/// 返回多少条由查询方向与 `limit` 决定, 本枚举不限定查询范围.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(bound(serialize = "C: Serialize", deserialize = "C: Deserialize<'de>"))]
pub enum SdReqPagePos<C: Debug + Clone> {
    /// 从游标处开始查询 (游标的上一条/下一条数据, 由查询方向决定).
    ///
    /// 游标指向的是 **已知** 数据, 所以返回结果不应包含游标指向的数据.
    Cursor(C),
    /// 从所有数据的最前面 (最旧数据) 开始, 向后跳过 `n` 条, 作为开始位置.
    ///
    /// 如果不跳过, 使用 `Start(0)`.
    Start(usize),
    /// 从所有数据的最后面 (最新数据) 开始, 向前跳过 `n` 条, 作为开始位置.
    ///
    /// 如果不跳过, 使用 `End(0)`.
    /// 升序查询时若跳过条数超过已有条数, 则从最旧数据开始.
    End(usize),
}

/// route 直接处理的请求
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqSysd {
    /// 重启 init 及所有 service
    SoftReboot,
    /// 退出 init
    Exit,
    /// 对 sqlite 数据库执行 vacuum (由数据库读写线程处理)
    SqliteVacuum,
}

/// UnitD 只读查询 (不针对单个 unit)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqUnitdRO {
    /// 读取默认 target
    GetDefault,
    /// 列出 unit (分页)
    ListUnits(SdReqUnitList),
    /// 列出 timer
    ListTimers,
    /// 查询整个管理实例的运行状态 (`is-system-running`)
    SystemState,
    /// 显示环境变量 (初版 TODO)
    ShowEnvironment,
}

/// `list-units` 分页查询条件
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdReqUnitList {
    /// 每页最多返回条数
    #[serde(default)]
    pub limit: u32,
    /// 分页游标: `Some(name)` 时读取 `name > cursor` 的 unit. 省略, 则从第一个开始.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// UnitD 修改操作 (不针对单个 unit)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqUnitd {
    /// 设置默认 target
    SetDefault {
        /// target 名称
        target: String,
    },
    /// 设置环境变量 (初版 TODO)
    SetEnvironment,
    /// 删除环境变量 (初版 TODO)
    UnsetEnvironment,
    /// 重新加载配置文件
    DaemonReload,
}

/// 单个 unit 只读查询
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdReqUnitRO {
    /// 要查询的 unit 名称
    pub name: String,
    /// 具体查询操作
    #[serde(flatten)]
    pub op: SdReqUnitOpRO,
}

/// 单个 unit 只读查询具体操作
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqUnitOpRO {
    /// 查询 unit 状态 (统一接口)
    UnitState,
    /// 查询 unit 详细状态
    Status,
    /// 读取 unit 配置
    Config,
    /// 列出依赖
    ListDependencies,
}

/// 单个 unit 修改操作
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdReqUnit {
    /// 要操作的 unit 名称 (不指定 unit 时传空字符串 "").
    pub name: String,
    /// 具体操作 (可携带额外参数)
    #[serde(flatten)]
    pub op: SdReqUnitOp,
}

/// 单个 unit 修改操作 (具体)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum SdReqUnitOp {
    /// enable
    Enable {
        /// 是否同时 start
        #[serde(default)]
        now: bool,
    },
    /// disable
    Disable {
        /// 是否同时 stop
        #[serde(default)]
        now: bool,
    },
    /// reenable
    Reenable,
    /// preset
    Preset,
    /// mask
    Mask {
        /// 是否同时 stop 正在运行的 unit
        #[serde(default)]
        now: bool,
    },
    /// unmask
    Unmask,
    /// 启动
    Start,
    /// 停止
    Stop,
    /// reload
    Reload,
    /// 重启
    Restart,
    /// 仅 active 时重启
    TryRestart,
    /// 有 ExecReload 则 reload, 否则 restart.
    ReloadOrRestart,
    /// 仅 active 时 reload-or-restart
    TryReloadOrRestart,
    /// 强制终止
    Kill,
    /// 清理状态
    Clean,
    /// 清除 failed 状态 (`name` 为空则清除全部)
    ResetFailed,
}

impl SdReqUnitOp {
    /// 是否为 restart 类操作 (由 ServiceRestart 决策)
    pub fn is_restart(&self) -> bool {
        matches!(
            self,
            Self::Restart | Self::TryRestart | Self::ReloadOrRestart | Self::TryReloadOrRestart
        )
    }

    /// 是否为 try 类操作 (unit 未运行时为 no-op)
    pub fn is_try_restart(&self) -> bool {
        matches!(self, Self::TryRestart | Self::TryReloadOrRestart)
    }

    /// 是否为先 reload, 无 `ExecReload` 时 restart 的操作
    pub fn is_reload_or_restart(&self) -> bool {
        matches!(self, Self::ReloadOrRestart | Self::TryReloadOrRestart)
    }
}

#[cfg(test)]
mod test;
