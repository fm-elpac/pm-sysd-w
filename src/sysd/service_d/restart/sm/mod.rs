//! ServiceRestart 状态机 (纯计算).
//!
//! [`Sm`] 持有重启相关的全部状态: 正在运行的 service 配置, 等待中的手动 /
//! 自动重启, 自动重启次数, `RestartSec` 定时器代数. ServiceD 只把命令与
//! ServiceS 事件喂给本状态机, 再执行返回的 [`SmOutput`] 动作.
//!
//! ## 手动 restart
//!
//! 活跃 service: 状态机输出 [`SmOutput::SendRestart`], ServiceD 向 ServiceS
//! 发送 restart 命令 (按 stop 执行). ServiceS 退出时上报
//! [`ServiceExitCause::Restart`], 状态机再输出 [`SmOutput::StartViaUnit`],
//! 由 UnitD 重新下发 start (使用最新配置). 调用方回执在新实例启动完成后返回.
//!
//! 不活跃 service: restart 等价于 start, 直接经 UnitD 启动.
//!
//! ## 自动重启
//!
//! ServiceS 自然退出时, 状态机按本次运行配置中的 `Service.Restart`
//! 策略决定是否重启, 经 `Service.RestartSec` 延时后启动.
//! 启动限流由 ServiceD 统一处理, 本状态机只统计自动重启次数.
//! 启动失败时回退本次计数.
//!
//! ## 取消
//!
//! ServiceD 在转发 start / stop / kill 等命令前,
//! 先让本状态机取消等待中的重启并等待确认, 避免重启与停止的竞态.

use std::collections::HashMap;

use log::trace;
use serde::Serialize;

use crate::{
    conf::{RestartPolicy, Unit},
    jsonl::SdReqUnitOp,
    sysd::{
        SysdError,
        service_d::ServiceCmdUnit,
        service_s::{ServiceExitCause, ServiceStatusInfo},
    },
};

mod io;

pub use io::{RestartAck, SmInput, SmOutput, StartKind};

/// ServiceRestart 状态机
#[derive(Debug, Clone, Serialize)]
pub struct Sm {
    /// 正在运行的 service 配置 (由 ServiceStarted / ServiceExit 事件维护)
    running: HashMap<String, Unit>,
    /// 等待中的重启
    pending: HashMap<String, PendingKind>,
    /// 正在经 UnitD 启动的 service
    starting: HashMap<String, Starting>,
    /// 自动重启次数
    restart_count: HashMap<String, u32>,
    /// 自动重启定时器代数 (用于忽略过期定时器)
    next_generation: u64,
    /// 是否正在退出 (StopAll / KillAll)
    stopping: bool,
}

/// 等待中的重启类别
#[derive(Debug, Clone, Serialize)]
enum PendingKind {
    /// 手动 restart: 已通知 ServiceD 向 ServiceS 发送 restart,
    /// 等待 ServiceS 以 [`ServiceExitCause::Restart`] 退出
    Manual,
    /// 自动重启: 等待 `RestartSec` 定时器
    Auto {
        /// 定时器代数
        generation: u64,
        /// 退出前的状态 (启动失败时恢复)
        prev_status: ServiceStatusInfo,
    },
}

/// 正在经 UnitD 启动的 service
#[derive(Debug, Clone, Serialize)]
struct Starting {
    /// 本次启动代号 (用于拒绝已取消的迟到 start)
    generation: u64,
    /// 启动类别
    kind: StartKind,
    /// 自动重启时的退出前状态 (启动失败时使用)
    prev_status: Option<ServiceStatusInfo>,
    /// ServiceS 是否已经创建
    started: bool,
}

impl Sm {
    /// 初始状态
    pub fn new() -> Self {
        Self {
            running: HashMap::new(),
            pending: HashMap::new(),
            starting: HashMap::new(),
            restart_count: HashMap::new(),
            next_generation: 0,
            stopping: false,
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
            SmInput::Restart { cmd, active } => self.handle_restart(cmd, active),
            SmInput::Start { name, from_restart } => self.handle_start(name, from_restart),
            SmInput::StartMany { names } => self.handle_start_many(names),
            SmInput::Cancel { name, op } => self.handle_cancel(name, op),
            SmInput::CancelAll => self.handle_cancel_all(),
            SmInput::ServiceStarted { name, conf } => self.handle_service_started(name, conf),
            SmInput::ServiceExit {
                name,
                status,
                cause,
            } => self.handle_service_exit(name, status, cause),
            SmInput::StartDone {
                name,
                generation,
                kind,
                result,
            } => self.handle_start_done(name, generation, kind, result),
            SmInput::RestartCommandDone { name, result } => {
                self.handle_restart_command_done(name, result)
            }
            SmInput::RestartTimer { name, generation } => {
                self.handle_restart_timer(name, generation)
            }
        }
    }

    /// 读取自动重启次数 (供测试)
    #[cfg(test)]
    pub fn restart_count(&self, name: &str) -> u32 {
        self.restart_count.get(name).copied().unwrap_or(0)
    }

    /// 处理 restart 类命令
    fn handle_restart(&mut self, cmd: ServiceCmdUnit, active: bool) -> Vec<SmOutput> {
        let ServiceCmdUnit {
            name,
            conf: _,
            op,
            from_restart: _,
        } = cmd;

        // try 类命令在未运行时为 no-op (不取消等待中的自动重启)
        if !active && op.is_try_restart() {
            return vec![SmOutput::ReplyRestart(Ok(()))];
        }

        // reload-or-restart: 有 ExecReload 时交回 ServiceD 执行 reload
        if active
            && op.is_reload_or_restart()
            && self
                .running
                .get(&name)
                .is_some_and(|c| !c.service.exec_reload.is_empty())
        {
            return vec![SmOutput::Pass];
        }

        if self.stopping {
            return vec![SmOutput::ReplyRestart(Err(SysdError::Failed(
                t!("sysd.err_exiting", name = "ServiceRestart").to_string(),
            )))];
        }

        // 活跃 service 的 restart 已交给 ServiceS, 新 restart 无法抢占它:
        // 直接拒绝, 保留原 pending 与调用方回执, 避免只取消回执而实际重启继续.
        if active && matches!(self.pending.get(&name), Some(PendingKind::Manual)) {
            return vec![SmOutput::ReplyRestart(Err(SysdError::Failed(
                t!("sysd.err_service_op_busy", cur = "restart", new = "restart").to_string(),
            )))];
        }

        // 新的 restart 取消之前等待中的重启与正在投递的旧启动
        let mut actions = self.cancel_pending(&name);
        actions.extend(self.cancel_starting(&name));
        self.reset_count(&name, &mut actions);

        if !active {
            // 未运行: restart 等价于 start
            let generation = self.new_generation();
            self.starting.insert(
                name.clone(),
                Starting {
                    generation,
                    kind: StartKind::Manual,
                    prev_status: None,
                    started: false,
                },
            );
            actions.push(SmOutput::StartViaUnit {
                name,
                generation,
                kind: StartKind::Manual,
            });
            return actions;
        }

        // 已运行: 先让 ServiceS 执行 stop, 退出后由本状态机启动新实例
        self.pending.insert(name.clone(), PendingKind::Manual);
        actions.push(SmOutput::SendRestart { name });
        actions
    }

    /// 执行 start 前确认.
    ///
    /// 由 ServiceRestart 自己发出的 start 只校验对应代号仍然有效.
    /// service 未运行时, 其它来源的 start 视为新的手动启动:
    /// 取消等待中的重启与正在投递的旧启动, 并清除自动重启计数.
    /// 活跃 service 的 start 仅为幂等命令, 不改变重启状态.
    fn handle_start(&mut self, name: String, from_restart: Option<u64>) -> Vec<SmOutput> {
        if self.stopping {
            return vec![SmOutput::StartAck(Err(SysdError::Failed(
                t!("sysd.err_exiting", name = "ServiceRestart").to_string(),
            )))];
        }

        if let Some(generation) = from_restart {
            let allowed = self.start_matches(&name, generation);
            return vec![SmOutput::StartAck(if allowed {
                Ok(())
            } else {
                Err(restart_cancelled())
            })];
        }

        // 活跃 service 的 start 只是幂等命令, 不能取消正在进行的 restart.
        // 真正的优先级判断由 ServiceS 完成 (start 低于 restart, 会被拒绝).
        if self.running.contains_key(&name) {
            return vec![SmOutput::StartAck(Ok(()))];
        }

        let mut actions = self.cancel_pending(&name);
        actions.extend(self.cancel_starting(&name));
        self.reset_count(&name, &mut actions);
        actions.push(SmOutput::StartAck(Ok(())));
        actions
    }

    /// 批量执行 start 前确认 (default.target).
    ///
    /// 未运行的 unit 按新的手动启动处理: 取消等待中的重启与正在投递的旧启动,
    /// 并清除自动重启计数. 活跃 service 只接收幂等 start.
    fn handle_start_many(&mut self, names: Vec<String>) -> Vec<SmOutput> {
        if self.stopping {
            return vec![SmOutput::StartAck(Err(SysdError::Failed(
                t!("sysd.err_exiting", name = "ServiceRestart").to_string(),
            )))];
        }

        let mut actions = Vec::new();
        for name in names {
            // 活跃 service 的批量 start 同样是幂等命令, 不能取消正在进行的重启
            if self.running.contains_key(&name) {
                continue;
            }
            actions.extend(self.cancel_pending(&name));
            actions.extend(self.cancel_starting(&name));
            self.reset_count(&name, &mut actions);
        }
        actions.push(SmOutput::StartAck(Ok(())));
        actions
    }

    /// 判断某个启动代号是否仍在启动中
    fn start_matches(&self, name: &str, generation: u64) -> bool {
        self.starting
            .get(name)
            .is_some_and(|s| s.generation == generation)
    }

    /// 结束自动启动记录.
    ///
    /// ServiceS 已自然退出时, 对应的启动结果已经由本次退出结算,
    /// 之后到达的旧 `StartDone` 必须丢弃, 否则会重复回退计数并覆盖状态.
    fn finish_auto_starting(&mut self, name: &str) {
        if matches!(
            self.starting.get(name),
            Some(Starting {
                kind: StartKind::Auto,
                ..
            })
        ) {
            self.starting.remove(name);
        }
    }

    /// 取消正在经 UnitD 投递的启动.
    ///
    /// 手动 restart 的调用方回执需要立即返回 "已取消", 自动重启只清除启动记录.
    fn cancel_starting(&mut self, name: &str) -> Vec<SmOutput> {
        match self.starting.remove(name) {
            Some(Starting {
                kind: StartKind::Manual,
                ..
            }) => vec![SmOutput::CancelPending {
                name: name.to_string(),
            }],
            Some(Starting {
                kind: StartKind::Auto,
                ..
            })
            | None => Vec::new(),
        }
    }

    /// 命令前同步: 取消等待中的重启与正在投递的启动.
    ///
    /// 只有 stop / kill 会真正抢占 ServiceS 的 restart,
    /// 因此只有这两种命令取消手动 restart.
    /// reload / reset-failed 等不能中断 ServiceS 当前操作,
    /// 取消回执会让 "命令失败但重启实际继续" 的状态不一致.
    fn handle_cancel(&mut self, name: String, op: SdReqUnitOp) -> Vec<SmOutput> {
        let preempt = matches!(op, SdReqUnitOp::Stop | SdReqUnitOp::Kill);
        let mut actions = if preempt {
            self.cancel_pending(&name)
        } else {
            self.cancel_auto_pending(&name)
        };
        if preempt {
            actions.extend(self.cancel_starting(&name));
        }
        if matches!(op, SdReqUnitOp::Start) {
            self.reset_count_on_manual_start(&name, &mut actions);
        }
        actions
    }

    /// 退出前取消全部等待中的重启与正在投递的启动
    fn handle_cancel_all(&mut self) -> Vec<SmOutput> {
        self.stopping = true;
        let mut actions = Vec::new();
        let mut names: Vec<String> = self.pending.keys().cloned().collect();
        names.extend(self.starting.keys().cloned());
        names.sort();
        names.dedup();
        for name in names {
            actions.extend(self.cancel_pending(&name));
            actions.extend(self.cancel_starting(&name));
        }
        actions
    }

    /// 记录 ServiceS 已创建
    fn handle_service_started(&mut self, name: String, conf: Box<Unit>) -> Vec<SmOutput> {
        if let Some(starting) = self.starting.get_mut(&name) {
            starting.started = true;
        }
        self.running.insert(name, *conf);
        Vec::new()
    }

    /// 处理 ServiceS 退出
    fn handle_service_exit(
        &mut self,
        name: String,
        status: ServiceStatusInfo,
        cause: ServiceExitCause,
    ) -> Vec<SmOutput> {
        let conf = self.running.remove(&name);
        match cause {
            // restart 命令的停止部分完成: 启动新实例
            ServiceExitCause::Restart => {
                let mut actions = Vec::new();
                self.pending.remove(&name);
                if self.stopping {
                    actions.push(SmOutput::CancelPending { name });
                    return actions;
                }
                let generation = self.new_generation();
                self.starting.insert(
                    name.clone(),
                    Starting {
                        generation,
                        kind: StartKind::Manual,
                        prev_status: None,
                        started: false,
                    },
                );
                actions.push(SmOutput::StartViaUnit {
                    name,
                    generation,
                    kind: StartKind::Manual,
                });
                actions
            }
            // 显式停止: 取消可能残留的手动 restart
            ServiceExitCause::Stopped => self.cancel_pending(&name),
            // 自然退出: 按 `Service.Restart` 策略决定是否自动重启
            ServiceExitCause::Natural { success } => {
                // 本次运行已经结束, 迟到的自动启动结果不应再结算这次退出
                self.finish_auto_starting(&name);
                let mut actions = self.cancel_pending(&name);
                let count = self.restart_count.get(&name).copied().unwrap_or(0);
                let last = ServiceStatusInfo {
                    restart_count: count,
                    ..status
                };

                if self.stopping {
                    actions.push(SmOutput::SetLastStatus { name, status: last });
                    return actions;
                }
                let Some(conf) = conf else {
                    actions.push(SmOutput::SetLastStatus { name, status: last });
                    return actions;
                };
                let want = match conf.service.restart {
                    RestartPolicy::No => false,
                    RestartPolicy::Always => true,
                    RestartPolicy::OnFailure => !success,
                };
                if !want {
                    actions.push(SmOutput::SetLastStatus { name, status: last });
                    return actions;
                }

                let count = self.bump_count(&name);
                let generation = self.new_generation();
                self.pending.insert(
                    name.clone(),
                    PendingKind::Auto {
                        generation,
                        prev_status: status,
                    },
                );
                // 先更新状态, 再更新次数: 查询看到次数时, 状态已经进入 auto-restart-queued
                actions.push(SmOutput::SetLastStatus {
                    name: name.clone(),
                    status: ServiceStatusInfo::auto_restart_queued(count, status.exit_status),
                });
                actions.push(SmOutput::SetRestartCount {
                    name: name.clone(),
                    count,
                });
                actions.push(SmOutput::ScheduleRestartTimer {
                    name,
                    secs: conf.service.restart_sec,
                    generation,
                });
                actions
            }
        }
    }

    /// 经 UnitD 启动完成
    fn handle_start_done(
        &mut self,
        name: String,
        generation: u64,
        kind: StartKind,
        result: Result<(), SysdError>,
    ) -> Vec<SmOutput> {
        // 代号不匹配说明启动已被取消或被更新的启动取代, 结果直接丢弃
        if !self.start_matches(&name, generation) {
            return Vec::new();
        }
        let starting = self.starting.remove(&name);
        let mut actions = vec![SmOutput::StartDoneMatched];
        if kind != StartKind::Auto || result.is_ok() || self.stopping {
            return actions;
        }

        // ServiceS 已经创建: 本次启动进入了真实生命周期, 由随后的
        // ServiceExit 结算, StartDone 的失败结果不能再次回退计数.
        if starting.as_ref().is_some_and(|s| s.started) {
            return actions;
        }

        // 自动重启的启动失败 (启动限流 / 配置已移除等): 回退计数并标记 failed
        let count = self.dec_count(&name, &mut actions);
        let prev = starting.and_then(|s| s.prev_status);
        actions.push(SmOutput::SetLastStatus {
            name,
            status: ServiceStatusInfo::failed(count, prev.and_then(|s| s.exit_status)),
        });
        actions
    }

    /// 发给 ServiceS 的 restart 命令失败
    fn handle_restart_command_done(
        &mut self,
        name: String,
        result: Result<(), SysdError>,
    ) -> Vec<SmOutput> {
        if result.is_ok() {
            // 等待 ServiceS 以 Restart 原因退出
            return Vec::new();
        }
        self.cancel_pending(&name)
    }

    /// 自动重启定时器到期
    fn handle_restart_timer(&mut self, name: String, generation: u64) -> Vec<SmOutput> {
        let matched = self.pending.get(&name).is_some_and(
            |p| matches!(p, PendingKind::Auto { generation: g, .. } if *g == generation),
        );
        if !matched {
            // 过期定时器 (已取消 / 被新的重启取代)
            return Vec::new();
        }
        let Some(p) = self.pending.remove(&name) else {
            return Vec::new();
        };
        if self.stopping {
            return Vec::new();
        }
        let PendingKind::Auto { prev_status, .. } = p else {
            unreachable!("restart timer only matches auto pending");
        };
        self.starting.insert(
            name.clone(),
            Starting {
                generation,
                kind: StartKind::Auto,
                prev_status: Some(prev_status),
                started: false,
            },
        );
        vec![SmOutput::StartViaUnit {
            name,
            generation,
            kind: StartKind::Auto,
        }]
    }

    /// 取消一个 unit 等待中的重启
    fn cancel_pending(&mut self, name: &str) -> Vec<SmOutput> {
        match self.pending.remove(name) {
            Some(p) => match p {
                PendingKind::Manual => vec![SmOutput::CancelPending {
                    name: name.to_string(),
                }],
                PendingKind::Auto { .. } => vec![SmOutput::CancelRestartTimer {
                    name: name.to_string(),
                }],
            },
            None => Vec::new(),
        }
    }

    /// 只取消等待中的自动重启, 保留手动 restart 的 pending 与调用方回执
    fn cancel_auto_pending(&mut self, name: &str) -> Vec<SmOutput> {
        if matches!(self.pending.get(name), Some(PendingKind::Auto { .. })) {
            self.pending.remove(name);
            vec![SmOutput::CancelRestartTimer {
                name: name.to_string(),
            }]
        } else {
            Vec::new()
        }
    }

    /// 清除自动重启计数
    fn reset_count(&mut self, name: &str, actions: &mut Vec<SmOutput>) {
        self.restart_count.remove(name);
        actions.push(SmOutput::SetRestartCount {
            name: name.to_string(),
            count: 0,
        });
    }

    /// 手动 start 时清除自动重启计数.
    ///
    /// ServiceRestart 发起的自动重启也会经 UnitD -> ServiceD 走 start 路径,
    /// 此时不能清除计数.
    fn reset_count_on_manual_start(&mut self, name: &str, actions: &mut Vec<SmOutput>) {
        if self
            .starting
            .get(name)
            .is_some_and(|s| s.kind == StartKind::Auto)
        {
            return;
        }
        self.reset_count(name, actions);
    }

    /// 分配一个新的启动代号
    fn new_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation += 1;
        generation
    }

    /// 自动重启次数 +1
    fn bump_count(&mut self, name: &str) -> u32 {
        let count = self.restart_count.entry(name.to_string()).or_insert(0);
        *count += 1;
        *count
    }

    /// 自动重启次数 -1 (启动失败时回退)
    fn dec_count(&mut self, name: &str, actions: &mut Vec<SmOutput>) -> u32 {
        let count = self.restart_count.get(name).copied().unwrap_or(0);
        let count = count.saturating_sub(1);
        if count == 0 {
            self.restart_count.remove(name);
        } else {
            self.restart_count.insert(name.to_string(), count);
        }
        actions.push(SmOutput::SetRestartCount {
            name: name.to_string(),
            count,
        });
        count
    }
}

/// 构造 "重启被取消" 错误
pub fn restart_cancelled() -> SysdError {
    SysdError::Failed(t!("sysd.err_restart_cancelled").to_string())
}

#[cfg(test)]
mod test;
