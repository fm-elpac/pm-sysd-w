# Build / Quick Start / Install

## Build

You currently need to build from source. A Rust toolchain
(<https://rust-lang.org/>) is required; only Windows 10 or newer is supported.

```sh
cargo build --release --features cli_init
cargo build --release --features cli_ctl
cargo build --release --features cli_log
```

The build outputs are under `target/release/`: `pm-sysd-init.exe`,
`pm-sysd-ctl.exe`, `pm-sysd-log.exe`.

## Quick Start

You can skip installation and run `pm-sysd-init` manually for a quick trial; see
the `Install Script` section for installation.

Start an instance (for example the user instance `--user`), specifying the
absolute path of the main config file (see [config.md](config.md)):

```sh
pm-sysd-init --user --conf=path/to/pm_sysd_w.conf.toml
```

Then operate with `pm-sysd-ctl` (see [ctl.md](ctl.md)), for example:

```sh
pm-sysd-ctl --user start test-run

pm-sysd-ctl --user status test-run

pm-sysd-ctl --user stop test-run

pm-sysd-ctl --user enable test-run
```

View logs (see [log.md](log.md)) and exit the instance:

```sh
pm-sysd-log --user -eu test-run.service

pm-sysd-ctl --user exit
```

## Install Script (Experimental)

The project provides `install/setup.ps1`, run with PowerShell from the project
root. It currently supports two commands, `install-user` and `uninstall-user`,
and requires administrator privileges.

```powershell
# run from the project root
powershell -ExecutionPolicy Bypass -File install\setup.ps1 install-user
powershell -ExecutionPolicy Bypass -File install\setup.ps1 uninstall-user
```

`install-user`:

1. Copies `pm-sysd-init.exe` / `pm-sysd-ctl.exe` / `pm-sysd-log.exe` to
   `%LOCALAPPDATA%\pm-sysd-w\bin\`.

2. Adds that directory to the current user's `PATH`.

3. Writes an empty config file to `%LOCALAPPDATA%\pm-sysd-w\pm_sysd_w.conf.toml`
   (does not overwrite an existing file).

4. Installs `pm-sysd-init.exe --user` as a Windows per-user service (started
   automatically when the user signs in).

5. Configures the service recovery actions as "always restart"
   (`sc.exe failure`).

---

`uninstall-user` only deletes the per-user service and leaves the
`%LOCALAPPDATA%\pm-sysd-w\` directory untouched.

> **Experimental support**: only these two commands are supported for now.
> `pm-sysd-init` implements Windows service integration (SCM); the per-user
> service starts automatically when the user signs in. Other auto-start methods
> (Task Scheduler / Startup folder / Run registry key) are still handled
> manually by the user.

## SCM Mode Notes

The install script configures the service as "always restart": 1 second after an
abnormal termination the SCM starts the service again (`sc.exe failure`).

When `pm-sysd-init` runs as a service (SCM mode):

- `pm-sysd-ctl soft-reboot` exits normally (exit code 0) but does not report
  `SERVICE_STOPPED`. The SCM treats this as an abnormal termination and restarts
  the service through the recovery action, which effectively implements a soft
  reboot.

- `pm-sysd-ctl exit` reports `SERVICE_STOPPED` normally, so the service stays
  stopped and is not restarted (it still starts automatically at the next user
  sign-in).

- You can also stop the service with `sc.exe stop pm_sysd_w_user` (or
  `net stop pm_sysd_w_user`, administrator required); the effect is the same as
  `exit`.

- Windows per-user services use a template (`pm_sysd_w_user`) and create an
  instance at user sign-in (named like `pm_sysd_w_user_xxxx`). The install
  script configures the template; an existing instance is not updated, so after
  installing or changing the configuration you must sign in again (or reboot)
  for it to take effect.

- When installing the service manually (without the install script), run the
  following command yourself (administrator required), otherwise `soft-reboot`
  only makes init exit without being restarted:

  ```powershell
  sc.exe failure pm_sysd_w_user reset= 0 actions= restart/1000/restart/1000/restart/1000
  ```

## Exiting and Restarting the Instance

- `pm-sysd-ctl exit` exits pm-sysd-init normally.

- `pm-sysd-ctl soft-reboot` restarts pm-sysd-init itself and all managed
  services (not a Windows reboot).

- When running as an SCM service, `soft-reboot` is restarted by the SCM while
  `exit` keeps the service stopped; see `SCM Mode Notes`.

- External signals: `Ctrl+C` on Windows and `SIGTERM` on Linux also trigger a
  graceful exit.
