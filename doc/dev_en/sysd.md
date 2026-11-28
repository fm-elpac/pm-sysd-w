# sysd Module (Service Management Core)

`sysd` is the core service-management logic. The initial version supports only
the `service` unit type.

## Multi-Actor Architecture

The `sysd` module of pm-sysd-init uses a multi-actor architecture: each key
component is a `tokio::spawn`ed async task holding internal state, receiving and
processing messages single-threaded, with MPSC channels between components.

Component handles are clonable. Message sends are non-blocking (wait only for
delivery, not for processing / reply).

Naming convention: `M` suffix = message, `SM` suffix = state machine. Each
component consists of an actor (does IO) and a state machine (pure-computation
decision).

## Components

| Component                  | Responsibility                       |
| -------------------------- | ------------------------------------ |
| `sysd::init`               | init main loop (resident logic)      |
| `sysd::server`             | IPC listening / connections / exit   |
| `sysd::server::route`      | command routing (exit / soft-reboot) |
| `sysd::unit_d`             | manages all units, starts ServiceD   |
| `sysd::service_d`          | service set, start rate limiting     |
| `sysd::service_d::restart` | restart logic (ServiceRestart)       |
| `sysd::service_s`          | manages a single run of a service    |
| `sysd::timer_d`            | manages all timers (reserved)        |
| `sysd::timer_s`            | a single timer (reserved)            |

Component responsibilities and message / state machine details are in the code
comments.

## Instance Uniqueness

The same instance (same IPC endpoint name) can have only one process; a
duplicate start exits with an error. Uniqueness detection is creating and
holding the IPC endpoint, done before all other operations, to avoid TOCTOU.

## Configuration Loading

Uses pm-tc's centralized configuration (`[[t.sysd]]`). Configuration loading and
mask / enable state reading are unified in `sysd::reload`, shared between
startup loading and daemon-reload. The config source is abstracted by the
`Reloader` trait: the production `SelfReloader` loads config via the
`pm-sysd-init --reload` subprocess, while tests can inject a custom Reloader to
skip that subprocess.

## Event-Driven

The service lifecycle is event-driven: subprocess exit / timer expiry are
reported by background tasks, so a single unit operation does not block the main
loop. A running service snapshots its configuration at startup and keeps the old
configuration after daemon-reload.

## Queries and Status Reporting

Queries fall into two categories. Single-target queries (`QueryState` /
`QueryStatus`) are sent by ServiceD directly to the specified ServiceS: for an
active service it waits for the ServiceS reply, for an inactive service it
derives the result from the last terminated status.

Broadcast queries (`QueryStates` / `QueryPid`) no longer send anything to
ServiceS. Whenever its runtime state changes, ServiceS proactively reports the
latest snapshot to ServiceD (active / sub, pid, exit code, state time). ServiceD
caches these snapshots, and broadcast queries read the cache. The automatic
restart count is maintained by ServiceRestart and written into ServiceD's query
cache through internal events.

## Subprocess (SubProc)

A service may run several subprocesses in sequence during its lifetime. The
actor owns the running SubProcs, while the state machine stores only SubProcInfo
(no IO). Multi-line `ExecStart` / `ExecStop` / `ExecReload` commands run in
order and are named `start.N` / `stop.N` / `reload.N`. Phase timeouts
(`TimeoutStartSec` / `TimeoutStopSec`) are controlled by the state machine and
actor; a SubProc does not handle timeouts itself.

## Restart

ServiceS handles only a single run (start, reload, stop, force-kill). Restart is
implemented by `ServiceRestart`, an independent actor inside ServiceD running in
parallel with the ServiceD main actor:

- Manual `restart`: ServiceD forwards restart-like commands to ServiceRestart
  for a decision. For an active service, ServiceD sends a restart command to
  ServiceS; ServiceS executes it as a special stop (priority below stop) and
  marks the exit cause as restart. When the exit event arrives, ServiceRestart
  sends start through UnitD, and the caller's reply returns after the new
  instance has started.

- Automatic restart: when ServiceS exits naturally, it reports the exit cause.
  ServiceRestart applies the `Service.Restart` policy, starts the service via
  UnitD after a `Service.RestartSec` delay, and tracks the automatic restart
  count. The start limit (`Unit.StartLimitIntervalSec` / `Unit.StartLimitBurst`)
  is handled uniformly by ServiceD, regardless of whether the start is manual or
  an automatic restart.

- Race handling: before executing start / stop / kill and similar commands,
  ServiceD asks ServiceRestart for confirmation and to cancel pending restarts.
  Only stop / kill cancel a manual restart already handed to ServiceS. Start
  cancels an old start and automatic restart when the service is inactive, and
  otherwise only forwards an idempotent start. Reload / reset-failed cancel only
  a waiting automatic restart. A duplicate restart for an active service is
  rejected, keeping the original restart. A start issued by ServiceRestart
  carries a start generation. Stop / kill / a new manual start clear an old
  in-flight start, and a start with a stale generation is rejected, preventing a
  late restart from starting the service after stop.

ServiceRestart starts a service by sending start to UnitD, which supplies the
latest configuration. Therefore a restart after daemon-reload uses the new
configuration; a service removed from the configuration stops successfully but
fails to start (unit not found). The unit configuration kept in ServiceD is used
only for queries.

After reaching the `Dead` / `Failed` terminal state, ServiceS requests exit and
ServiceD reclaims it, then forwards the exit event to ServiceRestart. On a
successful exit with `RemainAfterExit=yes`, ServiceS stays in `Exited` (the unit
remains active) and no restart is involved.

## Command Race on Exit

ServiceS is a short-lived actor: after it outputs `RequestExit` it waits for
ServiceD to reclaim it and no longer accepts commands with side effects (the
`exiting` flag). Stop-like commands return success, others return an error, and
clients can simply retry (which creates a new ServiceS). This differs from
systemd, where the unit object is persistent and no such window exists.

During the stop phase triggered by a natural exit, start / reload are rejected
as well, while `stop` / `kill` / `restart` take over the current stop flow (a
restart still reports the restart exit cause afterwards).

## Command Concurrency and Priority

A single service runs at most one command at a time. The state machine tracks
the running command in `op` instead of a `busy` flag. An accepted command
replies only after the operation completes.

- Duplicate or lower-priority commands immediately return an error and are not
  queued.

- A higher-priority command immediately interrupts the current command, which
  returns an error.

- Priority (low to high): start / reload < restart < stop < kill.

For example: while a start is still in progress, stop can interrupt it and stop
normally, and kill can terminate it immediately. While stopping, lower-priority
commands such as start return an error immediately.

## Graceful Exit and soft-reboot

Exit / soft-reboot is decided by `sysd::server::route`: first stop all units,
then notify the Server to exit. After exit, init records logs, waits for them to
flush, and runs one vacuum on the database. soft-reboot restarts itself with the
same command-line arguments. When running as an SCM service, soft-reboot exits
without reporting SERVICE_STOPPED and the SCM restarts it instead (see
[win.md](win.md)); init does not restart its own process.

UnitD controls stopping all units: it asks ServiceD to stop every service
concurrently (StopAll) and waits up to `SYSD_TIMEOUT_STOP_S`; on timeout it asks
ServiceD to force-kill (KillAll) the remaining services concurrently. ServiceD
does not block its main loop while handling StopAll / KillAll, so queries keep
being answered meanwhile.

The startup flow (argument parsing, uniqueness detection, config loading,
database opening, starting default.target, entering the IPC main loop) is in the
`sysd::init` code comments.
