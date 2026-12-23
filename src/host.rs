//! What a machine offers: its architecture and folders ([`probe`]), its USB
//! devices and serial ports ([`scan`]), and a readable report of what may
//! stand in the way ([`check`]).

use crate::ssh;
use std::process::{Command, Stdio};

/// `sh -c PROBE_SH tether <program>...`: one line
/// `tether|arch|exec dir|write dir[|name=path]...`. The exec dir is the first
/// tmpfs-like folder where a copied program runs (noexec mounts and
/// fapolicyd say no), the write dir the first writable one; the programs
/// given are looked up in the remote `$PATH`.
const PROBE_SH: &str = r#"a=$(uname -m)
x=
w=
for b in "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" /dev/shm /tmp "$HOME"; do
  [ -d "$b" ] && [ -w "$b" ] || continue
  [ -n "$w" ] || w=$b
  d=$(mktemp -d "$b/.tether.XXXXXX" 2>/dev/null) || continue
  if cp /bin/true "$d/t" 2>/dev/null && "$d/t" 2>/dev/null; then x=$b; fi
  rm -rf "$d"
  [ -n "$x" ] && break
done
f=
for p in "$@"; do
  q=$(command -v "$p" 2>/dev/null) && f="$f|$p=$q"
done
echo "tether|$a|$x|$w$f""#;

/// The report of `tether check`.
const CHECK_SH: &str = r#"echo "user $(id -un) on $(uname -n): $(uname -sm)"
[ -r /etc/os-release ] && . /etc/os-release && echo "${PRETTY_NAME:-}"
echo "groups: $(id -Gn)"
for b in "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" /dev/shm /tmp; do
  [ -d "$b" ] && { findmnt -no OPTIONS -T "$b" 2>/dev/null | grep -qw noexec && echo "$b: noexec" || echo "$b: programs can run"; }
done
command -v systemctl >/dev/null && { f=$(systemctl is-active fapolicyd 2>/dev/null); echo "fapolicyd: ${f:-unknown}"; }
command -v getenforce >/dev/null && echo "SELinux: $(getenforce)"
acc() { [ -r "$1" ] && [ -w "$1" ] && echo "read/write OK" || echo "NO ACCESS for $(id -un)"; }
echo "serial ports:"
n=0
for t in /dev/ttyACM* /dev/ttyUSB*; do
  [ -c "$t" ] || continue
  n=1
  echo "  $t $(ls -l "$t" | cut -d" " -f1,3,4): $(acc "$t")"
done
[ "$n" = 1 ] || echo "  none"
echo "USB devices (hubs left out):"
for d in /sys/bus/usb/devices/*; do
  [ -f "$d/idVendor" ] || continue
  [ "$(cat "$d/bDeviceClass" 2>/dev/null)" = 09 ] && continue
  u=/dev/bus/usb/$(printf %03d "$(cat "$d/busnum")")/$(printf %03d "$(cat "$d/devnum")")
  t=
  for x in "$d"/*/tty/tty* "$d"/*/ttyUSB*; do
    [ -e "$x" ] && t="$t ${x##*/}"
  done
  echo "  $(cat "$d/idVendor"):$(cat "$d/idProduct") $(cat "$d/product" 2>/dev/null): $u $(ls -l "$u" 2>/dev/null | cut -d" " -f1,3,4): $(acc "$u")${t:+ (serial:$t)}"
done
id -Gn | grep -qw dialout || echo "note: $(id -un) is not in the dialout group (serial ports): sudo usermod -aG dialout $(id -un), then log in again (tether disconnect)"
true"#;

/// `usb|VID:PID|product|ok|serial|/dev/bus/usb/B/D` for every USB device but
/// hubs, `tty|/dev/x|VID:PID|product|ok|serial` for every USB serial port.
const SCAN_SH: &str = r#"acc() { [ -r "$1" ] && [ -w "$1" ] && echo ok || echo no; }
for d in /sys/bus/usb/devices/*; do
  [ -f "$d/idVendor" ] || continue
  [ "$(cat "$d/bDeviceClass" 2>/dev/null)" = 09 ] && continue
  u=/dev/bus/usb/$(printf %03d "$(cat "$d/busnum")")/$(printf %03d "$(cat "$d/devnum")")
  echo "usb|$(cat "$d/idVendor"):$(cat "$d/idProduct")|$(cat "$d/product" 2>/dev/null)|$(acc "$u")|$(cat "$d/serial" 2>/dev/null)|$u"
done
for t in /sys/class/tty/ttyACM* /sys/class/tty/ttyUSB*; do
  [ -e "$t/device" ] || continue
  x=$(readlink -f "$t/device")
  for k in 1 2 3 4; do
    if [ -f "$x/idVendor" ]; then
      echo "tty|/dev/${t##*/}|$(cat "$x/idVendor"):$(cat "$x/idProduct")|$(cat "$x/product" 2>/dev/null)|$(acc "/dev/${t##*/}")|$(cat "$x/serial" 2>/dev/null)"
      break
    fi
    x=${x%/*}
  done
done
true"#;

/// What the remote machine offers.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Info {
    /// `uname -m`: x86_64, aarch64, ...
    pub arch: String,
    /// a folder where an uploaded program may run (empty: none)
    pub exec: String,
    /// a writable folder (empty: none)
    pub write: String,
    /// the programs asked for that the machine has: (name, path)
    pub programs: Vec<(String, String)>,
}

impl Info {
    /// The remote path of a program asked for in [`probe`].
    pub fn program(&self, name: &str) -> Option<&str> {
        self.programs.iter().find(|(n, _)| n == name).map(|(_, p)| p.as_str())
    }
}

pub fn parse_probe(out: &str) -> Option<Info> {
    // the last such line: a login script may print before it
    let l = out.lines().rev().find(|l| l.starts_with("tether|"))?;
    let f: Vec<&str> = l.trim_end().split('|').collect();
    let programs = f.iter().skip(4).filter_map(|p| p.split_once('=')).map(|(n, p)| (n.to_string(), p.to_string())).collect();
    Some(Info { arch: f.get(1)?.to_string(), exec: f.get(2)?.to_string(), write: f.get(3)?.to_string(), programs })
}

/// What host offers; `programs` are looked up in its `$PATH`.
pub fn probe(host: &str, programs: &[&str]) -> Result<Info, String> {
    ssh::connect(host)?;
    let args: Vec<String> = programs.iter().map(|p| p.to_string()).collect();
    let text = ssh::output(host, PROBE_SH, &args)?;
    parse_probe(&text).ok_or_else(|| format!("ssh {host}: no answer from sh: {}", text.trim()))
}

/// The report on host (user, groups, tmpfs, SELinux, ports and their
/// access), printed on stdout; the exit code of the remote script.
pub fn check(host: &str) -> Result<i32, String> {
    ssh::connect(host)?;
    let st = ssh::command(host).arg(ssh::script(CHECK_SH, &[])?).stdin(Stdio::null()).status().map_err(|e| format!("ssh: {e}"))?;
    Ok(st.code().unwrap_or(1))
}

/// A device found by [`scan`].
#[derive(Clone, Debug, PartialEq)]
pub enum Found {
    /// a USB device (hubs left out): VID:PID, product, accessible, serial
    /// number, its node (/dev/bus/usb/BBB/DDD: what libusb opens)
    Usb { id: String, product: String, ok: bool, serial: String, node: String },
    /// a serial port: /dev path, VID:PID, product, accessible, USB serial number
    Tty { dev: String, id: String, product: String, ok: bool, serial: String },
}

impl Found {
    pub fn id(&self) -> &str {
        match self {
            Found::Usb { id, .. } | Found::Tty { id, .. } => id,
        }
    }
    pub fn vendor(&self) -> &str {
        self.id().split(':').next().unwrap_or("")
    }
    /// The port as [`crate::serial`] takes it: `usb:VID:PID[:SERIAL]`, which
    /// survives the device coming back as another tty.
    pub fn usb_port(&self) -> String {
        match self {
            Found::Usb { id, serial, .. } | Found::Tty { id, serial, .. } if !serial.is_empty() && !serial.contains(['\'', '\\', ' ']) => format!("usb:{id}:{serial}"),
            f => format!("usb:{}", f.id()),
        }
    }
}

pub fn parse_scan(out: &str) -> Vec<Found> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.trim_end().split('|').collect();
            let s = |i: usize| f.get(i).map(|s| s.to_string()).unwrap_or_default();
            match f.first() {
                Some(&"usb") if f.len() >= 4 => Some(Found::Usb { id: s(1), product: s(2), ok: s(3) == "ok", serial: s(4), node: s(5) }),
                Some(&"tty") if f.len() >= 5 => Some(Found::Tty { dev: s(1), id: s(2), product: s(3), ok: s(4) == "ok", serial: s(5) }),
                _ => None,
            }
        })
        .collect()
}

/// The USB devices and serial ports of this machine (None) or of host.
pub fn scan(host: Option<&str>) -> Result<Vec<Found>, String> {
    let text = match host {
        None => {
            let out = Command::new("sh").arg("-c").arg(SCAN_SH).stdin(Stdio::null()).output().map_err(|e| format!("sh: {e}"))?;
            String::from_utf8_lossy(&out.stdout).to_string()
        }
        Some(h) => {
            ssh::connect(h)?;
            ssh::output(h, SCAN_SH, &[])?
        }
    };
    Ok(parse_scan(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_survive_single_quotes() {
        for s in [PROBE_SH, CHECK_SH, SCAN_SH] {
            assert!(!s.contains(['\'', '\\']), "{s}");
        }
    }

    #[test]
    fn probe_line_after_login_noise() {
        let i = parse_probe("Welcome!\ntether|x86_64|/run/user/1000|/run/user/1000\n").unwrap();
        assert_eq!(i, Info { arch: "x86_64".into(), exec: "/run/user/1000".into(), write: "/run/user/1000".into(), programs: vec![] });
        let i = parse_probe("tether|aarch64||/tmp|openocd=/usr/bin/openocd").unwrap();
        assert_eq!(i.program("openocd"), Some("/usr/bin/openocd"));
        assert_eq!(i.program("other"), None);
        assert!(parse_probe("nothing").is_none());
    }

    #[test]
    fn scan_lines() {
        let f = parse_scan("usb|0403:6010|Dual RS232-HS|ok||/dev/bus/usb/001/004\ntty|/dev/ttyACM0|1234:5678|Some board|no|A1B2C3D4E5F6\ntty|/dev/ttyACM2|1234:5678|Some board|ok|\nnoise\n");
        assert_eq!(f, vec![
            Found::Usb { id: "0403:6010".into(), product: "Dual RS232-HS".into(), ok: true, serial: String::new(), node: "/dev/bus/usb/001/004".into() },
            Found::Tty { dev: "/dev/ttyACM0".into(), id: "1234:5678".into(), product: "Some board".into(), ok: false, serial: "A1B2C3D4E5F6".into() },
            Found::Tty { dev: "/dev/ttyACM2".into(), id: "1234:5678".into(), product: "Some board".into(), ok: true, serial: String::new() },
        ]);
        assert_eq!(f[0].vendor(), "0403");
        assert_eq!(f[1].usb_port(), "usb:1234:5678:A1B2C3D4E5F6");
        assert_eq!(f[2].usb_port(), "usb:1234:5678");
    }
}
