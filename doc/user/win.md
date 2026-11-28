# Windows 集成 / 专属功能

pm-sysd-w 主要面向 Windows. 与 Linux (仅测试用) 相比, Windows 上多了以下内容:

- `env:Win.CreateNoWindow` 配置: 启动进程时设置 `CREATE_NO_WINDOW`, 避免 console
  程序显示黑窗口 (详见 [config.md](config.md)).

- Windows per-user 服务自动启动 (SCM 集成): `install/setup.ps1 install-user`
  会把 `pm-sysd-init --user` 安装为 per-user 服务, 用户登录时自动启动, 并把
  恢复动作配置为 "始终重新启动" (详见 [install.md](install.md)).

- 普通用户只读连接 `--system` 实例 (详见 [ctl.md](ctl.md)).

## 优雅终止

Windows 上进程的优雅终止 (`term`) 通过执行 `taskkill /PID` (不带 `/F`) 实现.
它只是请求进程自行退出: GUI 程序会收到 `WM_CLOSE`, 但 console
程序通常无法被这样请求退出. `taskkill` 失败时只输出 error 日志并忽略,
不会强制终止.

停止 service 时, 执行 `ExecStop` 后如果主进程仍未退出 (例如 `taskkill` 无法终止
console 程序), 需要等待 `TimeoutStopSec` 超时后才会强制终止. 因此对于没有配置
`ExecStop` 且无法被 `taskkill` 终止的 service, `stop` 会固定等待
`TimeoutStopSec` (默认为 90 秒).

如果不想等待, 可以用 `pm-sysd-ctl kill` 直接强制停止 (见 [ctl.md](ctl.md)).

## 停止时的进程范围

停止 service 时只终止直接启动的进程 (主进程以及 `ExecStop` / `ExecReload` 进程),
不会终止它们自己再启动的下级进程. systemd 默认 (`KillMode=control-group`)
会终止整个 cgroup, 本项目的初版没有等价的实现.

- 会拉起更下级进程的 service, 应在 `ExecStop` 中自行清理这些进程,
  否则它们会在停止后残留 (成为孤儿进程).

- 目前没有 `KillMode` 配置, 也没有使用 Windows Job Object 来管理进程树.

## Windows 关机 / 注销时的限制

由于 Windows 的限制, 在 Windows **关机** 或用户 **注销** 时, pm-sysd-w 无法保证
(实际上几乎无法实现) 优雅停止 service:

- 在关机 / 注销阶段, Windows 不允许启动新进程 / 执行新程序, 所以 `ExecStop`
  很可能无法运行.

- 新版 Windows (Windows 10 / 11) 无法阻止关机, 系统会强制关机.
  而且每个程序只有很短的固定硬超时上限 (比如 5 秒). 也就是说, Windows
  最多等待每个程序 5 秒, 然后就会强制关机. 这个行为无法配置, 程序也无法修改.
