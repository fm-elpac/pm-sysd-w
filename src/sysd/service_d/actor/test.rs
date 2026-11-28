//! ServiceD actor 集成测试 (service 集合, job 队列 与 reset-failed).

use crate::{
    jsonl::{SdReq, SdReqUnitOp, SdRes},
    sysd::test_util::*,
    sysu::{ServiceSta, UnitSubSta},
};

#[tokio::test]
async fn reset_failed() {
    let text = unit_conf(&fail_cmd(), "");
    let (sysd, _logd, _dir) = make_sysd(&text);

    svc_start(&sysd, "t.service").await.unwrap();
    pump_until(&sysd, |s| {
        Box::pin(async move { is_failed(s, "t.service").await })
    })
    .await;
    assert!(is_failed(&sysd, "t.service").await);
    svc_reset_failed(&sysd, Some("t.service")).await.unwrap();
    assert!(!is_failed(&sysd, "t.service").await);

    svc_start(&sysd, "t.service").await.unwrap();
    pump_until(&sysd, |s| {
        Box::pin(async move { is_failed(s, "t.service").await })
    })
    .await;
    assert!(is_failed(&sysd, "t.service").await);
    svc_reset_failed(&sysd, None).await.unwrap();
    assert!(!is_failed(&sysd, "t.service").await);
}

#[tokio::test]
async fn reset_failed_never_run_silent_success() {
    let (sysd, _logd, _dir) = make_sysd(&unit_conf(&run_cmd(), ""));
    svc_reset_failed(&sysd, Some("t.service")).await.unwrap();
    assert!(!is_failed(&sysd, "t.service").await);
}

#[tokio::test]
async fn reset_failed_unknown_unit() {
    let (sysd, _logd, _dir) = make_sysd(&unit_conf(&run_cmd(), ""));
    assert!(svc_reset_failed(&sysd, Some("nope.service")).await.is_err());
}

#[tokio::test]
async fn stop_cancels_auto_restart() {
    let text = unit_conf(
        &fail_cmd(),
        r#""env:Service.Restart" = "always"
"env:Service.RestartSec" = "0"
"env:Unit.StartLimitIntervalSec" = "0"
"#,
    );
    let (sysd, _logd, _dir) = make_sysd(&text);

    svc_start(&sysd, "t.service").await.unwrap();
    pump_until(&sysd, |s| {
        Box::pin(async move {
            let st = status(s, "t.service").await.unwrap();
            service_status(&st).restart_count >= 1
        })
    })
    .await;

    // stop 取消等待中的自动重启: 之后不再被拉起
    svc_stop(&sysd, "t.service").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!is_active(&sysd, "t.service").await);
    assert!(!is_failed(&sysd, "t.service").await);
}

/// 构造一个 ExecStop 会短暂阻塞的 service 配置, 用于制造 restart 进行中的窗口
fn slow_restart_conf() -> String {
    unit_conf(
        &run_cmd(),
        &format!(
            r#""env:Service.ExecStop" = "{}"
"env:Service.TimeoutStopSec" = "10""#,
            toml_str(&slow_ok_cmd())
        ),
    )
}

/// 等待 restart 进入 ExecStop 阶段
async fn wait_restart_stopping(sysd: &crate::sysd::UnitD) {
    pump_until(sysd, |s| {
        Box::pin(async move {
            let st = status(s, "t.service").await.unwrap();
            st.sub == UnitSubSta::Service(ServiceSta::Stop)
        })
    })
    .await;
}

#[tokio::test]
async fn duplicate_restart_keeps_first_restart_running() {
    let (sysd, _logd, _dir) = make_sysd(&slow_restart_conf());
    svc_start(&sysd, "t.service").await.unwrap();

    let first_sysd = sysd.clone();
    let first = tokio::spawn(async move { svc_restart(&first_sysd, "t.service").await });
    wait_restart_stopping(&sysd).await;

    // 重复 restart 立即失败, 但不能取消第一个 restart 的回执与后续启动
    assert!(svc_restart(&sysd, "t.service").await.is_err());
    first.await.unwrap().unwrap();
    assert!(is_active(&sysd, "t.service").await);
}

#[tokio::test]
async fn start_does_not_cancel_restart_reply() {
    let (sysd, _logd, _dir) = make_sysd(&slow_restart_conf());
    svc_start(&sysd, "t.service").await.unwrap();

    let restart_sysd = sysd.clone();
    let restart = tokio::spawn(async move { svc_restart(&restart_sysd, "t.service").await });
    wait_restart_stopping(&sysd).await;

    // start 低于 restart 优先级, 会被 ServiceS 拒绝, 但不能取消 restart 调用方
    assert!(svc_start(&sysd, "t.service").await.is_err());
    restart.await.unwrap().unwrap();
    assert!(is_active(&sysd, "t.service").await);
}

#[tokio::test]
async fn handle_start_uses_job_queue() {
    let text = unit_conf(&run_cmd_long(), "");
    let (sysd, _logd, _dir) = make_sysd(&text);

    match handle(&sysd, &SdReq::Unit(unit("t.service", SdReqUnitOp::Start))).await {
        SdRes::Ok(_) => {}
        other => panic!("unexpected response: {:?}", other),
    }
    assert!(is_active(&sysd, "t.service").await);
}

#[tokio::test]
async fn reload_does_not_cancel_pending_auto_restart() {
    let text = unit_conf(
        &fail_cmd(),
        r#""env:Service.Restart" = "on-failure"
"env:Service.RestartSec" = "3"
"env:Unit.StartLimitIntervalSec" = "0"
"#,
    );
    let (sysd, _logd, _dir) = make_sysd(&text);

    svc_start(&sysd, "t.service").await.unwrap();
    pump_until(&sysd, |s| {
        Box::pin(async move {
            let st = status(s, "t.service").await.unwrap();
            service_status(&st).restart_count >= 1
        })
    })
    .await;

    // 未运行的 reload 会失败, 但不能取消等待中的自动重启
    assert!(svc_reload(&sysd, "t.service").await.is_err());
    pump_until(&sysd, |s| {
        Box::pin(async move {
            let st = status(s, "t.service").await.unwrap();
            service_status(&st).restart_count >= 2
        })
    })
    .await;
}
