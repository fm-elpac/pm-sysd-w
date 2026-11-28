# Windows Integration / Exclusive Features

pm-sysd-w targets Windows primarily. Compared with Linux (testing only), Windows
adds:

- `env:Win.CreateNoWindow` config: set `CREATE_NO_WINDOW` when starting a
  process, so console programs show no black window (see
  [config.md](config.md)).

- Windows per-user service auto-start (SCM integration):
  `install/setup.ps1 install-user` installs `pm-sysd-init --user` as a per-user
  service that starts automatically when the user signs in, and configures its
  recovery actions as "always restart" (see [install.md](install.md)).

- Read-only connection to a `--system` instance for ordinary users (see
  [ctl.md](ctl.md)).

## Graceful Termination

On Windows, graceful termination of a subprocess (`term`) is implemented by
running `taskkill /PID` (without `/F`). It only requests the process to exit:
GUI programs receive `WM_CLOSE`, but console programs usually cannot be asked to
exit this way. If `taskkill` fails, pm-sysd-w only logs an error and ignores it;
it does not force termination.

When stopping a service, if the main process is still running after `ExecStop`
(for example because `taskkill` cannot terminate a console program), pm-sysd-w
waits until `TimeoutStopSec` expires and only then forces termination. So for a
service without `ExecStop` that `taskkill` cannot terminate, `stop` always waits
for `TimeoutStopSec` (90 seconds by default).

To avoid the wait, use `pm-sysd-ctl kill` to force-stop immediately (see
[ctl.md](ctl.md)).

## Process Scope on Stop

Stopping a service only terminates the processes started directly (the main
process plus `ExecStop` / `ExecReload` processes), not the child processes those
processes spawn themselves. systemd by default (`KillMode=control-group`)
terminates the whole cgroup; this initial version has no equivalent.

- A service that spawns child processes should clean them up in `ExecStop`;
  otherwise they are left behind as orphans after the stop.

- There is no `KillMode` config yet, and no Windows Job Object is used to manage
  the process tree.

## Limitations on Windows Shutdown / Logoff

Because of Windows limitations, on Windows shutdown or user logoff pm-sysd-w
cannot guarantee (in practice, it is almost impossible to implement) a graceful
service stop:

- During shutdown / logoff, Windows does not allow starting new processes /
  running new programs, so `ExecStop` most likely cannot run.

- Recent Windows (Windows 10 / 11) cannot block shutdown; the system forces a
  shutdown. Also, each program has only a very short fixed hard timeout (for
  example 5 seconds). That is, Windows waits at most 5 seconds for each program,
  then forces the shutdown. This behavior cannot be configured, and programs
  cannot change it.
