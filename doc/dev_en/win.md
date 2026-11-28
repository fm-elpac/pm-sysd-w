# Windows Integration (pa / p_w / p_u)

This page covers platform abstraction and Windows integration. `unsafe` code is
in [unsafe.md](unsafe.md).

## Platform Abstraction (pa)

`pa` is the low-level platform abstraction interface, using conditional
compilation to choose the implementation: Windows uses `p_w` (main platform),
Linux uses `p_u` (for testing only). Other modules depend only on `pa`.

It abstracts two kinds of differences: process management (start / stop / read
output), and IPC connections (named pipe / UNIX socket).

## Windows Implementation (p_w)

`p_w` contains only platform-specific code, no abstraction / wrapping. IPC uses
named pipes, allowing local connections only and forbidding network access.

Graceful termination (`pa::NativeProc::term`) on Windows runs `taskkill /PID`
(without `/F`), which only requests the process to exit; on failure it only logs
an error and ignores it.

## Linux Implementation (p_u)

`p_u` is for convenient testing only. IPC uses a UNIX socket in the current
directory.

## Named Pipes and Permissions

Named-pipe names are decided by `pa::Instance`. The `--system` instance creates
an extra read-only pipe for read-only queries by ordinary users. Exact names and
ACL are in the `pa` / `p_w::acl` code comments.

The manual named-pipe permission test script is `test/test-permission.ps1`
(requires admin; cross-user permissions are not covered by automated tests).

## Install Script and Windows Service

`install/setup.ps1` is the experimental install / uninstall script (per-user
service template); its behavior is in the user guide and the script itself.
pm-sysd-init's Windows service (SCM) integration is in the `p_w::service` code
comments.

SCM status reports follow the core flow: SERVICE_RUNNING is reported after
StartDefaultTarget is sent to UnitD, without waiting for default.target to
finish starting. SERVICE_STOP_PENDING is reported after Route sends Exit to
UnitD, without waiting for all units to stop. In normal command-line mode,
status reporting only emits debug logs and does not call SetServiceStatus.

After loading the configuration, init sets the SCM preshutdown timeout to twice
the `[env] SYSD_TIMEOUT_STOP_S` value (600 seconds by default), leaving time for
pm-sysd-init itself to exit. The running state accepts preshutdown controls,
which trigger graceful exit just like stop and shutdown. The wait hint is 10
seconds during startup and uses the same preshutdown timeout while stopping.

The install script configures the service recovery actions as "always restart".
In service mode, soft-reboot terminates the process without reporting
SERVICE_STOPPED, so the SCM treats it as an abnormal termination and restarts
the service; init therefore does not fork a new process itself. An exit
(including an SCM-initiated stop) reports SERVICE_STOPPED and is not restarted.
Note that soft-reboot must terminate the process directly: merely returning from
the service main function leaves the SCM dispatcher waiting.

## Known Limitations

The install script places the exe in the current user's directory, but the
service template is machine-level (HKLM), so it currently suits a single-user
scenario only.
