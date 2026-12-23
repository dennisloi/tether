//! Serial ports and USB debug cables of another machine, over ssh.
//!
//! Nothing is installed on the remote machine: everything there is a POSIX
//! `sh` script passed on the ssh command line, and the programs that must run
//! next to a cable are uploaded into a fresh folder of a tmpfs and removed
//! when they end.
//!
//! - [`ssh`]: the system `ssh` (keys, agent, `~/.ssh/config`), one master
//!   connection per host, never a prompt.
//! - [`host`]: what the machine offers (architecture, a folder where an
//!   uploaded program may run), its USB devices and serial ports, a report of
//!   what stands in the way (groups, noexec, SELinux).
//! - [`run`]: upload files, run a command among them, remove them.
//! - [`serial`]: a remote serial port as a local pty, followed by its USB
//!   identity when the device goes away and comes back (a reboot).
//!
//! The remote machine needs Linux (`/sys`), `sh`, `stty`, `mktemp`, `head`;
//! this side needs Linux, `ssh` and `stty`.

pub mod host;
pub mod run;
pub mod serial;
pub mod ssh;

pub use host::{Found, Info};
pub use run::{Job, Running};
pub use serial::Relay;
