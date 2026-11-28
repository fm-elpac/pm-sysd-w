# 日志模块 (logd)

`logd` 是日志核心逻辑 (类似 journald, 简化实现). 日志写入由 `logd`
(日志批发线程, pub API) 与 `db` 模块的日志写入线程协作完成.

日志查询通常由 `pm-sysd-log` 程序自行打开日志数据库或日志文件目录完成,
底层查询功能在 `db` 与 `logd::log_file` 模块. `--system` 只读管道的查询由 init
代理 (见下文).

`logd` 负责: 日志写入 (含运行中进程 stdout/stderr 采集), 日志自动清理.

配置 `[env] SYSD_LOG_FILE_DIR` 后启用日志文件模式: 不再使用 sqlite 日志数据库,
日志写入 `logd::log_file` 模块的 JSONL 文件 (文件名 `ULID.log`). 此模式没有索引,
分页使用 "日志文件 + 文件内字节偏移" 游标 (见 `jsonl` 模块的 `SdLogCursor`).

按条数定位 (`Start` / `End`) 时只从最旧/最新一端扫描到目标位置 (跳过指定条数),
游标查询从游标位置继续扫描, 都不再全量扫描日志文件. 升序正向读取, 降序反向读取
(只使用固定大小的缓冲区). 分页查询不统计匹配日志的总条数 (`total` 恒为 0),
需要时调用 `LogFileQuery::total` 单独统计. `pm-sysd-log --query`
代理模式同样不做统计, `total` 始终为 0.

防御性限制见 [limit.md](limit.md).

- logd 配置分为两部分. 不可变配置 `LogdConf0` (`db_log_path`, `db_log_no_index`,
  `log_file_dir`) 只在启动时使用, 修改后必须重启 pm-sysd-init. 运行时配置
  `LogdConf` (日志文件大小上限, 数据总大小上限, 清理间隔, 保留时长,
  日志查询超时) 可在运行时通过 `LogD::set_conf()` 更新并立即生效. daemon-reload
  加载成功后, UnitD 调用 `LogD::set_conf()` 同步新的运行时配置 (配置未变时为
  no-op). 查询超时在每条查询开始时读取, 因此正在进行的查询仍使用旧值.

- 对外句柄 `LogD` 可 clone, 只持有消息发送端等轻量数据. `LogSrc`
  写入时等待投递到所属 unit 的 `LogUnit`, 由 `LogUnit` 再用 `try_send`
  转发给日志批发线程 (可能丢弃).

- `LogSrc::flush()` 只等待本 src 之前写入的日志都 (尝试) 投递到日志批发线程
  (允许丢弃), 不涉及日志批发线程及之后的行为, 后续 flush 见 `LogD::flush()`.

- 每条日志带 `src` 与 `seq` (`u32`, 由 `LogSrc` 在源头分配). 同一 src 的 `seq`
  从 0 连续递增, 允许回卷. `pm-sysd-log` 输出时按 (unit, src) 跟踪 `seq`,
  发现缺口时插入 journalctl 风格的 `-- N log entries lost (...) --` 提示行,
  显示丢失条数 (见 `sysu::log`). 输出范围的首条只作基线, `seq` 回退 (src
  重新创建) 与重复不报告丢失.

- 每个 unit 的 `LogUnit` 还做单 unit 日志限速: 在
  `Service.LogRateLimitIntervalSec` 时间窗口内最多转发
  `Service.LogRateLimitBurst` 条, 超出丢弃并在窗口结束时写一条 `lost` 汇总.
  任一为 `0` 表示不限速. `LogUnit::set_limit()` 可在运行时更新限速参数
  (参数未变时为 no-op), `LogUnit::exit()` 可命令其退出.

- `LogUnit` 的生命周期: `UnitD` 只持有当前配置中存在的 unit 的 `LogUnit`.
  daemon-reload 成功后, `UnitD` 对保留的 unit 调用 `set_limit()` 更新限速参数,
  并把从配置消失的 unit 的 `LogUnit` 通过 `ServiceDM::Reload(ServiceDR)` 交给
  `ServiceD`.

  `ServiceD` 只保留仍有运行中 service 的 unit 的 `LogUnit`. 对应 service 停止,
  或发现没有运行中 service 时, `ServiceD` 调用 `LogUnit::exit()` 后丢弃它.
  `UnitD` 退出前最后一步也会对自己的全部 `LogUnit` 调用 `exit()`.

- 日志批发线程持有一个内部缓冲区, 同时检查待写总条数
  (`SYSD_LIMIT_LOG_PENDING_N`) 与总大小 (`SYSD_LIMIT_LOG_PENDING_BYTE`),
  任一达到限制时丢弃日志并限速警告.

- 数据库模式下, 日志写入线程每次批发一批日志, 在单个 sqlite 事务内批量写入.

- 文件模式下, 日志写入线程把一批日志逐条追加到当前 JSONL 文件, 经 BufWriter 缓冲
  (容量同 `SYSD_LIMIT_LOG_PENDING_BYTE`), 缓冲满或 flush 时落盘.

  单个日志文件最大 4GB (32 bit 字节寻址上限),
  写入后大小将超过时关闭当前文件并换新 `ULID.log`, 不删除旧文件.
  查询时同样检查每个文件大小, 超过 4GB 的单个文件用 `warn!` 提示并跳过.

  32 bit 字节寻址同时用于查询游标中的文件内字节偏移.

- debug 空模式 (`SYSD_DEBUG_LOG_NULL=1`, 仅调试用) 下,
  日志写入线程不做任何实际写入, 只统计接收到的日志条数与内容 (`msg`) 字节数,
  退出前用 `debug!` 输出单行 JSON (标记 `log-debug-null`),
  供日志写入压力测试脚本解析.

  启用后禁用其余日志写入线程. 此模式类似 `/dev/null`,
  用于测量日志接收路径的吞吐上限.

- 日志输入 MPSC 通道容量 (`SYSD_LIMIT_LOG_CHANNEL_CAPACITY_N`)
  限制通道内堆积的消息数量, 避免批发线程来不及处理时无限堆积.
  待写日志数据最大占用约 2 倍限制的内存: 批发线程内部缓冲,
  加上已发给日志写入线程待写入的一批数据.

- 进程 stdout/stderr 由后台任务按行读取, 流式解码 (Linux UTF-8, Windows 支持 ACP
  回退).

- pm-sysd-log 普通连接直接打开日志数据库 (或日志文件) 做分页查询, 不再经过 init
  的 IPC, 因此无单条消息长度限制.

  `--system` 只读管道连接由 init 代理查询: init 启动 `pm-sysd-log --query` 进程,
  通过 stdin/stdout JSONL 转发查询并返回结果. 代理路径受 IPC
  单条消息长度与超时限制, 分页大小限制逻辑也在此路径生效.

- 日志自动清理与手动清理 (`pm-sysd-log --clean`) 都由 `logd::clean` 的内部 task
  串行执行, 一次只阻塞运行 1 个 clean. 手动清理只等待投递完成, 不等待清理完成,
  清理结果稍后通过回复通道返回. 已有清理正在运行时,
  新的手动清理请求立即通过回复通道返回错误, 不排队阻塞等待.

---

具体实现细节见 `logd` 与 `db` 模块的代码注释.

压力测试与参数实验结果见 [log_test.md](log_test.md).
