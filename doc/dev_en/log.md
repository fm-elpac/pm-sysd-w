# Logging Module (logd)

`logd` is the core logging logic (journald-like, simplified). Log writes are
done cooperatively by `logd` (the log batch thread, the public API) and the `db`
module's log writer thread.

Log queries are normally performed by the `pm-sysd-log` program, which opens the
log database or log file directory itself; the underlying query feature is in
the `db` and `logd::log_file` modules. On a `--system` read-only pipe, init
proxies the query (see below).

`logd` handles: log writing (including capture of running processes' stdout /
stderr) and automatic log cleanup.

When `[env] SYSD_LOG_FILE_DIR` is set, the log file mode is enabled: instead of
the SQLite log database, log data is written by the `logd::log_file` module as
JSONL files named `ULID.log`. This mode has no index; paging uses a "log file +
byte offset" cursor (see `SdLogCursor` in the `jsonl` module).

Queries positioned by entry count (`Start` / `End`) scan from the oldest /
newest end only as far as the target entry, and cursor queries continue from the
cursor position; neither rescans all log files. Reading is forward in ascending
order and backward (with a fixed-size buffer) in descending order. A page query
does not count entries, so `total` is always 0; call `LogFileQuery::total` when
the count is needed. The `pm-sysd-log --query` proxy mode also reports
`total` 0.

Defensive limits are in [limit.md](limit.md).

- The public handle `LogD` is clonable and only holds lightweight data such as
  message senders. `LogSrc` waits for delivery to the `LogUnit` of its unit, and
  the `LogUnit` forwards to the log batch thread with `try_send` (may drop).
- `LogSrc::flush()` only waits for the logs previously written by this src to
  have been (attempted to be) delivered to the log batch thread (drops allowed).
  It covers nothing beyond that, see `LogD::flush()` for the rest.
- Each log entry carries `src` and `seq` (`u32`, assigned by `LogSrc` at the
  source). The `seq` of one src increases continuously from 0 and may wrap. When
  printing, `pm-sysd-log` tracks `seq` per (unit, src) and inserts a
  journalctl-style `-- N log entries lost (...) --` hint line at a gap, showing
  the number of lost entries (see `sysu::log`). The first entry in the output
  range is only used as a baseline; `seq` going backward (src recreated) and
  duplicates are not reported as loss.
- Each unit's `LogUnit` is held by `UnitD`, unit reclamation is not handled yet.
- The log batch thread keeps an internal buffer and checks both the
  pending-entry count (`SYSD_LIMIT_LOG_PENDING_N`) and the pending total size
  (`SYSD_LIMIT_LOG_PENDING_BYTE`); when either limit is reached it drops the log
  and emits a rate-limited warning. In database mode the log writer thread pulls
  a batch at a time and writes it inside a single SQLite transaction; in file
  mode it appends the batch entry by entry to the current JSONL file.
- In file mode a single log file is capped at 4 GB (the 32-bit byte-addressing
  limit); when a write would exceed it, the current file is closed and a new
  `ULID.log` is opened, without deleting the old file. When querying, each
  file's size is checked and an individual file over 4 GB is skipped with a
  `warn!` message. The same 32-bit byte addressing is used for the byte offset
  in a query cursor.
- The log input MPSC channel capacity (`SYSD_LIMIT_LOG_CHANNEL_CAPACITY_N`)
  limits how many messages can pile up in the channel, so it cannot grow
  unbounded when the batch thread falls behind. Pending log data can use about
  2x the limits in memory: the batch thread's internal buffer, plus the batch
  already handed to the log writer thread.
- Subprocess stdout / stderr are read line-by-line by background tasks with
  streaming decoding (UTF-8 on Linux, ACP fallback on Windows).
- On a normal connection, `pm-sysd-log` opens the log database (or log files)
  directly for paged queries, no longer going through init's IPC, so there is no
  single-message length limit.

  On a `--system` read-only pipe connection, init proxies the query: it starts a
  `pm-sysd-log --query` subprocess and forwards the request over stdin/stdout
  JSONL. The proxy path is subject to the IPC single-message length and timeout
  limits, and the paging size-limit logic applies there.

- Automatic and manual log cleanup (`pm-sysd-log --clean`) are both executed
  serially by the internal task of `logd::clean`, blocking on one clean at a
  time. A manual cleanup only waits for delivery, not for the cleanup itself;
  the result is returned later through the reply channel. When a cleanup is
  already running, a new manual cleanup request immediately returns an error
  through the reply channel instead of queueing and blocking.

Implementation details are in the `logd` and `db` module code comments.

Stress test and parameter experiment results are in [log_test.md](log_test.md).
