# pm-sysd-log Commands and Log Notes

`pm-sysd-log` views logs (similar to `journalctl`). When no instance is
specified, it tries `--system` first; if the system instance is not running, it
falls back to `--user`. When connecting to `--system`, an ordinary
(non-administrator) user automatically uses a read-only connection.

## Usage

```sh
# show recent logs (jump to the end, default)
pm-sysd-log --user

# show recent logs for the specified unit only (-eu combined)
pm-sysd-log --user -eu test-run

# trigger a manual log cleanup (pm-sysd-w specific)
pm-sysd-log --user --clean
```

## Common Options

```sh
-e  # jump to the end (default)
-u --unit=UNIT
-x --catalog  # no effect in the initial version
   --clean    # trigger a manual log cleanup (pm-sysd-w specific)

   --system
   --user
-M --machine=NAME

-h --help
   --version
```

- `-u` / `--unit` unit names without a suffix get `.service` appended
  automatically.

- `--clean` is a pm-sysd-w-specific feature (not from journalctl) and currently
  takes no extra arguments. It sends a request to pm-sysd-init to trigger one
  manual log cleanup (using the same parameters as automatic cleanup). It then
  prints the cleaned/retained entry counts and bytes; entry counts are returned
  only in database mode.

## Log Notes

- By default, logs are kept for the last 72 hours only and are cleaned up
  automatically once per hour on a fixed schedule. The total log data size is
  also checked every 10 minutes and cleaned up immediately when it exceeds the
  limit. These can be changed with `[env] SYSD_LOG_CLEAN_M` /
  `SYSD_LOG_CLEAN_SIZE_S` / `SYSD_LOG_RETENTION_M` (see `config.md`); changes
  take effect after a `daemon-reload`, without restarting pm-sysd-init.

- If `SYSD_LOG_FILE_DIR` is configured, logs are stored in `ULID.log` files
  under that directory and queries read them in time order, paging with a
  cursor. Different instances must use different log file directories.

- A single log file is capped at 4 GB; when it would be exceeded, a new
  `ULID.log` is opened automatically (the old file is not deleted). Queries skip
  any log file over 4 GB.

- A service process's stdout / stderr is written line-by-line to that unit's
  logs. Over-long lines are split into multiple log entries; the output is not
  guaranteed to be UTF-8, and a decode failure replaces it with one error log
  entry.

- Each log entry carries `src` and `seq`. The `seq` of one `src` increases
  continuously from 0, so a gap between consecutive entries of the same source
  means logs were lost (rate limiting, full buffer, write failure, etc.).
  `pm-sysd-log` inserts a hint line at the gap showing the number of lost
  entries, in the style of journalctl's `-- ... --` meta lines:

  ```text
  -- 5 log entries lost (unit: foo.service, src: ServiceS) --
  ```

  Only gaps between adjacent entries within the output range are detected. Any
  loss after the newest shown entry cannot be determined and is not displayed.

## Log Write Modes

There are three log write modes, determined by two `[env]` settings (see
`config.md`):

- When `SYSD_LOG_FILE_DIR` is unset, the log database mode is used, and
  `SYSD_DB_LOG_NO_INDEX` decides whether indexes are created:

  - `SYSD_DB_LOG_NO_INDEX = 0` (default): log database (with indexes).

  - `SYSD_DB_LOG_NO_INDEX = 1`: log database (no indexes).

- When `SYSD_LOG_FILE_DIR` is set, the log file mode is used and the log
  database is disabled.

The three modes differ in writing, querying, and cleanup/deletion:

| Mode                | Write   | Query                      | Cleanup/delete         |
| ------------------- | ------- | -------------------------- | ---------------------- |
| Database (indexed)  | slower  | fast (filters use indexes) | per-entry, count/bytes |
| Database (no index) | faster  | paging fast, filters slow  | per-entry, count/bytes |
| Log file            | fastest | slow (sequential scan)     | per-file, bytes        |

- Write: in database mode, a batch of logs is written in a single SQLite
  transaction. With indexes, each entry also updates the unit and ts indexes, so
  writes are slower. The no-index mode skips index updates, making writes faster
  and suiting append-heavy workloads with many small entries. Log file mode
  appends logs sequentially to JSONL files with the lowest write overhead.

- Query: database mode queries through SQL. With indexes, filtering by unit uses
  an index and is fast. Without indexes, "show recent logs" (ordered and paged
  by id) still uses the primary key and stays fast, but filtering by unit / ts
  requires a full table scan. Log file mode has no indexes: a query scans from
  the oldest or newest end only as far as the target position, then paging
  continues from a cursor (log file + byte offset); no full scan is needed. It
  is still slower and uses more memory when there is a lot of data. A page query
  reports a total count of 0; the count is computed only when needed.

- Cleanup/delete: database mode deletes per entry, first removing entries older
  than the retention boundary, then removing older entries when the total size
  limit is exceeded, followed by one `VACUUM` to reclaim space; the result
  includes entry counts and bytes. Log file mode deletes per file: each cleanup
  first closes the current file and rotates to a new one, then removes expired
  files. It is coarse-grained (whole files) and always keeps at least the 2
  newest files; the result includes bytes only.

- Total size limit: database mode counts only the log fields themselves (ts /
  level / unit / msg) and excludes SQLite index overhead. Log file mode counts
  actual file sizes, including JSON and the version marker line.

### Choosing a Mode

- Default to database (indexed), which balances writes and queries and fits most
  cases.

- If logs are mostly many small entries and unit queries are rare, use database
  (no index) (`SYSD_DB_LOG_NO_INDEX = 1`) for faster writes and less index disk
  usage. Note: this only affects newly created log databases; existing databases
  are not changed.

- If write throughput matters most, queries are rare, or you want logs saved as
  readable JSONL files, use log file mode (`SYSD_LOG_FILE_DIR`). Note: each
  instance must use a different log file directory.
