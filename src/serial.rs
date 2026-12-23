//! A serial port of another machine as a local pty: `stty` + `cat` there
//! (nothing installed), the bytes carried by ssh, raw both ways. A
//! `usb:VID:PID[:SERIAL]` port is looked up again after the device goes
//! away, so a board that reboots and comes back as another ttyACM is
//! followed; programs here keep the same pty.

use crate::ssh;
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};

/// `sh -c RELAY_SH tether <port> <baud>`: stdin to the serial port, the port
/// to stdout, raw; the port looked up again when it goes away (a reboot).
const RELAY_SH: &str = r#"S=$1
R=${2:-115200}
port() {
  case $1 in
    usb:*)
      for t in /sys/class/tty/ttyACM* /sys/class/tty/ttyUSB*; do
        [ -e "$t/device" ] || continue
        x=$(readlink -f "$t/device")
        for k in 1 2 3 4; do
          if [ -f "$x/idVendor" ]; then
            i=$(cat "$x/idVendor"):$(cat "$x/idProduct")
            case ${1#usb:} in
              "$i") echo "/dev/${t##*/}"; return 0;;
              "$i:"*) [ "$i:$(cat "$x/serial" 2>/dev/null)" = "${1#usb:}" ] && { echo "/dev/${t##*/}"; return 0; };;
            esac
            break
          fi
          x=${x%/*}
        done
      done
      return 1;;
    *) [ -c "$1" ] && echo "$1";;
  esac
}
raw() { stty -F "$1" "$R" raw -echo clocal 2>/dev/null; }
p=$(port "$S") || { echo "tether: no serial port $S on $(uname -n)" >&2; exit 2; }
[ -r "$p" ] && [ -w "$p" ] || { echo "tether: $p on $(uname -n): no read/write access for $(id -un) (the dialout group?)" >&2; exit 2; }
raw "$p" || { echo "tether: $p: stty failed" >&2; exit 2; }
echo "tether: relaying $p of $(uname -n) at $R baud" >&2
(
  while :; do
    q=$(port "$S") && raw "$q" && cat "$q" 2>/dev/null
    sleep 0.2
  done
) &
m=0
while [ "$m" -lt 600 ]; do
  q=$(port "$S") && raw "$q" && cat > "$q" 2>/dev/null && break
  m=$((m+1))
  sleep 0.2
done
kill 0"#;

pub const DEFAULT_BAUD: &str = "115200";

extern "C" {
    fn posix_openpt(flags: i32) -> i32;
    fn grantpt(fd: i32) -> i32;
    fn unlockpt(fd: i32) -> i32;
    fn ptsname_r(fd: i32, buf: *mut std::ffi::c_char, len: usize) -> i32;
}

/// A local pty: (master, the slave's path).
fn openpty() -> Result<(std::fs::File, String), String> {
    use std::os::fd::FromRawFd;
    #[cfg(target_os = "linux")]
    const O_NOCTTY: i32 = 0o400;
    #[cfg(not(target_os = "linux"))]
    const O_NOCTTY: i32 = 0x20000;
    const O_RDWR: i32 = 2;
    // SAFETY: plain libc calls on a descriptor we own
    unsafe {
        let fd = posix_openpt(O_RDWR | O_NOCTTY);
        if fd < 0 {
            return Err(format!("posix_openpt: {}", std::io::Error::last_os_error()));
        }
        let master = std::fs::File::from_raw_fd(fd);
        if grantpt(fd) != 0 || unlockpt(fd) != 0 {
            return Err(format!("grantpt: {}", std::io::Error::last_os_error()));
        }
        let mut buf = [0 as std::ffi::c_char; 128];
        if ptsname_r(fd, buf.as_mut_ptr(), buf.len()) != 0 {
            return Err("ptsname_r failed".into());
        }
        let name = std::ffi::CStr::from_ptr(buf.as_ptr()).to_string_lossy().to_string();
        Ok((master, name))
    }
}

/// The relay of a remote serial port to a local pty ([`relay`]); stopped
/// when dropped.
pub struct Relay {
    /// the local pty: open it as the serial port
    pub pty: String,
    _hold: std::fs::File,
    child: Child,
}

impl Relay {
    /// The relay's end (no such port, no access, ssh lost), if it ended.
    pub fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Wait until the relay ends.
    pub fn wait(&mut self) -> Option<ExitStatus> {
        self.child.wait().ok()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        // the mux client gone, the remote side reads EOF and stops (kill 0)
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Relay `port` of host (`/dev/ttyX`, or `usb:VID:PID[:SERIAL]`) at `baud`
/// to a new local pty. The relay's messages go to this stderr.
pub fn relay(host: &str, port: &str, baud: &str) -> Result<Relay, String> {
    ssh::connect(host)?;
    let (master, slave) = openpty()?;
    // held open: the master reads EIO while no one has the slave open (a
    // program here may open and close the port between steps)
    let hold = std::fs::OpenOptions::new().read(true).write(true).open(&slave).map_err(|e| format!("{slave}: {e}"))?;
    let st = Command::new("stty").args([if cfg!(target_os = "linux") { "-F" } else { "-f" }, &slave, "raw", "-echo"]).status().map_err(|e| format!("stty: {e}"))?;
    if !st.success() {
        return Err(format!("stty raw on {slave} failed"));
    }
    let mut child = ssh::command(host)
        .arg(ssh::script(RELAY_SH, &[port.to_string(), baud.to_string()])?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh: {e}"))?;
    let mut to_remote = child.stdin.take().unwrap();
    let mut from_remote = child.stdout.take().unwrap();
    let mut m_read = master.try_clone().map_err(|e| e.to_string())?;
    let mut m_write = master;
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n) = m_read.read(&mut b) {
            if n == 0 || to_remote.write_all(&b[..n]).and_then(|_| to_remote.flush()).is_err() {
                break;
            }
        }
    });
    std::thread::spawn(move || {
        let mut b = [0u8; 4096];
        while let Ok(n) = from_remote.read(&mut b) {
            if n == 0 || m_write.write_all(&b[..n]).is_err() {
                break;
            }
        }
    });
    Ok(Relay { pty: slave, _hold: hold, child })
}

/// Run `cmd` here with the env variable `var` set to the pty relayed to
/// `port` of host (and `TETHER_HOST` to host); stopped when the relay ends.
/// Its exit code.
pub fn run(host: &str, port: &str, baud: &str, cmd: &mut Command, var: &str) -> Result<i32, String> {
    let mut r = relay(host, port, baud)?;
    let mut child = cmd.env(var, &r.pty).env("TETHER_HOST", host).spawn().map_err(|e| format!("{:?}: {e}", cmd.get_program()))?;
    loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(s.code().unwrap_or(1));
        }
        if let Some(s) = r.ended() {
            // the relay is gone (no port, ssh lost): the command waits for nothing
            eprintln!("tether: the serial relay to {host} ended ({s}): stopping");
            let _ = child.kill();
            let _ = child.wait();
            return Ok(1);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_survives_single_quotes() {
        assert!(!RELAY_SH.contains(['\'', '\\']));
    }

    #[test]
    fn a_pty_opens() {
        let (_m, s) = openpty().unwrap();
        assert!(s.starts_with("/dev/"), "{s}");
    }
}
