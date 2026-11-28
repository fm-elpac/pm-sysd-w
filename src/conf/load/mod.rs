//! 配置文件加载与解析.
//!
//! 调用 pm-tc 的 `task::plan("sysd")`, 从 `PlanDebug` 中取出所有 unit 配置,
//! 并解析为 [`Conf`].

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    fs,
    io::Read,
    path::Path,
    str::FromStr,
    time::Duration,
};

use pm_tc::{
    conf::{HasP, ReadConfFile, SrcInfo, load},
    task::{CheckEnv, env_builtin, plan},
    te::{PmtcEnv, exec_eval_2},
};

use crate::logd::LOG_FILE_MAX_BYTE;

use super::{
    def::{
        Conf, DEFAULT_SERVICE_REMAIN_AFTER_EXIT, DEFAULT_SERVICE_RESTART,
        DEFAULT_SERVICE_RESTART_SEC, DEFAULT_SERVICE_TIMEOUT_START_SEC,
        DEFAULT_SERVICE_TIMEOUT_STOP_SEC, DEFAULT_SERVICE_TYPE, DEFAULT_SYSD_DB,
        DEFAULT_SYSD_DB_LOG, DEFAULT_SYSD_DB_LOG_NO_INDEX, DEFAULT_SYSD_LOG_CLEAN_M,
        DEFAULT_SYSD_LOG_CLEAN_SIZE_S, DEFAULT_SYSD_LOG_FILE_BYTE,
        DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N, DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S,
        DEFAULT_SYSD_LOG_RETENTION_M, DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS,
        DEFAULT_SYSD_LOG_TOTAL_BYTE, DEFAULT_SYSD_TIMEOUT_STOP_S, DEFAULT_UNIT_DESCRIPTION,
        DEFAULT_UNIT_START_LIMIT_BURST, DEFAULT_UNIT_START_LIMIT_INTERVAL_SEC,
        DEFAULT_WIN_CREATE_NO_WINDOW, INSTALL_WANTED_BY, Install, RestartPolicy,
        SERVICE_ENVIRONMENT, SERVICE_EXEC_RELOAD, SERVICE_EXEC_START, SERVICE_EXEC_STOP,
        SERVICE_LOG_RATE_LIMIT_BURST, SERVICE_LOG_RATE_LIMIT_INTERVAL_SEC,
        SERVICE_REMAIN_AFTER_EXIT, SERVICE_RESTART, SERVICE_RESTART_SEC, SERVICE_TIMEOUT_START_SEC,
        SERVICE_TIMEOUT_STOP_SEC, SERVICE_TYPE, SERVICE_WORKING_DIRECTORY, SYSD_DB, SYSD_DB_LOG,
        SYSD_DB_LOG_NO_INDEX, SYSD_LOG_CLEAN_M, SYSD_LOG_CLEAN_SIZE_S, SYSD_LOG_FILE_BYTE,
        SYSD_LOG_FILE_DIR, SYSD_LOG_RATE_LIMIT_BURST_N, SYSD_LOG_RATE_LIMIT_INTERVAL_S,
        SYSD_LOG_RETENTION_M, SYSD_LOG_RO_QUERY_TIMEOUT_MS, SYSD_LOG_TOTAL_BYTE,
        SYSD_LOG_TOTAL_BYTE_MIN, SYSD_TIMEOUT_STOP_S, Service, ServiceType, UNIT, UNIT_DESCRIPTION,
        UNIT_START_LIMIT_BURST, UNIT_START_LIMIT_INTERVAL_SEC, Unit, UnitType,
        WIN_CREATE_NO_WINDOW, Win,
    },
    error::ConfError,
    limit::SysdLimit,
};

/// 已支持的 key.
///
/// 其余以 `Unit.`, `Service.`, `Install.`, `Timer.`, `Win.`
/// 开头的 key 视为不支持.
pub const SUPPORTED_KEYS: &[&str] = &[
    UNIT_DESCRIPTION,
    UNIT_START_LIMIT_INTERVAL_SEC,
    UNIT_START_LIMIT_BURST,
    SERVICE_TYPE,
    SERVICE_REMAIN_AFTER_EXIT,
    SERVICE_EXEC_START,
    SERVICE_EXEC_STOP,
    SERVICE_EXEC_RELOAD,
    SERVICE_RESTART,
    SERVICE_RESTART_SEC,
    SERVICE_TIMEOUT_START_SEC,
    SERVICE_TIMEOUT_STOP_SEC,
    SERVICE_WORKING_DIRECTORY,
    SERVICE_ENVIRONMENT,
    SERVICE_LOG_RATE_LIMIT_INTERVAL_SEC,
    SERVICE_LOG_RATE_LIMIT_BURST,
    INSTALL_WANTED_BY,
    WIN_CREATE_NO_WINDOW,
];

/// 支持 `多行语法` 的字段前缀
pub const MULTI_LINE_PREFIXES: &[&str] = &[
    SERVICE_EXEC_START,
    SERVICE_EXEC_STOP,
    SERVICE_EXEC_RELOAD,
    SERVICE_ENVIRONMENT,
    INSTALL_WANTED_BY,
];

/// 判断一个 key 是否受支持 (含 `多行语法` 变体)
fn is_supported_key(key: &str) -> bool {
    if SUPPORTED_KEYS.contains(&key) {
        return true;
    }
    MULTI_LINE_PREFIXES.iter().any(|p| {
        key.strip_prefix(p)
            .is_some_and(|suffix| suffix.starts_with('.'))
    })
}

/// 读取配置文件的默认实现
struct FsReader {
    /// 已读取的 toml 文件总字节数
    total: usize,
    /// 所有 toml 文件总大小上限 (字节)
    limit: usize,
}

impl ReadConfFile for FsReader {
    fn read(&mut self, path: &str) -> Result<String, Box<dyn Error>> {
        // 只读取剩余额度 + 1 字节, 用于在超限时立即失败, 避免把超大文件
        // 整个读入内存.
        let remaining = self.limit - self.total;
        let mut buf = Vec::with_capacity(remaining + 1);
        fs::File::open(path)?
            .take((remaining + 1) as u64)
            .read_to_end(&mut buf)?;

        if buf.len() > remaining {
            return Err(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "{}",
                    t!("conf.err_config_size_exceeded", bytes = self.limit)
                ),
            )));
        }

        let text = String::from_utf8(buf)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
        self.total += text.len();
        Ok(text)
    }
}

/// 检查环境现状的默认实现
struct FsChecker;

impl CheckEnv for FsChecker {
    fn file_exist(&mut self, path: &str) -> Result<bool, Box<dyn Error>> {
        Ok(Path::new(path).exists())
    }

    fn file_read(&mut self, _path: &str) -> Result<String, Box<dyn Error>> {
        // pm-sysd-w 不使用 pm-tc 的文件读取能力.
        // 始终报错, 避免意外读取超大文件.
        Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            t!("conf.err_file_read_unsupported").to_string(),
        )))
    }
}

/// 使用 pm-tc 的友好错误信息格式化 pm-tc 错误.
///
/// pm-tc 无法识别错误时, 回退到原始 `Display`.
fn pm_err(e: Box<dyn Error>, src: &SrcInfo) -> String {
    pm_tc::i18n::t_err(&e, src).unwrap_or_else(|| e.to_string())
}

/// 加载集中式配置文件 (路径 `conf_path`), 返回其中的所有 unit 与 数据库路径.
///
/// 内部调用 pm-tc 的 `task::plan("sysd")`.
pub fn load_conf(conf_path: &str, limit: &SysdLimit) -> Result<Conf, ConfError> {
    let conf_dir = Path::new(conf_path)
        .parent()
        .unwrap_or_else(|| Path::new("."));

    // (环境) 变量: 内置变量
    let env = env_builtin();
    // pm-sysd-w 不使用 环境变量 (当前版本)
    //env.add(env_sys());

    // 加载配置文件
    let mut src = SrcInfo::new();
    let mut rc = FsReader {
        total: 0,
        limit: limit.conf_total_byte,
    };
    let c = load(conf_path, &mut rc, &mut src).map_err(|e| ConfError::Pm(pm_err(e, &src)))?;

    // 计划执行 (拿到所有 `[[t.sysd]]` 实例的最终变量).
    // 空配置 (没有任何 `[[t.sysd]]`) 也允许加载: 此时传空 task 列表.
    let sysd_tasks = c.task.get("sysd").map(|v| v.as_slice()).unwrap_or(&[]);
    let task: Vec<String> = if sysd_tasks.is_empty() {
        Vec::new()
    } else {
        vec!["sysd".to_string()]
    };
    let mut ce = FsChecker;
    let (_, pd) = plan(&task, &c, &env, &mut ce).map_err(|e| ConfError::Pm(pm_err(e, &src)))?;

    // 数据库路径 (`[env] SYSD_DB`)
    let db_rel = pd
        .env0
        .get(SYSD_DB)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SYSD_DB.to_string());
    let db_path = resolve_path(conf_dir, &db_rel);

    // 日志数据库路径 (`[env] SYSD_DB_LOG`)
    let db_log_rel = pd
        .env0
        .get(SYSD_DB_LOG)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_SYSD_DB_LOG.to_string());
    let db_log_path = resolve_path(conf_dir, &db_log_rel);

    // 主数据库与日志数据库不能指定同一个文件
    if db_path == db_log_path {
        return Err(ConfError::BadEnv(
            t!("conf.err_db_same_file", path = db_path).to_string(),
        ));
    }

    let db_log_no_index = get_db_log_no_index(&pd.env0)?;
    let log_file_dir = get_log_file_dir(&pd.env0).map(|p| resolve_path(conf_dir, &p));
    let log_file_byte = get_log_file_byte(&pd.env0)?;
    let log_total_byte = get_log_total_byte(&pd.env0)?;
    let log_clean_interval = get_env_duration::<u64>(
        &pd.env0,
        SYSD_LOG_CLEAN_M,
        DEFAULT_SYSD_LOG_CLEAN_M,
        TimeUnit::Minutes,
    )?;
    let log_clean_size_interval = get_env_duration::<u64>(
        &pd.env0,
        SYSD_LOG_CLEAN_SIZE_S,
        DEFAULT_SYSD_LOG_CLEAN_SIZE_S,
        TimeUnit::Seconds,
    )?;
    let log_retention = get_env_duration::<u64>(
        &pd.env0,
        SYSD_LOG_RETENTION_M,
        DEFAULT_SYSD_LOG_RETENTION_M,
        TimeUnit::Minutes,
    )?;
    let log_rate_limit_interval_sec = get_env(
        &pd.env0,
        SYSD_LOG_RATE_LIMIT_INTERVAL_S,
        DEFAULT_SYSD_LOG_RATE_LIMIT_INTERVAL_S,
    )?;
    let log_rate_limit_burst = get_env(
        &pd.env0,
        SYSD_LOG_RATE_LIMIT_BURST_N,
        DEFAULT_SYSD_LOG_RATE_LIMIT_BURST_N,
    )?;
    let timeout_stop = get_env_duration::<u32>(
        &pd.env0,
        SYSD_TIMEOUT_STOP_S,
        Duration::from_secs(DEFAULT_SYSD_TIMEOUT_STOP_S.into()),
        TimeUnit::Seconds,
    )?;
    let log_ro_query_timeout = get_env_duration::<u64>(
        &pd.env0,
        SYSD_LOG_RO_QUERY_TIMEOUT_MS,
        Duration::from_millis(DEFAULT_SYSD_LOG_RO_QUERY_TIMEOUT_MS),
        TimeUnit::Milliseconds,
    )?;

    // 解析每个 unit (命令字段使用 pm-tc exec_eval 切分)
    let parse_ctx = UnitParseCtx {
        recursion_limit: c.eval_rec,
        limit,
        src: &src,
        default_log_rate_limit_interval_sec: log_rate_limit_interval_sec,
        default_log_rate_limit_burst: log_rate_limit_burst,
    };
    let mut units = Vec::new();
    let mut warnings = Vec::new();
    for (t, ht) in pd.task.iter().zip(sysd_tasks.iter()) {
        units.push(parse_unit(
            &t.env,
            &ht.as_ref().env,
            &mut warnings,
            &parse_ctx,
        )?);
    }

    // 检测重复 unit 名称 (名称重复视为配置错误)
    let mut seen = HashSet::new();
    for u in &units {
        if !seen.insert(u.name.as_str()) {
            return Err(ConfError::BadUnit(
                t!("conf.err_duplicate_unit", name = u.name).to_string(),
            ));
        }
    }

    Ok(Conf {
        units,
        db_path,
        db_log_path,
        db_log_no_index,
        log_file_dir,
        log_file_byte,
        log_total_byte,
        log_clean_interval,
        log_clean_size_interval,
        log_retention,
        log_rate_limit_interval_sec,
        log_rate_limit_burst,
        timeout_stop,
        log_ro_query_timeout,
        warnings,
    })
}

/// 解析 unit 时共享的只读上下文
#[derive(Clone, Copy)]
struct UnitParseCtx<'a> {
    /// pm-tc 的递归深度上限
    recursion_limit: u16,
    /// 防御限制
    limit: &'a SysdLimit,
    /// pm-tc 配置源信息
    src: &'a SrcInfo,
    /// `[env]` 中的日志限流时间窗口默认值
    default_log_rate_limit_interval_sec: u32,
    /// `[env]` 中的日志限流次数默认值
    default_log_rate_limit_burst: u32,
}

/// 从 pm-tc 任务的最终变量解析出一个 [`Unit`].
///
/// 变量名即 `env:XXX` 去掉前缀后的名称 (例如 `Unit`, `Service.ExecStart`).
///
/// `raw` 为配置文件中此 task 的原始 `env:XXX` 模板, 用于命令字段的
/// [`exec_eval_2`] 解析.
fn parse_unit(
    env: &BTreeMap<String, String>,
    raw: &HashMap<String, HasP<String>>,
    warnings: &mut Vec<String>,
    ctx: &UnitParseCtx,
) -> Result<Unit, ConfError> {
    let UnitParseCtx {
        recursion_limit: r,
        limit,
        src,
        default_log_rate_limit_interval_sec,
        default_log_rate_limit_burst,
    } = *ctx;
    let name = get_req(env, UNIT)?;
    let unit_type = parse_unit_name(&name, limit, src)?;
    check_unit_size(env, limit)?;

    // 对 `Unit.` / `Service.` / `Install.` / `Timer.` / `Win.`
    // 开头且不支持的 key 产生警告 (由调用方输出并写入日志), 其余 key 静默忽略.
    for key in unsupported_keys(env) {
        warnings.push(t!("conf.unsupported_key", name = name, key = key).to_string());
    }

    let description = get(env, UNIT_DESCRIPTION)
        .unwrap_or(DEFAULT_UNIT_DESCRIPTION)
        .to_string();
    // 默认值见 `conf::def` 中的常量, 用户在配置中指定时读取并解析
    let start_limit_interval_sec = get_u32(
        env,
        UNIT_START_LIMIT_INTERVAL_SEC,
        DEFAULT_UNIT_START_LIMIT_INTERVAL_SEC,
    )?;
    let start_limit_burst = get_u32(env, UNIT_START_LIMIT_BURST, DEFAULT_UNIT_START_LIMIT_BURST)?;
    // 未指定时沿用 `[env]` 中的全局默认值
    let log_rate_limit_interval_sec = get_u32(
        env,
        SERVICE_LOG_RATE_LIMIT_INTERVAL_SEC,
        default_log_rate_limit_interval_sec,
    )?;
    let log_rate_limit_burst = get_u32(
        env,
        SERVICE_LOG_RATE_LIMIT_BURST,
        default_log_rate_limit_burst,
    )?;

    let service_type = match get(env, SERVICE_TYPE) {
        None => DEFAULT_SERVICE_TYPE,
        Some("simple") => ServiceType::Simple,
        Some("oneshot") => ServiceType::Oneshot,
        Some(other) => {
            return Err(ConfError::BadUnit(
                t!("conf.err_unknown_service_type", name = name, value = other).to_string(),
            ));
        }
    };

    // 当前 task 的最终变量集 (供 exec_eval 展开命令模板)
    let tenv = task_env(env);

    let remain_after_exit = get_bool(
        env,
        SERVICE_REMAIN_AFTER_EXIT,
        DEFAULT_SERVICE_REMAIN_AFTER_EXIT,
    )?;

    let exec_start = parse_exec_lines(raw, SERVICE_EXEC_START, &name, &tenv, r, src)?;
    let exec_stop = parse_exec_lines(raw, SERVICE_EXEC_STOP, &name, &tenv, r, src)?;
    let exec_reload = parse_exec_lines(raw, SERVICE_EXEC_RELOAD, &name, &tenv, r, src)?;

    check_exec_required(
        &name,
        service_type,
        &exec_start,
        &exec_stop,
        remain_after_exit,
    )?;

    let restart = match get(env, SERVICE_RESTART) {
        None => DEFAULT_SERVICE_RESTART,
        Some("no") => RestartPolicy::No,
        Some("always") => RestartPolicy::Always,
        Some("on-failure") => RestartPolicy::OnFailure,
        Some(other) => {
            return Err(ConfError::BadUnit(
                t!("conf.err_unknown_restart", name = name, value = other).to_string(),
            ));
        }
    };

    // 与 systemd 一致: Type=oneshot 不允许 Restart=always
    if service_type == ServiceType::Oneshot && restart == RestartPolicy::Always {
        return Err(ConfError::BadUnit(
            t!("conf.err_oneshot_restart_always", name = name).to_string(),
        ));
    }

    let win = Win {
        create_no_window: get_bool(env, WIN_CREATE_NO_WINDOW, DEFAULT_WIN_CREATE_NO_WINDOW)?,
    };

    let environment = parse_environment_multi(env, raw, &name)?;
    let wanted_by = parse_wanted_by(env, raw, &name, warnings)?;

    Ok(Unit {
        name,
        unit_type,
        description,
        start_limit_interval_sec,
        start_limit_burst,
        log_rate_limit_interval_sec,
        log_rate_limit_burst,
        service: Service {
            service_type,
            exec_start,
            exec_stop,
            exec_reload,
            restart,
            restart_sec: get_u32(env, SERVICE_RESTART_SEC, DEFAULT_SERVICE_RESTART_SEC)?,
            timeout_start_sec: get_u32(
                env,
                SERVICE_TIMEOUT_START_SEC,
                DEFAULT_SERVICE_TIMEOUT_START_SEC,
            )?,
            timeout_stop_sec: get_u32(
                env,
                SERVICE_TIMEOUT_STOP_SEC,
                DEFAULT_SERVICE_TIMEOUT_STOP_SEC,
            )?,
            working_directory: get_nonempty(env, SERVICE_WORKING_DIRECTORY),
            environment,
            remain_after_exit,
        },
        install: Install { wanted_by },
        win,
    })
}

/// 检查 unit 名称, 并根据后缀解析 [`UnitType`].
///
/// 当前版本只允许 `service`. `timer` / `target` 属于计划支持但尚未实现的类型,
/// 给出明确错误.
fn parse_unit_name(name: &str, limit: &SysdLimit, src: &SrcInfo) -> Result<UnitType, ConfError> {
    pm_tc::te::check_name(name, 0).map_err(|e| {
        ConfError::BadUnit(
            t!(
                "conf.err_invalid_unit_name",
                name = name,
                err = pm_err(Box::new(e), src)
            )
            .to_string(),
        )
    })?;

    let name_max = limit.unit_name_byte;
    if name.len() > name_max {
        return Err(ConfError::BadUnit(
            t!("conf.err_unit_name_too_long", name = name, bytes = name_max).to_string(),
        ));
    }

    let suffix = [".service", ".timer", ".target"]
        .into_iter()
        .find(|s| name.ends_with(*s));
    let Some(suffix) = suffix else {
        return Err(ConfError::BadUnit(
            t!("conf.err_unsupported_unit_type", name = name).to_string(),
        ));
    };

    if name.len() == suffix.len() {
        return Err(ConfError::BadUnit(
            t!("conf.err_unit_name_empty", name = name, suffix = suffix).to_string(),
        ));
    }

    match suffix {
        ".service" => Ok(UnitType::Service),
        ".timer" => Err(ConfError::BadUnit(
            t!("conf.err_timer_not_implemented", name = name).to_string(),
        )),
        ".target" => Err(ConfError::BadUnit(
            t!("conf.err_custom_target_unsupported", name = name).to_string(),
        )),
        _ => unreachable!("suffix must come from the supported suffix list"),
    }
}

/// 检查 unit 的受支持 key-value 数据大小.
///
/// 只统计 [`SUPPORTED_KEYS`] 中的 key, 其余 key 不参与统计.
///
/// 单个受支持的键值对: 键最长 [`SysdLimit::unit_key_byte`] 字节,
/// 值最长 [`SysdLimit::unit_value_byte`] 字节.
/// 全部受支持键值总长不得超过 [`SysdLimit::unit_total_byte`] 字节.
fn check_unit_size(env: &BTreeMap<String, String>, limit: &SysdLimit) -> Result<(), ConfError> {
    let mut total = 0usize;
    for (key, value) in env {
        if !is_supported_key(key) {
            continue;
        }
        let key_max = limit.unit_key_byte;
        if key.len() > key_max {
            return Err(ConfError::BadUnit(
                t!(
                    "conf.err_key_too_long",
                    key = key,
                    bytes = key.len(),
                    max = key_max
                )
                .to_string(),
            ));
        }
        let value_max = limit.unit_value_byte;
        if value.len() > value_max {
            return Err(ConfError::BadUnit(
                t!(
                    "conf.err_value_too_long",
                    key = key,
                    bytes = value.len(),
                    max = value_max
                )
                .to_string(),
            ));
        }
        total += key.len() + value.len();
    }
    let total_max = limit.unit_total_byte;
    if total > total_max {
        return Err(ConfError::BadUnit(
            t!("conf.err_total_too_long", bytes = total, max = total_max).to_string(),
        ));
    }
    Ok(())
}

/// 返回 `env` 中以 `Unit.`, `Service.`, `Install.`, `Timer.`, `Win.`
/// 开头且不在 [`SUPPORTED_KEYS`] 中的 key (已按 key 排序).
fn unsupported_keys(env: &BTreeMap<String, String>) -> Vec<String> {
    env.keys()
        .filter(|k| {
            k.starts_with("Unit.")
                || k.starts_with("Service.")
                || k.starts_with("Install.")
                || k.starts_with("Timer.")
                || k.starts_with("Win.")
        })
        .filter(|k| !is_supported_key(k))
        .cloned()
        .collect()
}

/// 把当前 task 的最终变量转换为 pm-tc 变量集 (供 [`exec_eval_2`] 使用)
fn task_env(env: &BTreeMap<String, String>) -> PmtcEnv {
    let mut o = PmtcEnv::new();
    for (k, v) in env {
        o.set(k, v);
    }
    o
}

/// 检查 `ExecStart` 和 `ExecStop` 的必填规则 (见 `doc/user/config.md`)
///
/// 与 systemd 的 `service_verify()` 一致: 多条 `ExecStart` 只允许 `Type=oneshot`.
fn check_exec_required(
    name: &str,
    service_type: ServiceType,
    exec_start: &[Vec<String>],
    exec_stop: &[Vec<String>],
    remain_after_exit: bool,
) -> Result<(), ConfError> {
    if exec_start.is_empty() && exec_stop.is_empty() {
        return Err(ConfError::BadUnit(
            t!("conf.err_exec_empty", name = name).to_string(),
        ));
    }
    if service_type == ServiceType::Simple && exec_start.is_empty() {
        return Err(ConfError::BadUnit(
            t!("conf.err_simple_requires_execstart", name = name).to_string(),
        ));
    }
    // 与 systemd 一致: 多条 ExecStart 只允许 Type=oneshot
    if service_type != ServiceType::Oneshot && exec_start.len() > 1 {
        return Err(ConfError::BadUnit(
            t!("conf.err_multiple_execstart", name = name).to_string(),
        ));
    }
    if exec_start.is_empty() && !remain_after_exit {
        return Err(ConfError::BadUnit(
            t!("conf.err_execstart_remain", name = name).to_string(),
        ));
    }
    Ok(())
}

/// 收集某个 `多行语法` 字段的所有 key (按后缀字符串升序排序).
///
/// 返回 `(key, suffix)` 列表. `suffix` 为空表示基础 key (例如
/// `Service.ExecStart`), 非空表示带后缀的 key (例如 `Service.ExecStart.1`).
fn multi_line_keys<'a>(
    raw: &'a HashMap<String, HasP<String>>,
    prefix: &str,
    name: &str,
) -> Result<Vec<&'a str>, ConfError> {
    let mut out = Vec::new();
    for k in raw.keys() {
        let Some(rest) = k.strip_prefix(prefix) else {
            continue;
        };
        let suffix = if rest.is_empty() {
            ""
        } else if let Some(suffix) = rest.strip_prefix('.') {
            if suffix.is_empty() {
                return Err(ConfError::BadUnit(
                    t!("conf.err_invalid_multiline_key", name = name, key = k).to_string(),
                ));
            }
            suffix
        } else {
            continue;
        };
        out.push((k.as_str(), suffix));
    }
    out.sort_by(|a, b| a.1.cmp(b.1));
    Ok(out.into_iter().map(|(key, _)| key).collect())
}

/// 解析 `多行语法` 命令字段 (ExecStart / ExecStop / ExecReload).
///
/// 每个 key 通过 [`exec_eval_2`] 切分为一条命令.
/// 切分后为空的条目表示清空之前已解析的所有命令 (相当于 systemd 的 `ExecStart=` 空行),
/// 后续命令继续追加.
fn parse_exec_lines(
    raw: &HashMap<String, HasP<String>>,
    prefix: &str,
    name: &str,
    env: &PmtcEnv,
    r: u16,
    src: &SrcInfo,
) -> Result<Vec<Vec<String>>, ConfError> {
    let mut out = Vec::new();
    for key in multi_line_keys(raw, prefix, name)? {
        let h = raw.get(key).expect("key from multi_line_keys must exist");
        let argv =
            exec_eval_2(h.as_ref(), env, r).map_err(|e| ConfError::Pm(pm_err(Box::new(e), src)))?;
        if argv.is_empty() {
            out.clear();
        } else {
            out.push(argv);
        }
    }
    Ok(out)
}

/// 解析 `多行语法` 环境变量字段.
///
/// 每个 key 解析一个 `KEY=VALUE`.
/// 值为空的条目表示清空之前已解析的所有环境变量 (相当于 systemd 的 `Environment=` 空行),
/// 后续条目继续追加.
fn parse_environment_multi(
    env: &BTreeMap<String, String>,
    raw: &HashMap<String, HasP<String>>,
    name: &str,
) -> Result<Vec<(String, String)>, ConfError> {
    let mut out = Vec::new();
    for key in multi_line_keys(raw, SERVICE_ENVIRONMENT, name)? {
        let Some(value) = get(env, key) else {
            continue;
        };
        if value.is_empty() {
            out.clear();
        } else {
            out.extend(parse_environment(value)?);
        }
    }
    Ok(out)
}

/// 解析 `多行语法` `Install.WantedBy` 字段, 并去除重复值.
///
/// 重复值会产生警告 (由调用方输出并写入日志), 保留首次出现的值.
fn parse_wanted_by(
    env: &BTreeMap<String, String>,
    raw: &HashMap<String, HasP<String>>,
    name: &str,
    warnings: &mut Vec<String>,
) -> Result<Vec<String>, ConfError> {
    let mut out = Vec::new();
    for key in multi_line_keys(raw, INSTALL_WANTED_BY, name)? {
        let Some(value) = get_nonempty(env, key) else {
            continue;
        };
        if out.contains(&value) {
            warnings.push(t!("conf.duplicate_wanted_by", name = name, value = value).to_string());
        } else {
            out.push(value);
        }
    }
    Ok(out)
}

/// 读取变量值
fn get<'a>(env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(|s| s.as_str())
}

/// 读取必需的变量值 (非空)
fn get_req(env: &BTreeMap<String, String>, key: &str) -> Result<String, ConfError> {
    match get_nonempty(env, key) {
        Some(v) => Ok(v),
        None => Err(ConfError::BadUnit(
            t!("conf.err_missing_key", key = key).to_string(),
        )),
    }
}

/// 读取非空变量值
fn get_nonempty(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    get(env, key)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 读取非负整数变量值 (带默认值)
fn get_u32(env: &BTreeMap<String, String>, key: &str, default: u32) -> Result<u32, ConfError> {
    match get(env, key) {
        Some(s) => s.parse::<u32>().map_err(|_| {
            ConfError::BadUnit(t!("conf.err_invalid_uint", key = key, value = s).to_string())
        }),
        None => Ok(default),
    }
}

/// `[env]` 时长配置的单位
enum TimeUnit {
    Milliseconds,
    Seconds,
    Minutes,
}

/// 读取 `[env]` 数值, 缺省取默认值, 解析失败报非负整数错误
fn get_env<T: FromStr>(env: &PmtcEnv, key: &str, default: T) -> Result<T, ConfError> {
    let Some(s) = env.get(key) else {
        return Ok(default);
    };
    s.parse().map_err(|_| {
        ConfError::BadEnv(t!("conf.err_invalid_uint", key = key, value = s).to_string())
    })
}

/// 读取 `[env]` 时长配置, 分钟转换采用饱和乘法
fn get_env_duration<T>(
    env: &PmtcEnv,
    key: &str,
    default: Duration,
    unit: TimeUnit,
) -> Result<Duration, ConfError>
where
    T: FromStr + Into<u64>,
{
    let Some(s) = env.get(key) else {
        return Ok(default);
    };
    let v = s
        .parse::<T>()
        .map_err(|_| {
            ConfError::BadEnv(t!("conf.err_invalid_uint", key = key, value = s).to_string())
        })?
        .into();
    Ok(match unit {
        TimeUnit::Milliseconds => Duration::from_millis(v),
        TimeUnit::Seconds => Duration::from_secs(v),
        TimeUnit::Minutes => Duration::from_secs(v.saturating_mul(60)),
    })
}

/// 读取 `SYSD_DB_LOG_NO_INDEX` 布尔值 (仅允许 `0` / `1`, 缺省取默认值)
fn get_db_log_no_index(env: &PmtcEnv) -> Result<bool, ConfError> {
    match env.get(SYSD_DB_LOG_NO_INDEX).as_deref() {
        None => Ok(DEFAULT_SYSD_DB_LOG_NO_INDEX),
        Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(ConfError::BadEnv(
            t!("conf.err_invalid_db_log_no_index", value = other).to_string(),
        )),
    }
}

/// 读取 `SYSD_LOG_FILE_DIR` 非空字符串值, 缺省 / 空字符串返回 `None`
fn get_log_file_dir(env: &PmtcEnv) -> Option<String> {
    env.get(SYSD_LOG_FILE_DIR).filter(|s| !s.is_empty())
}

/// 读取 `SYSD_LOG_FILE_BYTE` (单文件大小上限), 缺省取默认值.
///
/// 上限为 [`LOG_FILE_MAX_BYTE`], 超出报错.
fn get_log_file_byte(env: &PmtcEnv) -> Result<u64, ConfError> {
    let v = get_env(env, SYSD_LOG_FILE_BYTE, DEFAULT_SYSD_LOG_FILE_BYTE)?;
    if v > LOG_FILE_MAX_BYTE {
        return Err(ConfError::BadEnv(
            t!(
                "conf.err_log_file_byte_too_large",
                value = v,
                max = LOG_FILE_MAX_BYTE
            )
            .to_string(),
        ));
    }
    Ok(v)
}

/// 读取 `SYSD_LOG_TOTAL_BYTE` (日志数据总大小上限), 缺省取默认值.
///
/// 最小值为 [`SYSD_LOG_TOTAL_BYTE_MIN`], 小于报错.
fn get_log_total_byte(env: &PmtcEnv) -> Result<u64, ConfError> {
    let v = get_env(env, SYSD_LOG_TOTAL_BYTE, DEFAULT_SYSD_LOG_TOTAL_BYTE)?;
    if v < SYSD_LOG_TOTAL_BYTE_MIN {
        return Err(ConfError::BadEnv(
            t!(
                "conf.err_log_total_byte_too_small",
                value = v,
                min = SYSD_LOG_TOTAL_BYTE_MIN
            )
            .to_string(),
        ));
    }
    Ok(v)
}

/// 读取布尔变量值 (带默认值).
///
/// 支持 systemd 布尔语法:
/// `1`, `yes`, `true`, `on`.
/// `0`, `no`, `false`, `off`.
fn get_bool(env: &BTreeMap<String, String>, key: &str, default: bool) -> Result<bool, ConfError> {
    let s = match get(env, key) {
        Some(s) => s,
        None => return Ok(default),
    };
    match s {
        "yes" | "true" | "1" | "on" => Ok(true),
        "no" | "false" | "0" | "off" => Ok(false),
        _ => Err(ConfError::BadUnit(
            t!("conf.err_invalid_bool", key = key, value = s).to_string(),
        )),
    }
}

/// 解析 `KEY=VALUE` 环境变量 (单个字符串)
fn parse_environment(value: &str) -> Result<Option<(String, String)>, ConfError> {
    if value.is_empty() {
        return Ok(None);
    }
    match value.split_once('=') {
        Some((key, val)) if !key.is_empty() => Ok(Some((key.to_string(), val.to_string()))),
        _ => Err(ConfError::BadUnit(
            t!("conf.err_invalid_environment", value = value).to_string(),
        )),
    }
}

/// 把相对路径解析为相对 `base` 的绝对路径
fn resolve_path(base: &Path, p: &str) -> String {
    let path = Path::new(p);
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    full.to_string_lossy().into_owned()
}

#[cfg(test)]
mod test;
