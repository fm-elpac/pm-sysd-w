//! pm-sysd-ctl 的 pm-sysd-w 专属输出.
//!
//! 这里存放 ctl 的协议响应分发与 `whoami` / `show` / `cat` 等 pm-sysd-w
//! 专属打印逻辑. 模仿 systemctl 的渲染函数在 `sysu::ctl`.

use serde_json;

use crate::{
    conf::Unit,
    jsonl::{SdReq, SdReqUnitOpRO, SdRes, SdResErr, SdResWhoami},
    sysu::ctl::{
        action_ok_message, print_list_units, print_status, print_timers, print_unit_state,
        status_exit_code,
    },
};

/// 打印帮助
pub fn print_help() {
    println!("{}", t!("cli.ctl.help"));
}

pub fn print_response(cmd_name: &str, cmd: &SdReq, resp: SdRes) -> u8 {
    match resp {
        SdRes::Ok(message) => {
            if let Some(m) = message {
                println!("{}", m);
            }
            if let Some(m) = action_ok_message(cmd) {
                println!("{}", m);
            }
            0
        }
        SdRes::Err(err) => {
            eprintln!("{}", err.msg());
            if status_not_found(cmd, &err) { 4 } else { 1 }
        }
        SdRes::ListUnits(page) => {
            print_list_units(&page.list);
            0
        }
        SdRes::Status(status) => {
            print_status(&status);
            status_exit_code(status.active)
        }
        SdRes::Config(config) => {
            print_config(cmd_name, &config);
            0
        }
        SdRes::UnitState(state) => print_unit_state(cmd_name, state),
        SdRes::DefaultTarget(target) => {
            println!("{}", target);
            0
        }
        SdRes::SystemState(sta) => {
            println!("{}", sta);
            sta.exit_code()
        }
        SdRes::Dependencies(page) => {
            for d in &page.list {
                println!("{}", d);
            }
            0
        }
        SdRes::Timers(page) => {
            print_timers(&page.list);
            0
        }
        SdRes::Logs(_) => {
            // ctl 不会请求日志, 协议异常
            eprintln!("{}", t!("cli.ctl.unexpected_logs"));
            1
        }
        SdRes::LogClean(_) => {
            // ctl 不会请求日志清理, 协议异常
            eprintln!("{}", t!("cli.ctl.unexpected_log_clean"));
            1
        }
        SdRes::Whoami(_) => {
            // whoami 在 ctl 中单独处理, 不会走到这里
            eprintln!("{}", t!("cli.ctl.unexpected_whoami"));
            1
        }
    }
}

/// 打印 `whoami` 结果.
///
/// 默认多行 `KEY=VALUE`. `--json` 时输出单行 JSON (使用相同 key).
pub fn print_whoami(resp: &SdRes, json: bool) -> u8 {
    match resp {
        SdRes::Whoami(w) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string(&whoami_json(w)).expect("encode whoami json")
                );
            } else {
                for (k, v) in whoami_pairs(w) {
                    println!("{}={}", k, v);
                }
            }
            0
        }
        SdRes::Err(err) => {
            eprintln!("{}", err.msg());
            1
        }
        _ => {
            eprintln!("{}", t!("cli.ctl.unexpected_whoami"));
            1
        }
    }
}

/// 把 `whoami` 结果转换为 JSON 对象 (key 与文本格式一致, 数字使用 JSON 数字)
fn whoami_json(w: &SdResWhoami) -> serde_json::Value {
    match w {
        SdResWhoami::Service(service) => serde_json::json!({ "Service": service }),
        SdResWhoami::Init(init) => {
            let mut m = serde_json::Map::new();
            m.insert(
                "InstanceType".to_string(),
                serde_json::json!(init.instance_type),
            );
            m.insert(
                "InstanceName".to_string(),
                serde_json::json!(init.instance_name),
            );
            m.insert("Pid".to_string(), serde_json::json!(init.pid));
            if let Some(name) = &init.service_name {
                m.insert("ServiceName".to_string(), serde_json::json!(name));
            }
            serde_json::Value::Object(m)
        }
    }
}

/// 把 `whoami` 结果转换为 `(key, value)` 列表, 供文本输出使用
fn whoami_pairs(w: &SdResWhoami) -> Vec<(String, String)> {
    match w {
        SdResWhoami::Init(init) => {
            let mut pairs = vec![
                ("InstanceType".to_string(), init.instance_type.clone()),
                ("InstanceName".to_string(), init.instance_name.clone()),
                ("Pid".to_string(), init.pid.to_string()),
            ];
            if let Some(name) = &init.service_name {
                pairs.push(("ServiceName".to_string(), name.clone()));
            }
            pairs
        }
        SdResWhoami::Service(service) => vec![("Service".to_string(), service.clone())],
    }
}

/// 判断错误是否为 status 命令的 unit 不存在 (此时返回退出码 4)
fn status_not_found(cmd: &SdReq, err: &SdResErr) -> bool {
    matches!(err, SdResErr::UnitNotFound(_))
        && matches!(
            cmd,
            SdReq::UnitRO(r) if matches!(r.op, SdReqUnitOpRO::Status)
        )
}

/// 打印 unit 配置查询结果
pub fn print_config(cmd_name: &str, c: &Unit) {
    match cmd_name {
        "cat" => print_cat_json(c),
        _ => print_show(c),
    }
}

/// 把 unit 配置转换为 `(key, value)` 列表, 供 `show` / `cat` 共用.
///
/// key 使用配置文件中的完整 key (例如 `Service.ExecStart`), value 使用
/// JSON 值, 保证两个命令输出相同的数据.
fn config_pairs(c: &Unit) -> Vec<(String, serde_json::Value)> {
    let environment = c
        .service
        .environment
        .iter()
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>();

    vec![
        ("Unit".to_string(), serde_json::json!(c.name.as_str())),
        (
            "Unit.Description".to_string(),
            serde_json::json!(c.description.as_str()),
        ),
        (
            "Unit.StartLimitIntervalSec".to_string(),
            serde_json::json!(c.start_limit_interval_sec),
        ),
        (
            "Unit.StartLimitBurst".to_string(),
            serde_json::json!(c.start_limit_burst),
        ),
        (
            "Service.Type".to_string(),
            serde_json::json!(c.service.service_type.as_str()),
        ),
        (
            "Service.RemainAfterExit".to_string(),
            serde_json::json!(c.service.remain_after_exit),
        ),
        (
            "Service.ExecStart".to_string(),
            serde_json::json!(&c.service.exec_start),
        ),
        (
            "Service.ExecStop".to_string(),
            serde_json::json!(&c.service.exec_stop),
        ),
        (
            "Service.ExecReload".to_string(),
            serde_json::json!(&c.service.exec_reload),
        ),
        (
            "Service.Restart".to_string(),
            serde_json::json!(c.service.restart.as_str()),
        ),
        (
            "Service.RestartSec".to_string(),
            serde_json::json!(c.service.restart_sec),
        ),
        (
            "Service.TimeoutStartSec".to_string(),
            serde_json::json!(c.service.timeout_start_sec),
        ),
        (
            "Service.TimeoutStopSec".to_string(),
            serde_json::json!(c.service.timeout_stop_sec),
        ),
        (
            "Service.WorkingDirectory".to_string(),
            serde_json::json!(c.service.working_directory.clone().unwrap_or_default()),
        ),
        (
            "Service.Environment".to_string(),
            serde_json::json!(environment),
        ),
        (
            "Install.WantedBy".to_string(),
            serde_json::json!(&c.install.wanted_by),
        ),
        (
            "Win.CreateNoWindow".to_string(),
            serde_json::json!(c.win.create_no_window),
        ),
    ]
}

/// 打印 `show` 结果 (`key=value` 格式, key 与配置文件一致)
pub fn print_show(c: &Unit) {
    for (key, value) in config_pairs(c) {
        println!("{}={}", key, show_value(&value));
    }
}

/// 把 JSON 值转换为 `show` 的单行文本值.
///
/// 字符串原样输出, 数字输出十进制, 布尔使用 systemd 风格 `yes` / `no`,
/// 数组/对象输出紧凑 JSON.
fn show_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => {
            if *b {
                "yes".to_string()
            } else {
                "no".to_string()
            }
        }
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            serde_json::to_string(v).unwrap_or_default()
        }
        serde_json::Value::Null => String::new(),
    }
}

/// 打印 `cat` 结果 (pretty JSON, 不模仿 systemd unit 文件格式)
pub fn print_cat_json(c: &Unit) {
    let m: serde_json::Map<String, serde_json::Value> = config_pairs(c).into_iter().collect();
    println!("{}", serde_json::to_string_pretty(&m).unwrap_or_default());
}
