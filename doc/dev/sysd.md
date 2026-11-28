# sysd 模块 (服务管理核心)

`sysd` 是服务管理核心逻辑. 初版只支持 service 一种 unit 类型.

## 多 actor 架构

pm-sysd-init 的 `sysd` 采用多 actor 架构: 每个关键组件是 `tokio::spawn` 的 async
task, 持有内部状态, 单线程接收并处理消息, 组件间通过 MPSC 通信.

组件句柄均可 clone. 消息发送为无阻塞 (只等待投递完成, 不等待处理 / 回执).

命名约定: `M` 结尾为消息, `SM` 结尾为状态机. 每个组件由 actor (执行 IO) 与状态机
(纯计算决策) 组成.

## 组件

| 组件                       | 职责                             |
| -------------------------- | -------------------------------- |
| `sysd::init`               | init 主循环 (常驻逻辑)           |
| `sysd::server`             | IPC 监听 / 连接处理 / 退出协调   |
| `sysd::server::route`      | 命令路由 (含 exit / soft-reboot) |
| `sysd::unit_d`             | 管理所有 unit, 启动 ServiceD     |
| `sysd::service_d`          | 管理 service 集合, 启动限流      |
| `sysd::service_d::restart` | 重启逻辑 (ServiceRestart)        |
| `sysd::service_s`          | 管理单个 service 的单次运行      |
| `sysd::timer_d`            | 管理所有 timer (预留)            |
| `sysd::timer_s`            | 单个 timer (预留)                |

各组件职责与消息 / 状态机细节见代码注释.

## 实例唯一性

同一实例 (同名 IPC 端点) 只能有 1 个进程, 重复启动报错退出. 唯一性检测,
即创建并持有 IPC 端点, 早于其它所有操作, 避免 TOCTOU.

## 配置加载

使用 pm-tc 的集中式配置 (`[[t.sysd]]`). 配置加载与 mask/enable 状态读取由
`sysd::reload` 统一处理, 启动加载与 daemon-reload 共用. 配置来源抽象为
`Reloader` trait, 生产实现 `SelfReloader` 通过 `pm-sysd-init --reload`
进程读取配置, 测试可注入自定义 Reloader 跳过此进程.

## 事件驱动

service 生命周期为事件驱动: 进程退出 / 定时器到期等由后台任务发消息, 单个 unit
操作不阻塞主循环. 运行中的 service 在启动时快照配置, daemon-reload
后仍使用旧配置.

## 查询与状态上报

查询分两类. 单目标查询 (`QueryState` / `QueryStatus`) 由 ServiceD 直接向指定
ServiceS 发送, 活跃 service 等待 ServiceS 回复, 非活跃 service
由最近终止状态推导.

广播查询 (`QueryStates` / `QueryPid`) 不再向 ServiceS 发送. ServiceS
在运行状态变化时主动向 ServiceD 上报最新快照 (active / sub, pid, 退出码,
状态时间). ServiceD 缓存这些快照, 广播查询直接读取缓存. 自动重启次数由
ServiceRestart 维护, 通过内部事件写入 ServiceD 的查询缓存.

## SubProc

一个 service 的生命周期中可能依次运行多个 subprocess. actor 统一持有运行中的
SubProc, 状态机只保存 SubProcInfo (不涉及 IO). `ExecStart` / `ExecStop` /
`ExecReload` 的多行语法按顺序执行, 命令依次命名为 `start.N` / `stop.N` /
`reload.N`. 阶段超时 (`TimeoutStartSec` / `TimeoutStopSec`) 由状态机与 actor
统一控制, SubProc 自身不处理超时.

## 重启

ServiceS 只负责单次运行 (启动, reload, 停止, 强制终止). 重启由 ServiceD 内部的
actor `ServiceRestart` 实现, 与 ServiceD 主 actor 并行:

- 手动 `restart`: ServiceD 把 restart 类命令交给 ServiceRestart 决策. 活跃
  service 由 ServiceD 向 ServiceS 发送 restart 命令, ServiceS 按特殊 stop 执行
  (优先级低于 stop), 退出时把原因标记为 restart. ServiceRestart 收到退出事件后经
  UnitD 发送 start, 调用方回执在新实例启动完成后返回.

- 自动重启: ServiceS 自然退出时上报退出原因. ServiceRestart 按 `Service.Restart`
  策略决定是否重启, 经 `Service.RestartSec` 延时后经 UnitD 启动,
  并统计自动重启次数. 启动限流 (`Unit.StartLimitIntervalSec` /
  `Unit.StartLimitBurst`) 统一由 ServiceD 处理, 不区分手动 start 与自动 restart.

- 竞态处理: ServiceD 执行 start / stop / kill 等命令前, 先让 ServiceRestart
  确认并取消等待中的重启, 再继续处理. 只有 stop / kill 会取消已交给 ServiceS
  的手动 restart. start 在 service 未运行时取消旧启动与自动重启,
  运行中则只转发幂等 start. reload / reset-failed 只取消等待中的自动重启. 活跃
  service 的重复 restart 直接拒绝, 保留原 restart. ServiceRestart 发出的 start
  携带启动代号, stop / kill / 新的手动 start 会清除正在投递的旧启动,
  过期代号对应的 start 会被拒绝, 避免 stop 之后迟到的重启再次拉起 service.

ServiceRestart 启动 service 时通过 UnitD 发送 start, 由 UnitD 重新提供最新配置.
因此 daemon-reload 后 restart 会自动使用新配置. 已从配置移除的 service 则 stop
成功, start 失败 (unit 不存在). ServiceD 保存的 unit 配置仅用于查询.

ServiceS 进入 `Dead` / `Failed` 终态后请求退出, ServiceD 回收后把退出事件转发给
ServiceRestart. `RemainAfterExit=yes` 成功退出时 ServiceS 停在 `Exited` (单元仍
active), 不涉及重启.

## 退出时的命令竞态

ServiceS 是临时 actor, 输出 `RequestExit` 后等待 ServiceD 回收,
期间不再接受有副作用的命令 (`exiting` 标志): 停止类命令直接返回成功,
其它命令返回错误, 客户端重试即可 (会创建新的 ServiceS). 这与 systemd 不同,
systemd 的 unit 常驻, 不存在这个窗口.

自然退出触发的停止阶段期间同样拒绝 start / reload, `stop` / `kill` / `restart`
则接管当前停止流程 (restart 完成后仍上报 restart 退出原因).

## 命令并发与优先级

单个 service 同一时刻最多执行一个命令. 状态机用 `op` 记录正在执行的命令.
已接受的命令等待操作完成后回复.

- 重复命令或低优先级命令立即返回错误, 不排队.

- 更高优先级命令会立即中断当前命令, 被中断的命令返回错误.

- 优先级 (从低到高): start / reload < restart < stop < kill.

例如: 启动尚未完成时, stop 可以中断启动并正常停止, kill 可以立即强制终止.
正在停止时, start 等低优先级命令直接返回错误.

## 优雅退出与 soft-reboot

退出 / soft-reboot 由 `sysd::server::route` 决定: 先停止所有 unit, 再通知 Server
退出. 退出后记录日志, 等待落库, 并对数据库执行一次 vacuum. soft-reboot
用相同命令行参数重启自身.

停止所有 unit 由 UnitD 控制: 先请求 ServiceD 并发停止 (StopAll) 所有 service, 在
`SYSD_TIMEOUT_STOP_S` 内等待完成, 超时则请求 ServiceD 并发强制终止 (KillAll)
剩余的 service. ServiceD 处理 StopAll / KillAll 时不阻塞主循环,
期间仍能响应查询等消息.

作为 SCM 服务运行时, soft-reboot 不上报 SERVICE_STOPPED 直接退出, 由 SCM
重新拉起 (见 [win.md](win.md)), 不在进程内自行重启.

启动流程 (命令行解析, 唯一性检测, 配置加载, 数据库打开, 启动 default.target,
进入 IPC 主循环) 见 `sysd::init` 代码注释.
