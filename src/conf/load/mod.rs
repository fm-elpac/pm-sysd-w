//! 配置文件加载与解析.
//!
//! 调用 pm-tc 的 `task::plan("sysd")`, 从 `PlanDebug` 中取出所有 unit 配置,
//! 并解析为 [`Conf`].

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    fs,
    io::Read,
    path::{Path, PathBuf},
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
        Conf, Install, RestartPolicy, SYSD_LOG_CLEAN_M_DEFAULT, SYSD_LOG_CLEAN_SIZE_S_DEFAULT,
        SYSD_LOG_FILE_BYTE_DEFAULT, SYSD_LOG_RATE_LIMIT_BURST_N_DEFAULT,
        SYSD_LOG_RATE_LIMIT_INTERVAL_S_DEFAULT, SYSD_LOG_RETENTION_M_DEFAULT,
        SYSD_LOG_TOTAL_BYTE_DEFAULT, SYSD_LOG_TOTAL_BYTE_MIN, Service, ServiceType, Unit, UnitType,
        Win,
    },
    error::ConfError,
    limit::SysdLimit,
};

/// 已支持的 key.
///
/// 其余以 `Unit.`, `Service.`, `Install.`, `Timer.`, `Win.`
/// 开头的 key 视为不支持.
pub const SUPPORTED_KEYS: &[&str] = &[
    "Unit.Description",
    "Unit.StartLimitIntervalSec",
    "Unit.StartLimitBurst",
    "Service.Type",
    "Service.RemainAfterExit",
    "Service.ExecStart",
    "Service.ExecStop",
    "Service.ExecReload",
    "Service.Restart",
    "Service.RestartSec",
    "Service.TimeoutStartSec",
    "Service.TimeoutStopSec",
    "Service.WorkingDirectory",
    "Service.Environment",
    "Service.LogRateLimitIntervalSec",
    "Service.LogRateLimitBurst",
    "Install.WantedBy",
    "Win.CreateNoWindow",
];

/// 支持 `多行语法` 的字段前缀
pub const MULTI_LINE_PREFIXES: &[&str] = &[
    "Service.ExecStart",
    "Service.ExecStop",
    "Service.ExecReload",
    "Service.Environment",
    "Install.WantedBy",
];

/// 判断一个 key 是否受支持 (含 `多行语法` 变体).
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
                format!("{}", t!("conf.config_size_exceeded", bytes = self.limit)),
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
            t!("conf.file_read_unsupported").to_string(),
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
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));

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
        .get("SYSD_DB")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "pm_sysd_w_v1.db".to_string());
    let db_path = resolve_path(&conf_dir, &db_rel);

    // 日志数据库路径 (`[env] SYSD_DB_LOG`)
    let db_log_rel = pd
        .env0
        .get("SYSD_DB_LOG")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "pm_sysd_w_v1.log.db".to_string());
    let db_log_path = resolve_path(&conf_dir, &db_log_rel);

    // 主数据库与日志数据库不能指定同一个文件
    if db_path == db_log_path {
        return Err(ConfError::BadEnv(
            t!("conf.db_same_file", path = db_path).to_string(),
        ));
    }

    // 日志表是否不创建索引 (`[env] SYSD_DB_LOG_NO_INDEX`)
    let db_log_no_index = get_db_log_no_index(&pd.env0)?;

    // 日志文件目录 (`[env] SYSD_LOG_FILE_DIR`), 设置后禁用日志数据库
    let log_file_dir = get_log_file_dir(&pd.env0).map(|p| resolve_path(&conf_dir, &p));

    // 单个日志文件最大大小 (`[env] SYSD_LOG_FILE_BYTE`)
    let log_file_byte = get_log_file_byte(&pd.env0)?;

    // 存储的日志数据总大小 (`[env] SYSD_LOG_TOTAL_BYTE`)
    let log_total_byte = get_log_total_byte(&pd.env0)?;

    // 日志自动清理间隔 (`[env] SYSD_LOG_CLEAN_M`)
    let log_clean_interval = get_log_clean_interval(&pd.env0)?;

    // 日志数据大小检查间隔 (`[env] SYSD_LOG_CLEAN_SIZE_S`)
    let log_clean_size_interval = get_log_clean_size_interval(&pd.env0)?;

    // 日志保留时长 (`[env] SYSD_LOG_RETENTION_M`)
    let log_retention = get_log_retention(&pd.env0)?;

    // 日志限流时间窗口 (`[env] SYSD_LOG_RATE_LIMIT_INTERVAL_S`)
    let log_rate_limit_interval_sec = get_log_rate_limit_interval_sec(&pd.env0)?;

    // 日志限流次数 (`[env] SYSD_LOG_RATE_LIMIT_BURST_N`)
    let log_rate_limit_burst = get_log_rate_limit_burst(&pd.env0)?;

    // 解析每个 unit (命令字段使用 pm-tc exec_eval 切分)
    let mut units = Vec::new();
    let mut warnings = Vec::new();
    for (t, ht) in pd.task.iter().zip(sysd_tasks.iter()) {
        units.push(parse_unit(
            &t.env,
            &ht.as_ref().env,
            c.eval_rec,
            &mut warnings,
            limit,
            &src,
            log_rate_limit_interval_sec,
            log_rate_limit_burst,
        )?);
    }

    // 检测重复 unit 名称 (名称重复视为配置错误)
    let mut seen = HashSet::new();
    for u in &units {
        if !seen.insert(u.name.as_str()) {
            return Err(ConfError::BadUnit(
                t!("conf.duplicate_unit", name = u.name).to_string(),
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
        warnings,
    })
}

/// 从 pm-tc 任务的最终变量解析出一个 [`Unit`].
///
/// 变量名即 `env:XXX` 去掉前缀后的名称 (例如 `Unit`, `Service.ExecStart`).
///
/// `raw` 为配置文件中此 task 的原始 `env:XXX` 模板, 用于命令字段的
/// [`exec_eval_2`] 解析; `r` 为 pm-tc 的递归深度上限.
///
/// `default_log_rate_limit_interval_sec` / `default_log_rate_limit_burst`
/// 为 `[env]` 中的日志限流默认值.
fn parse_unit(
    env: &BTreeMap<String, String>,
    raw: &HashMap<String, HasP<String>>,
    r: u16,
    warnings: &mut Vec<String>,
    limit: &SysdLimit,
    src: &SrcInfo,
    default_log_rate_limit_interval_sec: u32,
    default_log_rate_limit_burst: u32,
) -> Result<Unit, ConfError> {
    let name = get_req(env, "Unit")?;
    check_unit_name(&name, limit, src)?;
    let unit_type = parse_unit_type(&name)?;
    check_unit_size(env, limit)?;

    // 对 `Unit.` / `Service.` / `Install.` / `Timer.` / `Win.`
    // 开头且不支持的 key 产生警告 (由调用方输出并写入日志), 其余 key 静默忽略.
    for key in unsupported_keys(env) {
        warnings.push(t!("conf.unsupported_key", name = name, key = key).to_string());
    }

    let description = get(env, "Unit.Description").unwrap_or("").to_string();
    // 默认值代码中写死, 用户在配置中指定时读取并解析
    let start_limit_interval_sec = get_u32(env, "Unit.StartLimitIntervalSec", 10)?;
    let start_limit_burst = get_u32(env, "Unit.StartLimitBurst", 5)?;
    // 未指定时沿用 `[env]` 中的全局默认值
    let log_rate_limit_interval_sec = get_u32(
        env,
        "Service.LogRateLimitIntervalSec",
        default_log_rate_limit_interval_sec,
    )?;
    let log_rate_limit_burst = get_u32(
        env,
        "Service.LogRateLimitBurst",
        default_log_rate_limit_burst,
    )?;

    let service_type = match get(env, "Service.Type").unwrap_or("simple") {
        "simple" => ServiceType::Simple,
        "oneshot" => ServiceType::Oneshot,
        other => {
            return Err(ConfError::BadUnit(
                t!("conf.unknown_service_type", name = name, value = other).to_string(),
            ));
        }
    };

    // 当前 task 的最终变量集 (供 exec_eval 展开命令模板)
    let tenv = task_env(env);

    let remain_after_exit = get_bool(env, "Service.RemainAfterExit", false)?;

    let exec_start = parse_exec_lines(raw, "Service.ExecStart", &name, &tenv, r, src)?;
    let exec_stop = parse_exec_lines(raw, "Service.ExecStop", &name, &tenv, r, src)?;
    let exec_reload = parse_exec_lines(raw, "Service.ExecReload", &name, &tenv, r, src)?;

    check_exec_required(
        &name,
        service_type,
        &exec_start,
        &exec_stop,
        remain_after_exit,
    )?;

    let restart = match get(env, "Service.Restart").unwrap_or("no") {
        "no" => RestartPolicy::No,
        "always" => RestartPolicy::Always,
        "on-failure" => RestartPolicy::OnFailure,
        other => {
            return Err(ConfError::BadUnit(
                t!("conf.unknown_restart", name = name, value = other).to_string(),
            ));
        }
    };

    // 与 systemd 一致: Type=oneshot 不允许 Restart=always
    if service_type == ServiceType::Oneshot && restart == RestartPolicy::Always {
        return Err(ConfError::BadUnit(
            t!("conf.oneshot_restart_always", name = name).to_string(),
        ));
    }

    let win = Win {
        create_no_window: get_bool(env, "Win.CreateNoWindow", false)?,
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
            restart_sec: get_u32(env, "Service.RestartSec", 1)?,
            timeout_start_sec: get_u32(env, "Service.TimeoutStartSec", 90)?,
            timeout_stop_sec: get_u32(env, "Service.TimeoutStopSec", 90)?,
            working_directory: get_nonempty(env, "Service.WorkingDirectory"),
            environment,
            remain_after_exit,
        },
        install: Install { wanted_by },
        win,
    })
}

/// 检查 unit 名称是否符合规则.
///
/// - 通过 pm-tc 的变量名检查 (`pm_tc::te::check_name`).
/// - 最大长度 [`SysdLimit::unit_name_byte`] 字节 (utf-8).
/// - 必须以受支持的后缀 (`.service`, `.timer`, `.target`) 结尾.
/// - 后缀前面不能为空.
fn check_unit_name(name: &str, limit: &SysdLimit, src: &SrcInfo) -> Result<(), ConfError> {
    pm_tc::te::check_name(name, 0).map_err(|e| {
        ConfError::BadUnit(
            t!(
                "conf.invalid_unit_name",
                name = name,
                err = pm_err(Box::new(e), src)
            )
            .to_string(),
        )
    })?;

    let name_max = limit.unit_name_byte;
    if name.len() > name_max {
        return Err(ConfError::BadUnit(
            t!("conf.unit_name_too_long", name = name, bytes = name_max).to_string(),
        ));
    }

    let suffix = [".service", ".timer", ".target"]
        .into_iter()
        .find(|s| name.ends_with(*s));
    let Some(suffix) = suffix else {
        return Err(ConfError::BadUnit(
            t!("conf.unsupported_unit_type", name = name).to_string(),
        ));
    };

    if name.len() == suffix.len() {
        return Err(ConfError::BadUnit(
            t!("conf.unit_name_empty", name = name, suffix = suffix).to_string(),
        ));
    }

    Ok(())
}

/// 根据 unit 名称后缀解析 [`UnitType`].
///
/// 当前版本只允许 `service`.
/// `timer` / `target` 属于计划支持但尚未实现的类型, 给出明确错误.
fn parse_unit_type(name: &str) -> Result<UnitType, ConfError> {
    if name.ends_with(".service") {
        Ok(UnitType::Service)
    } else if name.ends_with(".timer") {
        Err(ConfError::BadUnit(
            t!("conf.timer_not_implemented", name = name).to_string(),
        ))
    } else if name.ends_with(".target") {
        Err(ConfError::BadUnit(
            t!("conf.custom_target_unsupported", name = name).to_string(),
        ))
    } else {
        Err(ConfError::BadUnit(
            t!("conf.unsupported_unit_type", name = name).to_string(),
        ))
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
    for key in env.keys() {
        if !is_supported_key(key) {
            continue;
        }
        let value = env.get(key).expect("key from env must be present");
        let key_max = limit.unit_key_byte;
        if key.len() > key_max {
            return Err(ConfError::BadUnit(
                t!(
                    "conf.key_too_long",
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
                    "conf.value_too_long",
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
            t!("conf.total_too_long", bytes = total, max = total_max).to_string(),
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
            t!("conf.exec_empty", name = name).to_string(),
        ));
    }
    if service_type == ServiceType::Simple && exec_start.is_empty() {
        return Err(ConfError::BadUnit(
            t!("conf.simple_requires_execstart", name = name).to_string(),
        ));
    }
    // 与 systemd 一致: 多条 ExecStart 只允许 Type=oneshot
    if service_type != ServiceType::Oneshot && exec_start.len() > 1 {
        return Err(ConfError::BadUnit(
            t!("conf.multiple_execstart", name = name).to_string(),
        ));
    }
    if exec_start.is_empty() && !remain_after_exit {
        return Err(ConfError::BadUnit(
            t!("conf.execstart_remain", name = name).to_string(),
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
) -> Result<Vec<(&'a str, &'a str)>, ConfError> {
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
                    t!("conf.invalid_multiline_key", name = name, key = k).to_string(),
                ));
            }
            suffix
        } else {
            continue;
        };
        out.push((k.as_str(), suffix));
    }
    out.sort_by(|a, b| a.1.cmp(b.1));
    Ok(out)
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
    for (key, _) in multi_line_keys(raw, prefix, name)? {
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
    for (key, _) in multi_line_keys(raw, "Service.Environment", name)? {
        let Some(value) = get(env, key) else {
            continue;
        };
        if value.is_empty() {
            out.clear();
        } else {
            out.extend(parse_environment(Some(value))?);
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
    for (key, _) in multi_line_keys(raw, "Install.WantedBy", name)? {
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
            t!("conf.missing_key", key = key).to_string(),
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
            ConfError::BadUnit(t!("conf.invalid_u32", key = key, value = s).to_string())
        }),
        None => Ok(default),
    }
}

/// 读取 `SYSD_DB_LOG_NO_INDEX` 布尔值 (仅允许 `0` / `1`, 缺省 `0`)
fn get_db_log_no_index(env: &PmtcEnv) -> Result<bool, ConfError> {
    match env.get("SYSD_DB_LOG_NO_INDEX").as_deref() {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(ConfError::BadEnv(
            t!("conf.invalid_db_log_no_index", value = other).to_string(),
        )),
    }
}

/// 读取 `SYSD_LOG_FILE_DIR` 非空字符串值, 缺省 / 空字符串返回 `None`
fn get_log_file_dir(env: &PmtcEnv) -> Option<String> {
    env.get("SYSD_LOG_FILE_DIR").filter(|s| !s.is_empty())
}

/// 读取 `SYSD_LOG_FILE_BYTE` (单文件大小上限), 缺省取默认值.
///
/// 上限为 [`LOG_FILE_MAX_BYTE`], 超出报错.
fn get_log_file_byte(env: &PmtcEnv) -> Result<u64, ConfError> {
    let Some(s) = env.get("SYSD_LOG_FILE_BYTE") else {
        return Ok(SYSD_LOG_FILE_BYTE_DEFAULT);
    };
    let v = s
        .parse::<u64>()
        .map_err(|_| ConfError::BadEnv(t!("conf.invalid_log_file_byte", value = s).to_string()))?;
    if v > LOG_FILE_MAX_BYTE {
        return Err(ConfError::BadEnv(
            t!(
                "conf.log_file_byte_too_large",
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
    let Some(s) = env.get("SYSD_LOG_TOTAL_BYTE") else {
        return Ok(SYSD_LOG_TOTAL_BYTE_DEFAULT);
    };
    let v = s
        .parse::<u64>()
        .map_err(|_| ConfError::BadEnv(t!("conf.invalid_log_total_byte", value = s).to_string()))?;
    if v < SYSD_LOG_TOTAL_BYTE_MIN {
        return Err(ConfError::BadEnv(
            t!(
                "conf.log_total_byte_too_small",
                value = v,
                min = SYSD_LOG_TOTAL_BYTE_MIN
            )
            .to_string(),
        ));
    }
    Ok(v)
}

/// 读取 `SYSD_LOG_CLEAN_M` (日志自动清理间隔, 分钟), 缺省取默认值.
fn get_log_clean_interval(env: &PmtcEnv) -> Result<Duration, ConfError> {
    let Some(s) = env.get("SYSD_LOG_CLEAN_M") else {
        return Ok(SYSD_LOG_CLEAN_M_DEFAULT);
    };
    let v = s.parse::<u64>().map_err(|_| {
        ConfError::BadEnv(t!("conf.invalid_log_clean_interval", value = s).to_string())
    })?;
    Ok(Duration::from_secs(v.saturating_mul(60)))
}

/// 读取 `SYSD_LOG_CLEAN_SIZE_S` (日志数据大小检查间隔, 秒), 缺省取默认值.
fn get_log_clean_size_interval(env: &PmtcEnv) -> Result<Duration, ConfError> {
    let Some(s) = env.get("SYSD_LOG_CLEAN_SIZE_S") else {
        return Ok(SYSD_LOG_CLEAN_SIZE_S_DEFAULT);
    };
    let v = s
        .parse::<u64>()
        .map_err(|_| ConfError::BadEnv(t!("conf.invalid_log_clean_size", value = s).to_string()))?;
    Ok(Duration::from_secs(v))
}

/// 读取 `SYSD_LOG_RETENTION_M` (日志保留时长, 分钟), 缺省取默认值.
fn get_log_retention(env: &PmtcEnv) -> Result<Duration, ConfError> {
    let Some(s) = env.get("SYSD_LOG_RETENTION_M") else {
        return Ok(SYSD_LOG_RETENTION_M_DEFAULT);
    };
    let v = s
        .parse::<u64>()
        .map_err(|_| ConfError::BadEnv(t!("conf.invalid_log_retention", value = s).to_string()))?;
    Ok(Duration::from_secs(v.saturating_mul(60)))
}

/// 读取 `SYSD_LOG_RATE_LIMIT_INTERVAL_S` (日志限流时间窗口, 秒), 缺省取默认值.
fn get_log_rate_limit_interval_sec(env: &PmtcEnv) -> Result<u32, ConfError> {
    let Some(s) = env.get("SYSD_LOG_RATE_LIMIT_INTERVAL_S") else {
        return Ok(SYSD_LOG_RATE_LIMIT_INTERVAL_S_DEFAULT);
    };
    s.parse::<u32>().map_err(|_| {
        ConfError::BadEnv(t!("conf.invalid_log_rate_limit_interval", value = s).to_string())
    })
}

/// 读取 `SYSD_LOG_RATE_LIMIT_BURST_N` (日志限流次数), 缺省取默认值.
fn get_log_rate_limit_burst(env: &PmtcEnv) -> Result<u32, ConfError> {
    let Some(s) = env.get("SYSD_LOG_RATE_LIMIT_BURST_N") else {
        return Ok(SYSD_LOG_RATE_LIMIT_BURST_N_DEFAULT);
    };
    s.parse::<u32>().map_err(|_| {
        ConfError::BadEnv(t!("conf.invalid_log_rate_limit_burst", value = s).to_string())
    })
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
            t!("conf.invalid_bool", key = key, value = s).to_string(),
        )),
    }
}

/// 解析 `KEY=VALUE` 环境变量 (单个字符串)
fn parse_environment(value: Option<&str>) -> Result<Vec<(String, String)>, ConfError> {
    let Some(v) = value else {
        return Ok(Vec::new());
    };
    if v.is_empty() {
        return Ok(Vec::new());
    }
    match v.split_once('=') {
        Some((k, val)) if !k.is_empty() => Ok(vec![(k.to_string(), val.to_string())]),
        _ => Err(ConfError::BadUnit(
            t!("conf.invalid_environment", value = v).to_string(),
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
