# tether

Use the serial ports and USB debug cables plugged into another machine as if
they were local. Everything goes over ssh, and nothing is installed on the
other machine.

- **Serial ports**: `tether` relays a remote serial port to a local pty. Any
  local program (a terminal, a flashing script, a test harness) opens the pty
  as the port. A `usb:VID:PID[:SERIAL]` port is found again when the device
  reboots and comes back as another `ttyACM`.
- **Debug cables (JTAG, SWD, ...)**: no USB forwarding is involved. The
  program that drives the cable (openFPGALoader, openocd, your own) is
  uploaded with its files into a fresh folder on a tmpfs, runs next to the
  cable, and the folder is removed when it ends, also when it is stopped.
  Static binaries for each architecture are easiest, and `{arch}` picks the
  right one.
- **Checks**: what is plugged in, who may open it, and what stands in the way
  (the `dialout` group, noexec tmpfs, SELinux, fapolicyd).

```sh
tether login lab-pc                      # once, answers the ssh prompts
tether scan lab-pc                       # USB devices and serial ports there
tether check lab-pc                      # access, groups, tmpfs, SELinux

# a serial port there, used here
tether serial lab-pc usb:1234:5678 -- picocom -b 115200 {}
tether pty lab-pc /dev/ttyUSB0           # prints /dev/pts/N, holds it until Ctrl-C

# a program next to the cable, its files uploaded with it
tether run lab-pc @dist/openFPGALoader-{arch} -c ft2232 @build/top.bit
tether run lab-pc openocd -f board.cfg   # its own openocd, nothing uploaded
```

## Install

```sh
cargo install --git https://github.com/dennisloi/tether --locked
```

## Commands

| command | what it does |
|---|---|
| `tether login <host>` | opens the ssh master connection in the terminal, so prompts can be answered. Later commands reuse it without prompts (10 minutes after the last use). |
| `tether connect <host>` | the same without prompts (a key in ssh-agent) |
| `tether disconnect <host>` | closes it. Needed after a group change, since a new login picks up the new groups. |
| `tether info <host> [prog...]` | architecture, the folder where an uploaded program may run, a writable folder, and where `prog` is in its `$PATH` |
| `tether check <host>` | a readable report: user, groups, tmpfs mount options, SELinux, fapolicyd, serial ports and USB devices with their access |
| `tether scan [host]` | USB devices (hubs left out) and serial ports, on this machine without `host` |
| `tether serial <host> <port> [-b baud] [--] <cmd...>` | runs `cmd` here with `$TETHER_PORT` (and any `{}` argument) set to a pty relayed to `port` there. It ends when the command ends, or stops the command when the relay ends. |
| `tether pty <host> <port> [-b baud]` | relays `port` to a pty, prints its path, holds it until Ctrl-C |
| `tether run <host> [-i] [-d dir] [--] <cmd\|@prog> [arg\|@file...]` | runs `cmd` in a fresh folder there. `@path` is a local file, uploaded first and replaced by its path there (`./1.bit`). A first word `@prog` is uploaded as an executable. `{arch}` in an `@path` becomes the machine's `uname -m`. `@@x` passes a literal `@x`. `-i` sends this stdin to the command; without it, the command is stopped when tether ends. |

`<port>` is `/dev/ttyX`, or `usb:VID:PID[:SERIAL]` (as `tether scan` prints
it). The default baud rate is 115200.

`$TETHER_SSH_OPTS` adds ssh options (`-F <config>`, `-i <key>`). Hosts are
plain ssh destinations, so `~/.ssh/config` aliases, jump hosts and agents
all work.

## As a library

```toml
[dependencies]
tether = { git = "https://github.com/dennisloi/tether" }
```

```rust
let info = tether::host::probe("lab-pc", &["openocd"])?;
let mut job = tether::Job::new("lab-pc", &info.exec);
let prog = job.program(format!("dist/openFPGALoader-{}", info.arch));
let bit = job.file("build/top.bit");
job.args([prog, "-c".into(), "ft2232".into(), bit]);
let code = job.run()?;                          // or job.spawn(): piped, with an input channel

let code = tether::serial::run("lab-pc", "usb:1234:5678", "115200",
    std::process::Command::new("./flash.py").arg("boot"), "PORT")?;
```

## Requirements

- **Here**: Linux, `ssh`, `stty`.
- **There**: Linux (`/sys`), a POSIX `sh`, `stty`, `mktemp`, `head`, `cat`.
  For serial ports, read/write access (usually the `dialout` group). For
  cables, access to `/dev/bus/usb` (a udev rule). For uploaded programs, a
  tmpfs that allows running them (`$XDG_RUNTIME_DIR`, `/dev/shm` or `/tmp`
  are tried).

## How it works

Every remote step is a short POSIX `sh` script sent as the single ssh
command, so nothing has to be installed on the other machine. The serial
relay is `stty raw` plus `cat` in both directions. `run` writes the uploads
to ssh's stdin, and the remote script cuts them into files with `head -c`.
In the default mode, the remote side kills the command when that stdin
closes, so a stopped or crashed `tether` leaves nothing running and no files
behind.

## License

MIT, see [LICENSE](LICENSE).
