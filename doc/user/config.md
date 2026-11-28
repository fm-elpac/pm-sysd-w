# pm-sysd-w 配置文件参考

pm-sysd-w 使用基于 `pm-tc` 的集中式 toml 格式, 多个 unit 写在一个文件里.
此处描述初版 (简单实现) 支持的配置字段.

## 顶层

```toml
pm_tc = 1
```

- `pm_tc = 1` 必填, 表示 pm-tc 配置格式版本.

- 支持 pm-tc 的 `[[include]]` 功能, 可以将主配置文件拆成多个 toml 文件, 并引用.

- `[env]` 段 (可选) 用于 pm-sysd-w 自身配置, 详见下文 `[env]` 章节.

## unit (service)

每个 `[[t.sysd]]` 定义一个 unit (初版仅支持 `service` 类型). 配置通过 `env:XXX`
字段传入, 字段名与 systemd unit 文件的段/键类似.

- bool 字段支持 systemd 语法: `1` / `yes` / `on` / `true` 表示正值, `0` / `no` /
  `off` / `false` 表示负值.

### `env:Unit.*` (通用)

| 字段                             | 类型     | 必填 | 默认 | 说明                                  |
| -------------------------------- | -------- | ---- | ---- | ------------------------------------- |
| `env:Unit`                       | 字符串   | 是   | -    | unit 名称, 目前只支持 `.service` 后缀 |
| `env:Unit.Description`           | 字符串   | 否   | 空   | 描述                                  |
| `env:Unit.StartLimitIntervalSec` | 非负整数 | 否   | `10` | 启动限流时间窗口 (秒), `0` 表示不限流 |
| `env:Unit.StartLimitBurst`       | 非负整数 | 否   | `5`  | 启动限流次数, `0` 表示不限流          |

- `启动限流窗口` 内超过次数后拒绝启动 / 停止自动重启.

### `env:Service.*`

| 字段                                  | 类型     | 必填 | 默认       | 说明                                         |
| ------------------------------------- | -------- | ---- | ---------- | -------------------------------------------- |
| `env:Service.Type`                    | 枚举     | 否   | `simple`   | 启动类型, 取值见下                           |
| `env:Service.RemainAfterExit`         | bool     | 否   | `no`       | 进程退出后是否仍视为 active                  |
| `env:Service.ExecStart`               | 字符串   | 否   | -          | 启动命令 (程序路径 + 参数). 支持 `多行语法`. |
| `env:Service.ExecStop`                | 字符串   | 否   | -          | 停止命令. 支持 `多行语法`.                   |
| `env:Service.ExecReload`              | 字符串   | 否   | -          | reload 命令. 支持 `多行语法`.                |
| `env:Service.Restart`                 | 枚举     | 否   | `no`       | 重启策略, 取值见下                           |
| `env:Service.RestartSec`              | 非负整数 | 否   | `1`        | 重启前等待时间 (秒), 仅 Restart != no 时有效 |
| `env:Service.TimeoutStartSec`         | 非负整数 | 否   | `90`       | 启动 / reload 阶段超时 (秒), `0` 表示不超时  |
| `env:Service.TimeoutStopSec`          | 非负整数 | 否   | `90`       | 停止阶段超时 (秒), `0` 表示不超时            |
| `env:Service.WorkingDirectory`        | 字符串   | 否   | 继承 init  | 工作目录                                     |
| `env:Service.Environment`             | 字符串   | 否   | -          | 环境变量, `NAME=VALUE`. 支持 `多行语法`.     |
| `env:Service.LogRateLimitIntervalSec` | 非负整数 | 否   | `[env]` 值 | 日志限流时间窗口 (秒), `0` 表示不限速        |
| `env:Service.LogRateLimitBurst`       | 非负整数 | 否   | `[env]` 值 | 日志限流次数, `0` 表示不限速                 |

- `Service.LogRateLimitIntervalSec` / `Service.LogRateLimitBurst` 为此 unit
  的日志限流配置, 未指定时取 `[env]` 中的全局默认值. 任一为 `0` 表示此 unit
  不限速.

`Type` 取值:

| 值        | 说明                                                                           |
| --------- | ------------------------------------------------------------------------------ |
| `simple`  | (默认) 启动即视为 active                                                       |
| `oneshot` | 进程退出 (成功) 视为启动完成, 不持续运行. `start` 命令等待 ExecStart 执行完成. |

`Restart` 取值:

| 值           | 说明                                |
| ------------ | ----------------------------------- |
| `no`         | (默认) 不自动重启                   |
| `always`     | 退出后总是重启                      |
| `on-failure` | 仅异常退出 (非零退出码/信号) 时重启 |

#### `Exec*` 说明

所有此类字段 (`ExecStart`, `ExecStop`, `ExecReload`) 都使用 pm-tc
来切分命令行参数 (相当于 `pm-tc --exec-eval`). 不支持 shell 的引号/转义语法.

#### `ExecStart` 和 `ExecStop` 的必填

整体原则是, 此 service 必须有意义. 具体规则为:

- `ExecStart` 和 `ExecStop` 不能同时为空. 因为这相当于此 service 什么都不做.

- 若 `Type=simple`, 则 `ExecStart` 必填. 因为 `simple`
  的语义就是一直运行某个东西, 所以需要有东西来运行.

- 多条 `ExecStart` 只允许 `Type=oneshot`.

- 若 `ExecStart` 为空, 必须同时使用 `RemainAfterExit=yes`, 此时, 此 service
  启动时立即成功. 因为, 如果 `RemainAfterExit=no`, 就相当于什么都不做.

- `Type=oneshot` 不允许 `Restart=always`, `Restart=on-failure` 允许.

#### `Environment` 取值

写一个 `env:Service.Environment` 只能设置一个环境变量. 如果需要多个环境变量,
请使用 `多行语法`.

### `env:Install.*`

| 字段                   | 类型   | 必填 | 默认 | 说明                                                   |
| ---------------------- | ------ | ---- | ---- | ------------------------------------------------------ |
| `env:Install.WantedBy` | 字符串 | 否   | 空   | 所属 target, 只支持 `default.target`. 支持 `多行语法`. |

### `env:Win.*` (Windows 专属扩展)

| 字段                     | 类型 | 必填 | 默认 | 说明                   |
| ------------------------ | ---- | ---- | ---- | ---------------------- |
| `env:Win.CreateNoWindow` | bool | 否   | `no` | console 程序去除黑窗口 |

- `Win.CreateNoWindow` 在启动进程时设置 `CREATE_NO_WINDOW` 标志, 从而避免显示
  console 窗口.

---

仅 Windows 有效, Linux 忽略.

## 多行语法

因为 toml 不支持重复 key, 所以为了支持类似 systemd unit 文件中, 连续写多个
(多行) `ExecStart=` 或 `Environment=` 的功能, 引入此 `多行语法`.

`多行语法` 表示依次执行多个命令, 或相应配置有多个 (比如指定多个环境变量).

比如:

| 写法 (键, key)            | 前缀 (prefix)       | 后缀 (suffix) | 备注     |
| :------------------------ | :------------------ | :------------ | :------- |
| `env:Service.ExecStart`   | `Service.ExecStart` | ``            | 空字符串 |
| `env:Service.ExecStart.1` | `Service.ExecStart` | `1`           |          |
| `env:Service.ExecStart.2` | `Service.ExecStart` | `2`           |          |
| `env:Service.ExecStart.a` | `Service.ExecStart` | `a`           |          |
| `env:Service.ExecStart.b` | `Service.ExecStart` | `b`           |          |
| `env:Service.ExecStart.c` | `Service.ExecStart` | `c`           |          |

- 写法: 在 toml 配置文件中的实际写法.

- 前缀: pm-sysd-w 支持的配置项, 本文档前面已经说明.

- 后缀: 用户自定义的部分, 使用 `.` 与前缀分隔 (前缀后面的都是后缀,
  后缀内部可以使用 `.`).

  后缀按 `字符串升序` 进行排序 (空字符串/更短的字符串排在前面).

  建议使用不会导致歧义的方式, 避免意外排序结果. 比如, 10 条以内时, 使用 `.1`,
  `.2` 这样的后缀. 100 条以内时, 使用 `.01`, `.02` 这样的后缀.

注意: 不支持 `env:Service.ExecStart.` 这样的写法 (报错),
因为此时后缀仍然是空字符串. 这种情况应使用 `env:Service.ExecStart` 这种写法.

## 内置 target

目前仅支持内置 target, 不支持自定义:

| target           | 说明                           |
| ---------------- | ------------------------------ |
| `default.target` | init 启动后的默认 target       |
| `timers.target`  | (保留) 用于 timer              |
| `exit.target`    | init 退出时 (与所有 unit 冲突) |

## 校验限制

- pm-tc 加载的全部 toml 文件总大小不得超过 10MB, 超出立即失败.

- `--reload` 输出的 JSON 大小不得超过 10MB, 超出报错且不写 stdout.

- unit 名称最长 500 字节 (utf-8), 且必须通过 pm-tc 变量名检查. 名称必须以
  `.service` / `.timer` / `.target` 后缀结尾, 且后缀前不能为空.

  初版仍只实现 `service` 类型, `.timer` / `.target` 名称会被拒绝.

- 单个受支持的 `env:` 键/值对, `键` 最长 500 字节 (utf-8), `值` 最长 20KB
  (utf-8).

  单个 unit 的全部受支持的 `键` + `值`, 总长不得超过 500KB.
  不支持的键不参与统计.

- pm-tc 加载配置必须在 2 秒以内完成, 否则报错. 这是为了避免类似死循环 (卡死)
  的指数爆炸式计算.

## `[env]` (自身配置)

`[env]` 段 (可选) 用于 pm-sysd-w 自身配置:

| 字段                             | 类型     | 必填 | 默认                  | 说明                                                 |
| -------------------------------- | -------- | ---- | --------------------- | ---------------------------------------------------- |
| `SYSD_DB`                        | 字符串   | 否   | `pm_sysd_w_v1.db`     | 主数据库路径 (相对路径相对于主配置文件目录)          |
| `SYSD_DB_LOG`                    | 字符串   | 否   | `pm_sysd_w_v1.log.db` | 日志数据库路径 (相对路径相对于主配置文件目录)        |
| `SYSD_DB_LOG_NO_INDEX`           | bool     | 否   | `0`                   | 日志表不创建索引, 仅允许 `0` / `1`                   |
| `SYSD_LOG_RETENTION_M`           | 非负整数 | 否   | `4320` (72 小时)      | 日志保留时长 (分钟)                                  |
| `SYSD_LOG_TOTAL_BYTE`            | 非负整数 | 否   | `2147483648` (2GB)    | 存储的日志数据总大小 (字节), 最小 `4194304` (4MB)    |
| `SYSD_LOG_CLEAN_M`               | 非负整数 | 否   | `60` (60 分钟)        | 日志自动清理间隔 (分钟)                              |
| `SYSD_LOG_CLEAN_SIZE_S`          | 非负整数 | 否   | `600` (10 分钟)       | 日志数据大小检查间隔 (秒)                            |
| `SYSD_LOG_FILE_DIR`              | 字符串   | 否   | 未设置                | 日志文件目录, 设置后禁用日志数据库                   |
| `SYSD_LOG_FILE_BYTE`             | 非负整数 | 否   | `104857600` (100MB)   | 单个日志文件最大大小 (字节), 最大 `4294967296` (4GB) |
| `SYSD_LOG_RATE_LIMIT_INTERVAL_S` | 非负整数 | 否   | `30` (秒)             | 日志限流时间窗口 (秒), `0` 表示不限速                |
| `SYSD_LOG_RATE_LIMIT_BURST_N`    | 非负整数 | 否   | `10000`               | 日志限流次数, `0` 表示不限速                         |
| `SYSD_LOG_RO_QUERY_TIMEOUT_MS`   | 非负整数 | 否   | `10000` (10 秒)       | 单次日志查询超时 (毫秒), `0` 表示不超时              |
| `SYSD_TIMEOUT_STOP_S`            | 非负整数 | 否   | `300` (秒)            | 全局退出超时 (秒)                                    |

- `SYSD_DB` 与 `SYSD_DB_LOG` 仅启动时读取, daemon-reload 不更换.

- `SYSD_DB` 与 `SYSD_DB_LOG` 不能指定同一个文件, 否则报错.

- `SYSD_DB_LOG_NO_INDEX` 只接受 `0` 或 `1`, 缺省 `0`. 设为 `1`
  时新建日志数据库的日志表不创建索引, 适合大量小日志的纯追加写入,
  不考虑日志查询性能. 此选项仅影响新建日志数据库, 已存在的日志数据库不改变.

- `SYSD_LOG_FILE_DIR` 设置后使用日志文件模式, 不再使用日志数据库.
  日志数据写入此目录下的多个 `ULID.log` JSONL 文件.
  相对路径相对于主配置文件目录.

  不同的 pm-sysd-init 实例不能使用相同的日志文件目录, 必须分开, 否则日志查询会出
  BUG.

- `SYSD_LOG_FILE_BYTE` 只在日志文件模式下生效, 限制单个 `ULID.log` 文件的大小.
  单个文件写入将超过此值时自动换新文件. 最大允许 4GB, 超出报错.

- `SYSD_LOG_TOTAL_BYTE` 限制存储的日志数据总大小. 日志清理时,
  除了按保留时长清理旧数据外, 还会检查总大小, 超限时优先删除更旧的数据. 最小允许
  4MB, 小于报错.

- `SYSD_LOG_CLEAN_M` 与 `SYSD_LOG_RETENTION_M` 的单位是分钟. `SYSD_LOG_CLEAN_M`
  为固定周期自动清理的间隔, `SYSD_LOG_RETENTION_M` 为日志保留时长.

- `SYSD_LOG_CLEAN_SIZE_S` 的单位是秒, 为日志数据大小检查间隔.
  每次检查统计日志数据总大小 (数据库文件大小或日志文件总大小), 只有超过
  `SYSD_LOG_TOTAL_BYTE` 时才触发一次日志清理.
  此检查用于在短时间写入大量日志时尽快清理, 避免 `SYSD_LOG_CLEAN_M`
  周期过长导致日志数据总大小限制暂时失效.

- `SYSD_LOG_RATE_LIMIT_INTERVAL_S` 与 `SYSD_LOG_RATE_LIMIT_BURST_N` 为日志限流
  的全局默认值, 可被 unit 的 `Service.LogRateLimit*` 覆盖.
  在时间窗口内超过次数的日志将被丢弃, 并写入一条 `lost` 汇总日志. 任一为 `0`
  表示不限速.

- `SYSD_LOG_RO_QUERY_TIMEOUT_MS` 的单位是毫秒, 为 `pm-sysd-log --query`
  单次查询的超时, `0` 表示不超时. 超时后 pm-sysd-init 终止查询进程,
  本次查询失败, 下次查询会重新启动查询进程. daemon-reload 后,
  正在进行的查询仍使用旧值, 之后的查询使用新值.

- `SYSD_TIMEOUT_STOP_S` 的单位是秒, 为全局退出超时. 退出时先请求所有 service
  优雅停止, 超过此时间仍未停止的 service 会被强制终止 (kill). 单个 unit
  的停止超时仍由 `Service.TimeoutStopSec` 控制. Windows 服务模式下, 此值的 2
  倍同时作为 SCM preshutdown 超时.

- 修改以下日志配置后执行 daemon-reload 即可生效, 无需重启 pm-sysd-init:
  `SYSD_LOG_FILE_BYTE`, `SYSD_LOG_TOTAL_BYTE`, `SYSD_LOG_CLEAN_M`,
  `SYSD_LOG_CLEAN_SIZE_S`, `SYSD_LOG_RETENTION_M`,
  `SYSD_LOG_RO_QUERY_TIMEOUT_MS`.

- 其余配置仅启动时读取, daemon-reload 不生效: `SYSD_DB`, `SYSD_DB_LOG`,
  `SYSD_DB_LOG_NO_INDEX`, `SYSD_LOG_FILE_DIR`, `SYSD_TIMEOUT_STOP_S`.
  `SYSD_LOG_RATE_LIMIT_INTERVAL_S` 与 `SYSD_LOG_RATE_LIMIT_BURST_N` 在
  daemon-reload 后仅对之后新建的 unit 生效, 已创建的 unit 仍使用旧值.

- 3 种日志写入模式 (带索引 / 无索引 / 日志文件) 的对比与选择建议, 见 `log.md`.

## 环境变量配置

pm-sysd-init, pm-sysd-ctl, pm-sysd-log 在启动时读取一组环境变量,
用于覆盖内置的防御限制. 未设置时使用默认值. 设置了但解析失败, 输出警告,
使用默认值.

这些值只在程序启动 / 初始化时读取一次, 之后不再改变.

数值单位由变量名结尾决定:

| 后缀    | 单位        |
| ------- | ----------- |
| `_BYTE` | 字节        |
| `_N`    | 个数        |
| `_MS`   | 毫秒 (整数) |
| `_M`    | 分钟 (整数) |

### pm-sysd-init 使用

| 环境变量                              | 默认值          | 说明                           |
| ------------------------------------- | --------------- | ------------------------------ |
| `SYSD_CONF_LIMIT_TOTAL_BYTE`          | 10485760 (10MB) | 全部 toml 文件总大小上限       |
| `SYSD_LIMIT_UNIT_NAME_BYTE`           | 500             | unit 名称最大长度              |
| `SYSD_LIMIT_UNIT_KEY_BYTE`            | 500             | `env:` 键最大长度              |
| `SYSD_LIMIT_UNIT_VALUE_BYTE`          | 20480 (20KB)    | `env:` 值最大长度              |
| `SYSD_LIMIT_UNIT_TOTAL_BYTE`          | 512000 (500KB)  | 单个 unit 键值总长上限         |
| `SYSD_LIMIT_IPC_M_BYTE`               | 10485760 (10MB) | 单条 IPC 消息最大长度          |
| `SYSD_LIMIT_IPC_SEND_TIMEOUT_MS`      | 1000            | 单条 IPC 消息发送超时          |
| `SYSD_LIMIT_IPC_RECV_TIMEOUT_MS`      | 1000            | 单条 IPC 消息接收超时          |
| `SYSD_LIMIT_IPC_CONN_N`               | 200             | 主管道最大并发连接数           |
| `SYSD_LIMIT_IPC_CONN_RO_N`            | 50              | 只读管道最大并发连接数         |
| `SYSD_LIMIT_IPC_HANDSHAKE_TIMEOUT_MS` | 1000            | 握手超时                       |
| `SYSD_LIMIT_IPC_IDLE_TIMEOUT_MS`      | 1000            | 空闲超时                       |
| `SYSD_LIMIT_RELOAD_SOFT_TIMEOUT_MS`   | 1000            | 加载进程软超时                 |
| `SYSD_LIMIT_RELOAD_HARD_TIMEOUT_MS`   | 2000            | 加载进程硬超时                 |
| `SYSD_LIMIT_LOG_LINE_BYTE`            | 512000 (500KB)  | 单条日志最大长度               |
| `SYSD_LIMIT_LOG_PAGE_N`               | 10000           | 单次日志分页最大条数           |
| `SYSD_LIMIT_WARN_INTERVAL_MIN_MS`     | 1000            | 丢弃日志警告的最小间隔         |
| `SYSD_LIMIT_LOG_PENDING_BYTE`         | 10485760 (10MB) | 待写入日志数据总大小上限       |
| `SYSD_LIMIT_LOG_PENDING_N`            | 100000          | 日志批发线程内部缓冲区最大条数 |
| `SYSD_LIMIT_LOG_CHANNEL_CAPACITY_N`   | 1000            | 日志输入 MPSC 通道容量         |
| `SYSD_LIMIT_DB_CHANNEL_CAPACITY_N`    | 1000            | 数据库读写线程缓冲区大小       |
| `SYSD_LIMIT_CHANNEL_CAPACITY_N`       | 64              | 通用 MPSC 通道容量             |
| `SYSD_LIMIT_STARTUP_WAIT_TIMEOUT_MS`  | 5000            | 退出时等待启动结果的最长时间   |

### pm-sysd-ctl / pm-sysd-log 使用

| 环境变量                                   | 默认值          | 说明                       |
| ------------------------------------------ | --------------- | -------------------------- |
| `SYSD_LIMIT_IPC_M_BYTE`                    | 10485760 (10MB) | 单条 IPC 消息最大长度      |
| `SYSD_LIMIT_IPC_SEND_TIMEOUT_MS`           | 1000            | 单条 IPC 消息发送超时      |
| `SYSD_LIMIT_IPC_RECV_TIMEOUT_MS`           | 1000            | 单条 IPC 消息接收超时      |
| `SYSD_LIMIT_IPC_CONNECT_TIMEOUT_MS`        | 200             | Windows 管道连接总耗时上限 |
| `SYSD_LIMIT_IPC_CONNECT_RETRY_INTERVAL_MS` | 20              | Windows 管道连接重试间隔   |

`SYSD_LIMIT_IPC_M_BYTE`, `SYSD_LIMIT_IPC_SEND_TIMEOUT_MS`,
`SYSD_LIMIT_IPC_RECV_TIMEOUT_MS` 为 init 与 ctl/log 共用.

建议两侧使用相同配置, 否则可能出现一端能发送而另一端拒绝的情况.

## 示例

见 `example/pm_sysd_w.conf.toml`.

## 初版范围 (未支持)

- 不支持 unit 间依赖关系.

- 不支持自定义 `target`.

- 不支持 systemd 的 `模板 unit` 用法 (比如 `NAME@.service` 形式).

- 未列出的字段初版暂不实现.

  以 `Unit.` / `Service.` / `Install.` / `Timer.` / `Win.` 开头且未列出的字段,
  在 init 启动加载配置与 `daemon-reload` 时会写警告日志 (可用 `pm-sysd-log`
  查看), 然后忽略.

  其余字段静默忽略.
