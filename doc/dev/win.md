# Windows 集成 (pa / p_w / p_u)

本页记录平台抽象与 Windows 集成相关内容. `unsafe` 代码见 [unsafe.md](unsafe.md).

## 平台抽象 (pa)

`pa` 是底层平台抽象接口, 使用条件编译选择实现: Windows 用 `p_w` (主要平台),
Linux 用 `p_u` (仅用于测试). 其余模块只依赖 `pa`.

抽象两部分差异: 进程管理 (启动 / 停止 / 读取输出), 与 IPC 连接 (命名管道 / UNIX
socket).

## Windows 实现 (p_w)

`p_w` 只包含平台相关代码, 不做抽象 / 封装. IPC 使用命名管道, 只允许本机连接,
禁止网络连接.

进程的优雅终止 (`pa::NativeProc::term`) 在 Windows 上执行 `taskkill /PID` (不带
`/F`), 只请求进程自行退出, 失败时只输出 error 日志并忽略.

## Linux 实现 (p_u)

`p_u` 仅用于方便测试. IPC 使用当前目录的 UNIX socket.

## 命名管道与权限

命名管道名称由 `pa::Instance` 决定. `--system` 实例额外创建只读管道,
供普通用户进行只读查询. 具体名称与 ACL 见 `pa` / `p_w::acl` 代码注释.

命名管道权限的手动验证脚本为 `test/test-permission.ps1` (需管理员,
自动化测试不覆盖跨用户权限).

## 安装脚本与 Windows 服务

`install/setup.ps1` 是实验性的安装 / 卸载脚本 (per-user 服务模板),
行为见用户文档与脚本本身. `pm-sysd-init` 的 Windows 服务 (SCM) 集成见
`p_w::service` 代码注释.

SCM 状态上报与核心流程同步: 向 UnitD 发送 StartDefaultTarget 后上报
SERVICE_RUNNING, 不等待 default.target 启动完成. Route 向 UnitD 发送 Exit 后上报
SERVICE_STOP_PENDING, 不等待所有 unit 停止完成. 普通命令行模式的状态上报只输出
debug 日志, 不调用 SetServiceStatus.

配置加载后设置 SCM preshutdown 超时, 取配置文件 `[env] SYSD_TIMEOUT_STOP_S` 的 2
倍值 (默认 600 秒), 给 pm-sysd-init 自身退出留出时间. 运行状态接受 preshutdown
控制, 收到后与 stop / shutdown 一样触发优雅退出. 启动阶段的等待提示为 10 秒,
停止阶段使用相同的 preshutdown 超时.

安装脚本会把服务恢复动作配置为 "始终重新启动". 服务模式下 init 执行 soft-reboot
时不上报 SERVICE_STOPPED 直接结束进程, SCM 视为异常终止并重新拉起,
因此不在进程内自行 fork. exit (含 SCM 发起的停止) 上报 SERVICE_STOPPED,
不会重启. 注意 soft-reboot 必须直接结束进程: 仅从服务主函数返回时, SCM
的分发器会继续等待.

## 已知限制

安装脚本把 exe 放在当前用户目录, 但服务模板是机器级 (HKLM) 配置,
因此目前仅适合单用户场景.
