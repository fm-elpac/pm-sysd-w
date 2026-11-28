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

- logd configuration is split in two parts. The immutable `LogdConf0`
  (`db_log_path`, `db_log_no_index`, `log_file_dir`) is only used at startup, so
  changing it requires restarting pm-sysd-init. The runtime `LogdConf` (log file
  size cap, total log data size cap, clean intervals, retention, log query
  timeout) can be updated at runtime via `LogD::set_conf()` and takes effect
  immediately. After a successful daemon-reload, UnitD calls `LogD::set_conf()`
  with the new runtime configuration (a no-op when the configuration is
  unchanged). The query timeout is read when each query starts, so a query
  already running keeps the old value.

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
- Each unit's `LogUnit` also rate-limits its own logs: at most
  `Service.LogRateLimitBurst` entries are forwarded within a
  `Service.LogRateLimitIntervalSec` window, excess entries are dropped and a
  `lost` summary is written at the end of the window. Either value being `0`
  means no rate limiting. `LogUnit::set_limit()` updates the parameters at
  runtime (a no-op when they are unchanged), and `LogUnit::exit()` commands it
  to exit.
- The lifecycle of each unit's `LogUnit`: `UnitD` only holds `LogUnit`s of units
  present in the current configuration. After a successful daemon-reload it
  calls `set_limit()` on the retained units to update rate limits, and hands the
  `LogUnit`s of disappeared units to `ServiceD` via
  `ServiceDM::Reload(ServiceDR)`.

  `ServiceD` keeps only the `LogUnit`s whose services are still running. It
  calls `LogUnit::exit()` before dropping a `LogUnit` when the corresponding
  service stops or no running service exists. As its last step before exit,
  `UnitD` also calls `exit()` on all of its own `LogUnit`s.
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
