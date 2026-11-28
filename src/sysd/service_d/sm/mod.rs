//! ServiceD 状态机 (纯计算).
//!
//! [`Sm`] 持有活跃 service 的配置 (`name -> Unit`, 仅用于查询), 最近终止的
//! service 状态, 启动限流历史, 以及重启次数的查询缓存.
//!
//! ServiceD 不再处理重启决策: 手动 restart 由 `service_d::restart` 中的
//! ServiceRestart 处理, 自动重启与 `RestartSec` 定时器也在那里.
//! 本状态机只接收 ServiceRestart 的缓存更新事件 (`SetRestartCount` / `SetLastStatus`).
//!
//! ServiceS 只负责单次运行; 本状态机负责创建 / 停止 ServiceS, 转发命令,
//! 以及启动限流 (`Unit.StartLimitIntervalSec` / `Unit.StartLimitBurst`).
//!
//! 状态机不持有 ServiceS 句柄, 也不接触 logd / 消息发送通道.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

use serde::{Serialize, Serializer, ser::SerializeStruct};

use log::trace;

use crate::{
    conf::Unit,
    jsonl::{SdReqUnitOp, SdRes},
    logd::{instant_iso, now_millis},
    sysd::{
        SysdError,
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
    sysu::{ServiceSta, UnitSta},
};

use super::ServiceCmdUnit;

mod io;

pub use io::{ServiceOp, SmInput, SmOutput};

/// ServiceD 状态机
#[derive(Debug, Clone)]
pub struct Sm {
    /// 活跃 service 的配置 (name -> conf). 对应一个已创建的 ServiceS. 仅用于查询.
    active: HashMap<String, Unit>,
    /// 活跃 service 的最新状态快照 (由 ServiceS 变化时上报)
    status: HashMap<String, ServiceStatusInfo>,
    /// 最近终止 service 的状态
    last: HashMap<String, ServiceStatusInfo>,
    /// 启动尝试时间戳 (StartLimitIntervalSec / StartLimitBurst)
    start_attempts: HashMap<String, VecDeque<Instant>>,
    /// 自动重启次数查询缓存 (实际计数由 ServiceRestart 维护)
    restart_count: HashMap<String, u32>,
    /// 是否正在退出 (等待所有 service 终止)
    stopping: bool,
    /// 是否已进入强制终止阶段 (KillAll)
    killing: bool,
}

impl Serialize for Sm {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut s = serializer.serialize_struct("Sm", 7)?;
        s.serialize_field("active", &self.active)?;
        s.serialize_field("status", &self.status)?;
        s.serialize_field("last", &self.last)?;
        let start_attempts: HashMap<&str, Vec<String>> = self
            .start_attempts
            .iter()
            .map(|(name, times)| (name.as_str(), times.iter().map(instant_iso).collect()))
            .collect();
        s.serialize_field("start_attempts", &start_attempts)?;
        s.serialize_field("restart_count", &self.restart_count)?;
        s.serialize_field("stopping", &self.stopping)?;
        s.serialize_field("killing", &self.killing)?;
        s.end()
    }
}

impl Sm {
    /// 初始状态
    pub fn new() -> Self {
        Self {
            active: HashMap::new(),
            status: HashMap::new(),
            last: HashMap::new(),
            start_attempts: HashMap::new(),
            restart_count: HashMap::new(),
            stopping: false,
            killing: false,
        }
    }

    /// 状态机主要处理逻辑 (入口)
    pub fn t(&mut self, input: SmInput) -> Vec<SmOutput> {
        trace!("in {:?}", input);
        let out = self.it(input);
        trace!("out {:?}", out);
        out
    }

    /// 状态机主要处理逻辑 (内部实现, 由 [`Sm::t`] 包装 trace)
    fn it(&mut self, input: SmInput) -> Vec<SmOutput> {
        match input {
            SmInput::Unit(cmd) => self.handle_unit(cmd),
            SmInput::StartMany(services) => self.handle_start_many(services),
            SmInput::StartManyDone(result) => self.handle_start_many_done(result),
            SmInput::StopAll => self.handle_stop_all(),
            SmInput::KillAll => self.handle_kill_all(),
            SmInput::ServiceStarted { name, conf } => self.handle_service_started(name, conf),
            SmInput::StatusReport { name, status } => self.handle_status_report(name, status),
            SmInput::ServiceTerminated {
                name,
                status,
                cause,
            } => self.handle_service_terminated(name, status, cause),
            SmInput::SetRestartCount { name, count } => self.handle_set_restart_count(name, count),
            SmInput::SetLastStatus { name, status } => self.handle_set_last_status(name, status),
            SmInput::AllStopped => self.handle_all_stopped(),
        }
    }

    /// 读取运行中 service 的旧配置 (供查询)
    pub fn running_unit(&self, name: &str) -> Option<Unit> {
        self.active.get(name).cloned()
    }

    /// 读取全部运行中 service 的旧配置 (按名称排序, 供 list-units 补齐)
    pub fn running_units(&self) -> Vec<(String, Unit)> {
        let mut v: Vec<(String, Unit)> = self
            .active
            .iter()
            .map(|(name, conf)| (name.clone(), conf.clone()))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// 读取最近终止状态 (供查询)
    pub fn last_status(&self, name: &str) -> Option<ServiceStatusInfo> {
        self.last.get(name).copied()
    }

    /// 读取 service 当前自动重启次数
    pub fn restart_count(&self, name: &str) -> u32 {
        self.restart_count.get(name).copied().unwrap_or(0)
    }

    /// 读取 service 当前 active / sub 状态.
    ///
    /// 活跃 service 使用 ServiceS 上报的缓存, 未活跃 service 使用最近终止状态.
    pub fn active_sub(&self, name: &str) -> (UnitSta, ServiceSta) {
        if let Some(info) = self.status.get(name) {
            return (info.active, info.sub);
        }
        if self.active.contains_key(name) {
            return (UnitSta::Inactive, ServiceSta::Dead);
        }
        self.last
            .get(name)
            .map_or((UnitSta::Inactive, ServiceSta::Dead), |s| (s.active, s.sub))
    }

    /// 按 pid 反查运行中 service 名称 (基于 ServiceS 上报的缓存)
    pub fn pid_service(&self, pid: u32) -> Option<String> {
        self.status
            .iter()
            .find(|(_, info)| info.pid == Some(pid))
            .map(|(name, _)| name.clone())
    }

    /// 记录一个 ServiceS 已创建 (由 ServiceD actor 直接创建)
    fn handle_service_started(&mut self, name: String, conf: Box<Unit>) -> Vec<SmOutput> {
        let status = ServiceStatusInfo {
            restart_count: self.restart_count(&name),
            ..ServiceStatusInfo::inactive()
        };
        self.status.insert(name.clone(), status);
        self.active.insert(name, *conf);
        Vec::new()
    }

    /// 记录 ServiceS 上报的最新状态 (仅活跃 service)
    fn handle_status_report(
        &mut self,
        name: String,
        mut status: ServiceStatusInfo,
    ) -> Vec<SmOutput> {
        if self.active.contains_key(&name) {
            // ServiceS 不维护重启计数, 由 ServiceRestart 通过缓存事件填写
            status.restart_count = self.restart_count(&name);
            self.status.insert(name, status);
        }
        Vec::new()
    }

    /// 记录一个 ServiceS 已终止
    fn handle_service_terminated(
        &mut self,
        name: String,
        mut status: ServiceStatusInfo,
        cause: ServiceExitCause,
    ) -> Vec<SmOutput> {
        self.active.remove(&name);
        self.status.remove(&name);

        // 自然退出由 ServiceRestart 决定是否自动重启, 最终状态也由它写入
        // (避免查询在重启决策前短暂看到 failed).
        if !matches!(cause, ServiceExitCause::Natural { .. }) {
            status.restart_count = self.restart_count(&name);
            self.last.insert(name.clone(), status);
        }

        // 显式停止 / kill 后清除启动限流历史.
        // 自然退出 / restart 保留历史, 由 ServiceD 统一处理启动限流.
        if matches!(cause, ServiceExitCause::Stopped) && status.active != UnitSta::Failed {
            self.start_attempts.remove(&name);
        }
        Vec::new()
    }

    /// 更新自动重启次数查询缓存
    fn handle_set_restart_count(&mut self, name: String, count: u32) -> Vec<SmOutput> {
        if count == 0 {
            self.restart_count.remove(&name);
        } else {
            self.restart_count.insert(name.clone(), count);
        }
        if let Some(s) = self.status.get_mut(&name) {
            s.restart_count = count;
        }
        if let Some(s) = self.last.get_mut(&name) {
            s.restart_count = count;
        }
        Vec::new()
    }

    /// 更新最近状态查询缓存
    fn handle_set_last_status(&mut self, name: String, status: ServiceStatusInfo) -> Vec<SmOutput> {
        self.last.insert(name, status);
        Vec::new()
    }

    /// 判断一个 unit 是否已达启动限流
    fn start_limit_hit(&self, name: &str, conf: &Unit) -> bool {
        let interval = conf.start_limit_interval_sec;
        let burst = conf.start_limit_burst;
        if interval == 0 || burst == 0 {
            return false;
        }
        let cutoff = Instant::now() - Duration::from_secs(interval as u64);
        self.start_attempts
            .get(name)
            .is_some_and(|times| times.iter().filter(|t| **t >= cutoff).count() >= burst as usize)
    }

    /// 记录一次启动尝试 (用于启动限流)
    fn record_start_attempt(&mut self, name: &str, conf: &Unit) {
        let interval = conf.start_limit_interval_sec;
        if interval == 0 {
            return;
        }
        let cutoff = Instant::now() - Duration::from_secs(interval as u64);
        let times = self.start_attempts.entry(name.to_string()).or_default();
        while times.front().is_some_and(|t| *t < cutoff) {
            times.pop_front();
        }
        times.push_back(Instant::now());
    }

    /// 处理一条单个 unit 操作
    fn handle_unit(&mut self, cmd: ServiceCmdUnit) -> Vec<SmOutput> {
        if self.stopping {
            return vec![res_err(
                t!("sysd.err_exiting", name = "ServiceD").to_string(),
            )];
        }
        let ServiceCmdUnit {
            name,
            conf,
            op,
            from_restart: _,
        } = cmd;
        match op {
            SdReqUnitOp::Start => self.handle_start(name, conf),
            SdReqUnitOp::Stop => self.handle_stop(name, conf, ServiceOp::Stop),
            SdReqUnitOp::Kill => self.handle_stop(name, conf, ServiceOp::Kill),
            SdReqUnitOp::Restart | SdReqUnitOp::TryRestart => {
                unreachable!("restart operations are handled by ServiceRestart")
            }
            SdReqUnitOp::Reload => self.handle_reload(name, conf),
            SdReqUnitOp::ReloadOrRestart | SdReqUnitOp::TryReloadOrRestart => {
                self.handle_reload_or_restart(name)
            }
            SdReqUnitOp::ResetFailed => self.handle_reset_failed(name, conf),
            _ => vec![res_err(t!("sysd.err_unsupported_operation").to_string())],
        }
    }

    /// start 命令
    fn handle_start(&mut self, name: String, conf: Option<Box<Unit>>) -> Vec<SmOutput> {
        if self.active.contains_key(&name) {
            // 已创建 ServiceS: 转发 start (ServiceS 自行判断是否幂等)
            return vec![SmOutput::SendServiceS {
                name,
                op: ServiceOp::Start,
            }];
        }
        self.start_new(name, conf)
    }

    /// 创建并启动一个新的 ServiceS (无活跃实例时)
    fn start_new(&mut self, name: String, conf: Option<Box<Unit>>) -> Vec<SmOutput> {
        let Some(conf) = conf else {
            return vec![res_not_found(&name)];
        };
        if self.start_limit_hit(&name, &conf) {
            self.last.insert(
                name.clone(),
                ServiceStatusInfo::failed(self.restart_count(&name), None),
            );
            return vec![res_err(
                t!("sysd.err_unit_start_limit_hit", name = name).to_string(),
            )];
        }
        self.record_start_attempt(&name, &conf);
        vec![SmOutput::StartService { name, conf }]
    }

    /// stop / kill 合并处理
    fn handle_stop(
        &mut self,
        name: String,
        conf: Option<Box<Unit>>,
        op: ServiceOp,
    ) -> Vec<SmOutput> {
        // 停止等待自动重启的 unit: 回到 inactive (定时器已由 ServiceRestart 取消)
        let had_auto = self
            .last
            .get(&name)
            .is_some_and(|s| s.sub == ServiceSta::AutoRestartQueued);
        if !self.active.contains_key(&name) && had_auto {
            let exit_status = self.last.get(&name).and_then(|s| s.exit_status);
            self.last.insert(
                name.clone(),
                ServiceStatusInfo::new(
                    UnitSta::Inactive,
                    ServiceSta::Dead,
                    self.restart_count(&name),
                    exit_status,
                    Some(now_millis()),
                ),
            );
        }

        // 显式停止清除启动限流历史
        self.start_attempts.remove(&name);

        if self.active.contains_key(&name) {
            return vec![SmOutput::SendServiceS { name, op }];
        }
        if self.last.contains_key(&name) || conf.is_some() {
            return vec![SmOutput::Reply(SdRes::Ok(None))];
        }
        vec![res_not_found(&name)]
    }

    /// reload: 仅 active 时转发.
    /// 未运行直接报错 (与 systemd 一致).
    fn handle_reload(&self, name: String, conf: Option<Box<Unit>>) -> Vec<SmOutput> {
        if self.active.contains_key(&name) {
            return vec![SmOutput::SendServiceS {
                name,
                op: ServiceOp::Reload,
            }];
        }
        if conf.is_none() {
            return vec![res_not_found(&name)];
        }
        vec![res_err(
            t!("sysd.err_unit_not_running", name = name).to_string(),
        )]
    }

    /// reload-or-restart 中可 reload 的分支 (无 ExecReload 的重启由 ServiceRestart 处理)
    fn handle_reload_or_restart(&self, name: String) -> Vec<SmOutput> {
        if self.active.contains_key(&name) {
            return vec![SmOutput::SendServiceS {
                name,
                op: ServiceOp::Reload,
            }];
        }
        unreachable!("reload-or-restart without active service is handled by ServiceRestart")
    }

    /// 清除 failed 状态 ("" 表示清除全部)
    fn handle_reset_failed(&mut self, name: String, conf: Option<Box<Unit>>) -> Vec<SmOutput> {
        if !name.is_empty()
            && conf.is_none()
            && !self.active.contains_key(&name)
            && !self.last.contains_key(&name)
        {
            return vec![res_not_found(&name)];
        }

        if name.is_empty() {
            for s in self.last.values_mut() {
                s.active = UnitSta::Inactive;
                s.sub = ServiceSta::Dead;
                s.since = Some(now_millis());
            }
            self.start_attempts.clear();
        } else {
            if let Some(s) = self.last.get_mut(&name) {
                s.active = UnitSta::Inactive;
                s.sub = ServiceSta::Dead;
                s.since = Some(now_millis());
            }
            self.start_attempts.remove(&name);
        }

        vec![SmOutput::Reply(SdRes::Ok(None))]
    }

    /// 处理批量启动 (default.target)
    fn handle_start_many(&mut self, services: Vec<(String, Box<Unit>)>) -> Vec<SmOutput> {
        if self.stopping {
            return vec![SmOutput::ReplyResult(Err(SysdError::Failed(
                t!("sysd.err_exiting", name = "ServiceD").to_string(),
            )))];
        }
        let mut actions = Vec::new();
        let mut started = HashSet::new();
        let mut error = None;
        for (name, conf) in services {
            if self.active.contains_key(&name) {
                actions.push(SmOutput::SendServiceS {
                    name,
                    op: ServiceOp::Start,
                });
            } else if started.insert(name.clone()) {
                if self.start_limit_hit(&name, &conf) {
                    self.last.insert(
                        name.clone(),
                        ServiceStatusInfo::failed(self.restart_count(&name), None),
                    );
                    if error.is_none() {
                        error = Some(SysdError::Failed(
                            t!("sysd.err_unit_start_limit_hit", name = name).to_string(),
                        ));
                    }
                } else {
                    self.record_start_attempt(&name, &conf);
                    actions.push(SmOutput::StartService { name, conf });
                }
            }
        }
        if let Some(e) = error {
            actions.push(SmOutput::StartManyError(e));
        }
        actions
    }

    /// 处理批量启动全部完成
    fn handle_start_many_done(&self, result: Result<(), SysdError>) -> Vec<SmOutput> {
        vec![SmOutput::ReplyResult(result)]
    }

    /// 处理停止所有 service 并退出 (优雅停止)
    ///
    /// ServiceRestart 的等待中重启已由 ServiceD actor 在调用前取消.
    fn handle_stop_all(&mut self) -> Vec<SmOutput> {
        if self.stopping {
            return vec![SmOutput::ReplyResult(Err(SysdError::Failed(
                t!("sysd.err_exiting", name = "ServiceD").to_string(),
            )))];
        }
        self.stopping = true;
        vec![SmOutput::StopAll]
    }

    /// 处理强制终止所有 service 并退出.
    ///
    /// 允许在优雅停止 (StopAll) 进行中升级为强制终止.
    fn handle_kill_all(&mut self) -> Vec<SmOutput> {
        if self.killing {
            return vec![SmOutput::ReplyResult(Err(SysdError::Failed(
                t!("sysd.err_exiting", name = "ServiceD").to_string(),
            )))];
        }
        self.stopping = true;
        self.killing = true;
        vec![SmOutput::KillAll]
    }

    /// 处理所有 service 已终止 (退出序列最后一步)
    fn handle_all_stopped(&self) -> Vec<SmOutput> {
        vec![SmOutput::ReplyResult(Ok(())), SmOutput::Exit]
    }
}

/// 构造错误响应动作
fn res_err(msg: impl Into<String>) -> SmOutput {
    SmOutput::Reply(SdRes::err(msg.into()))
}

/// 构造 unit 未找到的错误响应动作
fn res_not_found(name: &str) -> SmOutput {
    SmOutput::Reply(SdRes::not_found(name))
}

#[cfg(test)]
mod test;
