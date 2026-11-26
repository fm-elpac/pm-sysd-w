//! proc 模块测试 (进程管理).

use tokio::io::AsyncReadExt;

use crate::pa::PaError;

use super::{NativeProc, SpawnOptions};

#[test]
fn spawn_empty_argv_errors() {
    let r = NativeProc::spawn(&[], None, &[], SpawnOptions::default());
    assert!(matches!(r, Err(PaError::Process(_))));
}

/// 平台相关: 输出固定 stdout / stderr 的简单命令.
fn echo_cmd() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        vec![
            "sh".to_string(),
            "-c".to_string(),
            "printf out; printf err >&2".to_string(),
        ]
    }
    #[cfg(windows)]
    {
        vec![
            "cmd".to_string(),
            "/C".to_string(),
            "(echo out) & (echo err 1>&2)".to_string(),
        ]
    }
}

/// 平台相关: 长时间运行的命令.
fn sleep_cmd() -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        vec!["sh".to_string(), "-c".to_string(), "sleep 30".to_string()]
    }
    #[cfg(windows)]
    {
        vec![
            "cmd".to_string(),
            "/C".to_string(),
            "ping 127.0.0.1 -n 30".to_string(),
        ]
    }
}

#[tokio::test]
async fn spawn_wait_stdout_stderr_id() {
    let mut p = NativeProc::spawn(&echo_cmd(), None, &[], SpawnOptions::default()).unwrap();
    assert!(p.id().is_some());

    let mut stdout = p.take_stdout().unwrap();
    let mut stderr = p.take_stderr().unwrap();

    let mut out = Vec::new();
    stdout.read_to_end(&mut out).await.unwrap();
    let mut err = Vec::new();
    stderr.read_to_end(&mut err).await.unwrap();

    let status = p.wait().await.unwrap();
    assert!(status.success());

    let out = String::from_utf8(out).unwrap();
    let err = String::from_utf8(err).unwrap();
    assert!(out.contains("out"), "stdout: {:?}", out);
    assert!(err.contains("err"), "stderr: {:?}", err);
}

#[tokio::test]
async fn spawn_env() {
    #[cfg(target_os = "linux")]
    let argv = vec![
        "sh".to_string(),
        "-c".to_string(),
        "printf \"$PA_TEST_V\"".to_string(),
    ];
    #[cfg(windows)]
    let argv = vec![
        "cmd".to_string(),
        "/C".to_string(),
        "echo %PA_TEST_V%".to_string(),
    ];

    let mut p = NativeProc::spawn(
        &argv,
        None,
        &[("PA_TEST_V".to_string(), "v".to_string())],
        SpawnOptions::default(),
    )
    .unwrap();

    let mut stdout = p.take_stdout().unwrap();
    let mut out = Vec::new();
    stdout.read_to_end(&mut out).await.unwrap();
    let status = p.wait().await.unwrap();
    assert!(status.success());
    assert!(String::from_utf8(out).unwrap().contains("v"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn spawn_cwd() {
    let dir = crate::test::TempDir::new("pa_proc_cwd");
    let mut p = NativeProc::spawn(
        &["sh".to_string(), "-c".to_string(), "pwd".to_string()],
        Some(dir.path()),
        &[],
        SpawnOptions::default(),
    )
    .unwrap();

    let mut stdout = p.take_stdout().unwrap();
    let mut out = Vec::new();
    stdout.read_to_end(&mut out).await.unwrap();
    let status = p.wait().await.unwrap();
    assert!(status.success());

    let got = String::from_utf8(out).unwrap();
    assert_eq!(got.trim(), dir.path().to_str().unwrap());
}

#[tokio::test]
async fn spawn_kill_wait() {
    let mut p = NativeProc::spawn(&sleep_cmd(), None, &[], SpawnOptions::default()).unwrap();
    assert!(p.id().is_some());
    p.kill().await.unwrap();
    let status = p.wait().await.unwrap();
    assert!(!status.success());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn term_sigterm_wait() {
    let argv = vec!["sleep".to_string(), "30".to_string()];
    let mut p = NativeProc::spawn(&argv, None, &[], SpawnOptions::default()).unwrap();
    p.term().unwrap();
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), p.wait())
        .await
        .expect("process did not exit after SIGTERM")
        .unwrap();
    assert!(!status.success());
}

#[tokio::test]
async fn try_wait_none_then_some() {
    let mut p = NativeProc::spawn(&sleep_cmd(), None, &[], SpawnOptions::default()).unwrap();
    assert!(p.try_wait().unwrap().is_none());
    p.kill().await.unwrap();
    p.wait().await.unwrap();
    assert!(p.try_wait().unwrap().is_some());
}
