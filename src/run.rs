//! A command on the remote machine among files uploaded for it: a fresh
//! `mktemp -d` folder, the files written into it from ssh's stdin, the
//! command run there, the folder removed when it ends — also when it is
//! stopped, as the remote side watches its stdin and the end of the local
//! side closes it.
//!
//! ```no_run
//! let info = tether::host::probe("lab-pc", &[]).unwrap();
//! let mut job = tether::Job::new("lab-pc", &info.exec);
//! let prog = job.program("dist/openFPGALoader-x86_64");
//! let bit = job.file("impl1/top.bit");
//! job.args([prog, "-c".into(), "ft2232".into(), bit]);
//! let code = job.run().unwrap();
//! ```

use crate::ssh;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};

/// `sh -c RUN_SH tether <w|i> <base> <n> (<name> <size> <x|->)... <command...>`:
/// the n files of stdin into a fresh folder of base (`x`: executable), the
/// command run in it, the folder removed. `w`: the command is killed when
/// stdin closes (the local side is gone); `i`: it gets the rest of stdin
/// (and stops by itself when it closes).
const RUN_SH: &str = r#"M=$1
B=$2
n=$3
shift 3
d=$(mktemp -d "$B/.tether.XXXXXX") || exit 120
clean() { cd /; rm -rf "$d"; }
trap clean EXIT
trap "exit 129" HUP INT TERM
cd "$d" || exit 120
i=0
while [ "$i" -lt "$n" ]; do
  head -c "$2" > "$1" || exit 121
  [ "$(wc -c < "$1")" -eq "$2" ] || { echo "tether: the upload of $1 was cut short" >&2; exit 121; }
  [ "$3" = x ] && chmod 700 "$1"
  shift 3
  i=$((i+1))
done
exec 3<&0
if [ "$M" = i ]; then
  "$@" <&3 &
  p=$!
  wait $p
  exit $?
fi
"$@" &
p=$!
{ cat <&3 >/dev/null 2>&1; kill $p 2>/dev/null; } >/dev/null 2>&1 &
w=$!
wait $p
s=$?
kill $w 2>/dev/null
exit $s"#;

#[derive(Clone, Debug, PartialEq)]
struct Upload {
    local: PathBuf,
    name: String,
    exec: bool,
}

/// The name of the k-th upload there: its number, and the file's extension
/// (tools tell a .bit from a .bin by it); a program has none.
fn remote_name(k: usize, f: &Path, exec: bool) -> String {
    let ext = f.extension().map(|e| e.to_string_lossy().to_string()).filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    match ext {
        Some(e) if !exec => format!("{k}.{e}"),
        _ => k.to_string(),
    }
}

/// A command to run on host, in a fresh folder of `base` (an [`Info`]
/// folder: `exec` when a program is uploaded, else `write`), with the files
/// it needs.
///
/// [`Info`]: crate::Info
#[derive(Clone, Debug)]
pub struct Job {
    host: String,
    base: String,
    uploads: Vec<Upload>,
    cmd: Vec<String>,
}

/// A started [`Job`] ([`Job::spawn`]): bytes sent on `input` go to the
/// command's stdin once the files are up; dropping it closes that stdin.
pub struct Running {
    pub child: Child,
    pub input: Sender<Vec<u8>>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
}

impl Job {
    pub fn new(host: &str, base: &str) -> Job {
        Job { host: host.to_string(), base: base.to_string(), uploads: Vec::new(), cmd: Vec::new() }
    }

    fn add(&mut self, local: &Path, exec: bool) -> String {
        let name = remote_name(self.uploads.len(), local, exec);
        self.uploads.push(Upload { local: local.to_path_buf(), name: name.clone(), exec });
        format!("./{name}")
    }

    /// Upload a program (made executable); its path there, for the command.
    pub fn program(&mut self, local: impl AsRef<Path>) -> String {
        self.add(local.as_ref(), true)
    }

    /// Upload a file; its path there (`./<k>.<ext>`), for the command.
    pub fn file(&mut self, local: impl AsRef<Path>) -> String {
        self.add(local.as_ref(), false)
    }

    pub fn arg(&mut self, a: impl Into<String>) -> &mut Job {
        self.cmd.push(a.into());
        self
    }

    pub fn args<I: IntoIterator<Item = S>, S: Into<String>>(&mut self, a: I) -> &mut Job {
        self.cmd.extend(a.into_iter().map(Into::into));
        self
    }

    /// The arguments of RUN_SH (the sizes read now).
    fn script_args(&self, mode: &str) -> Result<Vec<String>, String> {
        if self.cmd.is_empty() {
            return Err("no command to run".into());
        }
        if self.base.is_empty() {
            return Err(format!("{}: no folder to run in (no writable tmpfs, or every one is noexec)", self.host));
        }
        let mut args = vec![mode.to_string(), self.base.clone(), self.uploads.len().to_string()];
        for u in &self.uploads {
            args.push(u.name.clone());
            args.push(std::fs::metadata(&u.local).map_err(|e| format!("{}: {e}", u.local.display()))?.len().to_string());
            args.push(if u.exec { "x" } else { "-" }.to_string());
        }
        args.extend(self.cmd.iter().cloned());
        Ok(args)
    }

    fn start(&self, mode: &str, out: Stdio, err: Stdio) -> Result<(Child, Sender<Vec<u8>>), String> {
        ssh::connect(&self.host)?;
        let args = self.script_args(mode)?;
        let mut child = ssh::command(&self.host).arg(ssh::script(RUN_SH, &args)?).stdin(Stdio::piped()).stdout(out).stderr(err).spawn().map_err(|e| format!("ssh: {e}"))?;
        let mut stdin = child.stdin.take().unwrap();
        let files: Vec<PathBuf> = self.uploads.iter().map(|u| u.local.clone()).collect();
        let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = channel();
        std::thread::spawn(move || {
            for f in &files {
                let Ok(mut r) = std::fs::File::open(f) else { return };
                if std::io::copy(&mut r, &mut stdin).is_err() {
                    return;
                }
            }
            let _ = stdin.flush();
            // stdin stays open while the sender lives: its end is the
            // remote side's signal
            for b in rx {
                if stdin.write_all(&b).and_then(|_| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        Ok((child, tx))
    }

    /// Run it, its output on this stdout / stderr; the command is killed
    /// there when this process ends. Its exit code.
    pub fn run(&self) -> Result<i32, String> {
        let (mut child, input) = self.start("w", Stdio::inherit(), Stdio::inherit())?;
        let st = child.wait().map_err(|e| format!("ssh: {e}"));
        drop(input);
        Ok(st?.code().unwrap_or(1))
    }

    /// Start it: its stdin is `input` (after the uploads), its stdout and
    /// stderr are piped here.
    pub fn spawn(&self) -> Result<Running, String> {
        let (mut child, input) = self.start("i", Stdio::piped(), Stdio::piped())?;
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        Ok(Running { child, input, stdout, stderr })
    }

    /// Start it with this process's stdin, stdout and stderr; its exit code.
    pub fn run_interactive(&self) -> Result<i32, String> {
        let (mut child, input) = self.start("i", Stdio::inherit(), Stdio::inherit())?;
        let tx = input.clone();
        std::thread::spawn(move || {
            let mut b = [0u8; 4096];
            let mut i = std::io::stdin().lock();
            while let Ok(n) = std::io::Read::read(&mut i, &mut b) {
                if n == 0 || tx.send(b[..n].to_vec()).is_err() {
                    break;
                }
            }
            drop(tx);
        });
        drop(input);
        let st = child.wait().map_err(|e| format!("ssh: {e}"))?;
        Ok(st.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_survives_single_quotes() {
        assert!(!RUN_SH.contains(['\'', '\\']));
    }

    #[test]
    fn uploads_keep_the_extension() {
        let mut j = Job::new("h", "/run/user/1000");
        assert_eq!(j.program("/dist/openFPGALoader-v1.2.0-x86_64"), "./0");
        assert_eq!(j.file("/b/impl1/top_impl1.bit"), "./1.bit");
        assert_eq!(j.file("/b/x.BIN"), "./2.BIN");
        assert_eq!(j.file("/b/noext"), "./3");
        assert_eq!(j.program("/b/tool.py"), "./4");
    }

    #[test]
    fn script_arguments() {
        let d = std::env::temp_dir().join(format!("tether-run-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("a.bit");
        std::fs::write(&f, b"12345").unwrap();
        let mut j = Job::new("h", "/tmp");
        assert!(j.script_args("w").is_err(), "no command");
        let a = j.file(&f);
        j.args(["cat", &a]);
        assert_eq!(j.script_args("w").unwrap(), ["w", "/tmp", "1", "0.bit", "5", "-", "cat", "./0.bit"]);
        assert!(Job { base: String::new(), ..j.clone() }.script_args("w").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The script itself, run by the local sh as ssh would run it there.
    #[test]
    fn script_runs_and_cleans_up() {
        let base = std::env::temp_dir().join(format!("tether-sh-{}", std::process::id()));
        std::fs::create_dir_all(&base).unwrap();
        let b = base.display().to_string();
        let prog: &[u8] = b"#!/bin/sh\ncat $1";
        let n = prog.len().to_string();
        let args = ["i", &b, "2", "0", &n, "x", "1.txt", "3", "-", "./0", "./1.txt"];
        let mut c = std::process::Command::new("sh").arg("-c").arg(RUN_SH).arg("tether").args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut i = c.stdin.take().unwrap();
        i.write_all(prog).unwrap();
        i.write_all(b"abc").unwrap();
        drop(i);
        let out = c.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "abc");
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0, "the folder is removed");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// A base with a space in it: only the fresh folder is removed, not what
    /// the path would name when split at the space.
    #[test]
    fn cleanup_keeps_to_its_folder() {
        let top = std::env::temp_dir().join(format!("tether-sp-{}", std::process::id()));
        let (base, other) = (top.join("my dir"), top.join("my"));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("keep"), b"x").unwrap();
        let st = std::process::Command::new("sh").arg("-c").arg(RUN_SH).arg("tether").arg("i").arg(&base).args(["0", "true"]).stdin(Stdio::null()).status().unwrap();
        assert!(st.success());
        assert!(other.join("keep").is_file(), "a folder next to it is left alone");
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0, "the folder is removed");
        std::fs::remove_dir_all(&top).unwrap();
    }
}
