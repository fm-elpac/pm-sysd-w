//! 主数据库读写线程: [`DbRw`] 与 [`DbClient`].

#[cfg(test)]
mod test;

use std::{
    sync::mpsc::{self, SyncSender},
    thread,
};

use tokio::sync::oneshot;

use crate::conf::limit::SysdLimit;

use super::{DbError, init::Db};

/// 单个 unit 的持久状态 (unit 表中的一行)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitState {
    /// unit 名称
    pub name: String,
    /// 是否 enable
    pub enabled: bool,
    /// 是否 mask
    pub masked: bool,
}

/// 主数据库读写线程所需的操作
pub(super) struct DbRw {
    db: Db,
}

impl DbRw {
    /// 新建 `DbRw` (内部持有主数据库连接)
    pub(super) fn new(db: Db) -> Self {
        Self { db }
    }

    /// 读取 unit 表全部数据 (单次查询)
    fn unit_list_all(&mut self) -> Result<Vec<UnitState>, DbError> {
        self.db.with_tx(|tx| {
            let mut stmt = tx
                .prepare("SELECT name, enabled, masked FROM unit ORDER BY name")
                .map_err(|e| {
                    DbError::Sqlite(t!("db.err_op", op = "unit_list_all", err = e).to_string())
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(UnitState {
                        name: row.get(0)?,
                        enabled: row.get::<_, i64>(1)? != 0,
                        masked: row.get::<_, i64>(2)? != 0,
                    })
                })
                .map_err(|e| {
                    DbError::Sqlite(t!("db.err_op", op = "unit_list_all", err = e).to_string())
                })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| {
                    DbError::Sqlite(t!("db.err_op", op = "unit_list_all", err = e).to_string())
                })?);
            }
            Ok(out)
        })
    }

    /// 写入一个 unit 的完整状态.
    ///
    /// 全部状态为默认值 (enabled=false 且 masked=false) 时删除此行,
    /// 避免 unit 表无限膨胀.
    fn unit_write(&mut self, state: &UnitState) -> Result<(), DbError> {
        self.db.with_tx(|tx| {
            if !state.enabled && !state.masked {
                tx.execute("DELETE FROM unit WHERE name = ?1", rusqlite::params![state.name])
                    .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "unit_write", err = e).to_string()))?;
            } else {
                tx.execute(
                    "INSERT INTO unit (name, enabled, masked) VALUES (?1, ?2, ?3)
                     ON CONFLICT(name) DO UPDATE SET enabled = excluded.enabled, masked = excluded.masked",
                    rusqlite::params![state.name, state.enabled as i32, state.masked as i32],
                )
                .map_err(|e| DbError::Sqlite(t!("db.err_op", op = "unit_write", err = e).to_string()))?;
            }
            Ok(())
        })
    }

    /// 对数据库执行 vacuum (sqlite `VACUUM`)
    fn vacuum(&mut self) -> Result<(), DbError> {
        self.db.vacuum()
    }
}

/// 发给主数据库读写线程的请求
pub(super) enum DbRequest {
    /// 读取 unit 表全部数据
    UnitListAll {
        resp: oneshot::Sender<Result<Vec<UnitState>, DbError>>,
    },
    /// 写入一个 unit 的完整状态
    UnitWrite {
        state: UnitState,
        resp: oneshot::Sender<Result<(), DbError>>,
    },
    /// 对数据库执行 vacuum
    Vacuum {
        resp: oneshot::Sender<Result<(), DbError>>,
    },
}

/// 把请求投递给主数据库读写线程 (非阻塞)
pub(super) fn send_req(tx: &SyncSender<DbRequest>, req: DbRequest) -> Result<(), DbError> {
    tx.try_send(req).map_err(|e| match e {
        mpsc::TrySendError::Full(_) => DbError::Busy(t!("db.err_buffer_full").to_string()),
        mpsc::TrySendError::Disconnected(_) => {
            DbError::Msg(t!("db.err_worker_stopped").to_string())
        }
    })
}

/// 等待主数据库读写线程的响应 (async)
pub(super) async fn recv_resp<T>(rx: oneshot::Receiver<Result<T, DbError>>) -> Result<T, DbError> {
    match rx.await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(DbError::Msg(t!("db.err_worker_stopped").to_string())),
    }
}

/// 主数据库读写线程主循环
pub(super) fn db_worker(mut rw: DbRw, rx: mpsc::Receiver<DbRequest>) {
    while let Ok(req) = rx.recv() {
        match req {
            DbRequest::UnitListAll { resp } => send_resp(resp, rw.unit_list_all()),
            DbRequest::UnitWrite { state, resp } => send_resp(resp, rw.unit_write(&state)),
            DbRequest::Vacuum { resp } => send_resp(resp, rw.vacuum()),
        }
    }
}

/// 把结果通过响应 oneshot 发回
fn send_resp<T>(resp: oneshot::Sender<Result<T, DbError>>, value: Result<T, DbError>) {
    // 调用方已放弃等待 (例如 async 任务被取消) 时 receiver 已丢弃,
    // 此时直接丢弃结果即可, 不影响数据库状态.
    let _ = resp.send(value);
}

/// 主数据库客户端 (async 线程使用).
///
/// 克隆共享同一个主数据库读写线程的发送端.
#[derive(Clone)]
pub struct DbClient {
    /// 主数据库读写线程的发送端
    req_tx: SyncSender<DbRequest>,
}

impl DbClient {
    /// 打开 (或创建) 主数据库, 并启动主数据库读写线程
    pub fn open(path: &str, limit: &SysdLimit) -> Result<Self, DbError> {
        let db = Db::open_main(path)?;
        let rw = DbRw::new(db);

        let (req_tx, req_rx) = mpsc::sync_channel::<DbRequest>(limit.db_channel_capacity_n);
        thread::Builder::new()
            .name("pm-sysd-w-db".to_string())
            .spawn(move || db_worker(rw, req_rx))
            .map_err(|e| DbError::Msg(t!("db.err_spawn_worker", err = e).to_string()))?;

        Ok(Self { req_tx })
    }

    /// 读取 unit 表全部数据 (单次查询)
    pub async fn unit_list_all(&self) -> Result<Vec<UnitState>, DbError> {
        let (resp, rx) = oneshot::channel();
        send_req(&self.req_tx, DbRequest::UnitListAll { resp })?;
        recv_resp(rx).await
    }

    /// 写入一个 unit 的完整状态 (全部默认值时删除此行)
    pub async fn unit_write(&self, state: &UnitState) -> Result<(), DbError> {
        let (resp, rx) = oneshot::channel();
        send_req(
            &self.req_tx,
            DbRequest::UnitWrite {
                state: state.clone(),
                resp,
            },
        )?;
        recv_resp(rx).await
    }

    /// 对数据库执行 vacuum (由主数据库读写线程处理)
    pub async fn vacuum(&self) -> Result<(), DbError> {
        let (resp, rx) = oneshot::channel();
        send_req(&self.req_tx, DbRequest::Vacuum { resp })?;
        recv_resp(rx).await
    }
}
