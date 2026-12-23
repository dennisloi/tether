//! The system `ssh`: one master connection per host (`ControlPersist`, its
//! socket in `$XDG_RUNTIME_DIR`, or in a private `tether-<uid>` folder of the
//! temporary one), no prompts (`BatchMode`). A host that needs
//! a password or a passphrase is opened once in a terminal
//! ([`master_hint`], `tether login <host>`); every later command goes through
//! that connection. `$TETHER_SSH_OPTS` adds options (`-F <config>`, `-i <key>`).
//!
//! The remote scripts go through the login shell of the remote user as one
//! single-quoted `sh -c` argument ([`script`]): they hold no `'` or `\`, and
//! the arguments are checked the same way (bash, zsh and fish agree on those).

use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// How long an unused master connection stays open.
pub const PERSIST: &str = "600";

extern "C" {
    fn geteuid() -> u32;
}

/// `$XDG_RUNTIME_DIR`, else `tether-<uid>` in the temporary folder. That one
/// is shared: the folder must be ours alone, or another user could wait there
/// with a socket of their own.
fn runtime_dir() -> Result<PathBuf, String> {
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()) {
        return Ok(d);
    }
    // SAFETY: no arguments, cannot fail
    let uid = unsafe { geteuid() };
    let d = std::env::temp_dir().join(format!("tether-{uid}"));
    private_dir(&d, uid)?;
    Ok(d)
}

/// Create `d` for uid alone, or check that it is so already (not a link).
fn private_dir(d: &Path, uid: u32) -> Result<(), String> {
    match std::fs::DirBuilder::new().mode(0o700).create(d) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(format!("{}: {e}", d.display())),
        _ => {}
    }
    let m = std::fs::symlink_metadata(d).map_err(|e| format!("{}: {e}", d.display()))?;
    if m.is_dir() && m.uid() == uid && m.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(format!("{}: not a private folder of this user (0700): remove it, or set XDG_RUNTIME_DIR", d.display()))
    }
}

/// The master connection's socket (`%C`: a hash of the destination); `none`
/// (ssh: no shared connection) without a safe folder for it, which
/// [`connect`] and [`login`] report.
pub fn control_path() -> String {
    runtime_dir().map(|d| d.join("tether-ssh-%C").display().to_string()).unwrap_or_else(|_| "none".into())
}

/// `ssh` with `$TETHER_SSH_OPTS`.
fn base() -> Command {
    let mut c = Command::new("ssh");
    if let Ok(o) = std::env::var("TETHER_SSH_OPTS") {
        c.args(o.split_whitespace());
    }
    c
}

/// An ssh destination (`host`, `user@host`, a `~/.ssh/config` alias), not an option.
pub fn check_host(host: &str) -> Result<(), String> {
    if host.is_empty() || host.starts_with('-') || host.contains(char::is_whitespace) {
        return Err(format!("{host:?}: not an ssh destination"));
    }
    Ok(())
}

/// `ssh <options> <host>`, through the master connection when there is one
/// (call [`connect`] first). Add the remote command ([`script`]).
pub fn command(host: &str) -> Command {
    let mut c = base();
    c.args(["-o", "BatchMode=yes", "-o", "ControlMaster=no", "-o", "ServerAliveInterval=10", "-o", "ServerAliveCountMax=3", "-C", "-o"])
        .arg(format!("ControlPath={}", control_path()))
        .arg(host);
    c
}

/// The command that opens the master connection in a terminal (with prompts).
pub fn master_hint(host: &str) -> String {
    format!("ssh -o ControlMaster=yes -o ControlPersist={PERSIST} -o ControlPath={} -fN {host}", control_path())
}

/// Open the master connection here, in the terminal: prompts are answered.
pub fn login(host: &str) -> Result<(), String> {
    check_host(host)?;
    runtime_dir()?;
    let st = base()
        .args(["-o", "ControlMaster=yes", "-o", &format!("ControlPersist={PERSIST}"), "-o", &format!("ControlPath={}", control_path()), "-fN", host])
        .status()
        .map_err(|e| format!("ssh: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("ssh {host}: {st}"))
    }
}

/// Whether a master connection to host is open.
pub fn is_connected(host: &str) -> bool {
    check_host(host).is_ok()
        && base()
            .args(["-o", &format!("ControlPath={}", control_path()), "-O", "check", host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
}

/// Close the master connection (a new login: new groups, say).
pub fn disconnect(host: &str) -> bool {
    check_host(host).is_ok()
        && base()
            .args(["-o", &format!("ControlPath={}", control_path()), "-O", "exit", host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
}

/// The master connection to host, opened if needed (no prompts: a key in
/// ssh-agent, or the connection opened once with [`login`]).
pub fn connect(host: &str) -> Result<(), String> {
    check_host(host)?;
    let dir = runtime_dir()?;
    if is_connected(host) {
        return Ok(());
    }
    // -f: ssh goes to the background after logging in; its stderr goes to a
    // file, or the background master would hold the caller's pipe open
    let log = dir.join(format!("tether-ssh-{}.log", std::process::id()));
    let err = std::fs::File::create(&log).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
    let st = base()
        .args(["-o", "BatchMode=yes", "-o", "ControlMaster=yes", "-o", &format!("ControlPersist={PERSIST}"), "-o", "ConnectTimeout=15"])
        .args(["-o", &format!("ControlPath={}", control_path()), "-fN", host])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err)
        .status()
        .map_err(|e| format!("ssh: {e}"))?;
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    if st.success() {
        return Ok(());
    }
    let hint = if text.contains("Permission denied") || text.contains("passphrase") || text.contains("Host key verification") {
        format!("\nno prompt can be answered here: load the key in ssh-agent, or open the connection once in a terminal:\n  tether login {host}\n  (or: {})", master_hint(host))
    } else {
        String::new()
    };
    Err(format!("ssh {host}: {}{hint}", text.trim()))
}

/// A script and its arguments as the one remote command of ssh:
/// `sh -c '<script>' tether <args>`.
pub fn script(script: &str, args: &[String]) -> Result<String, String> {
    debug_assert!(!script.contains(['\'', '\\']), "remote script with ' or \\");
    let mut s = format!("sh -c '{script}' tether");
    for a in args {
        if a.contains(['\'', '\\', '\n']) {
            return Err(format!("{a}: ' \\ or a line break cannot go to the remote machine"));
        }
        s.push(' ');
        if !a.is_empty() && a.chars().all(|c| c.is_alphanumeric() || "/._-+=:,@%".contains(c)) {
            s.push_str(a);
        } else {
            s.push_str(&format!("'{a}'"));
        }
    }
    Ok(s)
}

/// The output of a script there (stdout; stderr included in the error).
pub(crate) fn output(host: &str, sh: &str, args: &[String]) -> Result<String, String> {
    let out = command(host).arg(script(sh, args)?).stdin(Stdio::null()).output().map_err(|e| format!("ssh: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() && text.trim().is_empty() {
        return Err(format!("ssh {host}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_checked() {
        let c = script("echo $1", &["a b".into(), "/dev/ttyACM0".into(), "usb:0403:6010".into()]).unwrap();
        assert_eq!(c, "sh -c 'echo $1' tether 'a b' /dev/ttyACM0 usb:0403:6010");
        assert!(script("x", &["it's".into()]).is_err());
        assert!(script("x", &["a\nb".into()]).is_err());
        assert_eq!(script("x", &[String::new()]).unwrap(), "sh -c 'x' tether ''");
    }

    #[test]
    fn the_socket_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let uid = unsafe { geteuid() };
        let top = std::env::temp_dir().join(format!("tether-priv-{}", std::process::id()));
        std::fs::create_dir_all(&top).unwrap();
        let d = top.join("d");
        assert!(private_dir(&d, uid).is_ok(), "created");
        assert!(private_dir(&d, uid).is_ok(), "used again");
        assert!(private_dir(&d, uid + 1).is_err(), "of someone else");
        std::os::unix::fs::symlink(&d, top.join("link")).unwrap();
        assert!(private_dir(&top.join("link"), uid).is_err(), "a link");
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_dir(&d, uid).is_err(), "open to others");
        std::fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn hosts_are_not_options() {
        assert!(check_host("-oProxyCommand=x").is_err());
        assert!(check_host("a b").is_err());
        assert!(check_host("").is_err());
        assert!(check_host("user@lab-pc").is_ok());
    }
}
