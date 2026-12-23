use std::path::PathBuf;
use std::process::Command;
use tether::{host, serial, ssh, Found, Job};

const USAGE: &str = "tether: serial ports and USB cables of another machine, over ssh

usage:
  tether login <host>          open the ssh connection here (prompts answered);
                               later commands reuse it without prompts
  tether disconnect <host>     close it (a new login: new groups)
  tether info <host> [prog...] architecture, folders, and where the programs are
  tether check <host>          what stands in the way: groups, noexec, SELinux,
                               ports and their access
  tether scan [host]           USB devices and serial ports (here without host)

  tether serial <host> <port> [-b baud] [--] <command...>
        run <command> here with $TETHER_PORT a local pty relayed to <port>
        there (an argument {} is replaced by the pty too)
  tether pty <host> <port> [-b baud]
        relay <port> there to a local pty, print its path, hold until Ctrl-C
        <port>: /dev/ttyX, or usb:VID:PID[:SERIAL] (followed across reboots)

  tether run <host> [-i] [-d dir] [--] <command|@program> [arg|@file...]
        run a command there in a fresh folder, removed when it ends;
        @path: a local file, uploaded first (the first word: as a program);
        {arch} in an @path: the machine's architecture (tool-{arch});
        @@x: a literal @x. -i: this stdin goes to the command (else the
        command is stopped when tether ends). -d: the folder to use

environment: TETHER_SSH_OPTS  more ssh options (-F <config>, -i <key>)";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match cli(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tether: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn need<'a>(args: &'a [String], i: usize, what: &str) -> Result<&'a str, String> {
    args.get(i).map(String::as_str).ok_or_else(|| format!("{what} missing\n\n{USAGE}"))
}

/// `-b baud` / `-i` / `-d dir` before the command (or `--`); the rest.
fn options<'a>(args: &'a [String], with_value: &[&str], flags: &[&str]) -> Result<(Vec<(String, String)>, &'a [String]), String> {
    let mut o = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return Ok((o, &args[i + 1..]));
        } else if with_value.contains(&a) {
            let v = args.get(i + 1).ok_or_else(|| format!("{a}: a value is missing"))?;
            o.push((a.to_string(), v.clone()));
            i += 2;
        } else if flags.contains(&a) {
            o.push((a.to_string(), String::new()));
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            return Err(format!("{a}: unknown option\n\n{USAGE}"));
        } else {
            break;
        }
    }
    Ok((o, &args[i..]))
}

fn opt<'a>(o: &'a [(String, String)], k: &str) -> Option<&'a str> {
    o.iter().rev().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

fn cli(args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first() else {
        println!("{USAGE}");
        return Ok(2);
    };
    match sub.as_str() {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(0)
        }
        "-V" | "--version" => {
            println!("tether {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        "login" => {
            let h = need(args, 1, "host")?;
            ssh::login(h)?;
            println!("ssh {h}: connected (master socket {})", ssh::control_path());
            Ok(0)
        }
        "connect" => {
            let h = need(args, 1, "host")?;
            ssh::connect(h)?;
            println!("ssh {h}: connected (master socket {})", ssh::control_path());
            Ok(0)
        }
        "disconnect" => {
            let h = need(args, 1, "host")?;
            Ok(if ssh::disconnect(h) {
                println!("ssh {h}: disconnected");
                0
            } else {
                println!("ssh {h}: no connection open");
                1
            })
        }
        "info" => {
            let h = need(args, 1, "host")?;
            let progs: Vec<&str> = args[2..].iter().map(String::as_str).collect();
            let i = host::probe(h, &progs)?;
            println!("architecture: {}", i.arch);
            println!("folder for programs: {}", if i.exec.is_empty() { "NONE (every tmpfs is noexec)" } else { &i.exec });
            println!("folder for files: {}", if i.write.is_empty() { "NONE" } else { &i.write });
            for p in progs {
                println!("{p}: {}", i.program(p).unwrap_or("not found"));
            }
            Ok(0)
        }
        "check" => {
            let h = need(args, 1, "host")?;
            ssh::connect(h)?;
            println!("ssh {h}: connected (master socket {})", ssh::control_path());
            host::check(h)
        }
        "scan" => {
            let h = args.get(1).map(String::as_str);
            for f in host::scan(h)? {
                let ok = |ok: bool| if ok { "" } else { "  NO ACCESS" };
                match &f {
                    Found::Usb { id, product, ok: a, serial, node } => {
                        println!("usb  {id}  {product}{}  {node}{}", if serial.is_empty() { String::new() } else { format!("  serial {serial}") }, ok(*a))
                    }
                    Found::Tty { dev, id, product, ok: a, .. } => println!("tty  {dev}  {id}  {product}  port {}{}", f.usb_port(), ok(*a)),
                }
            }
            Ok(0)
        }
        "serial" => {
            let h = need(args, 1, "host")?;
            let port = need(args, 2, "port")?;
            let (o, cmd) = options(&args[3..], &["-b"], &[])?;
            let Some((prog, rest)) = cmd.split_first() else {
                return Err(format!("a command is missing\n\n{USAGE}"));
            };
            let baud = opt(&o, "-b").unwrap_or(serial::DEFAULT_BAUD);
            // {} is the pty: known once the relay is up, so through a shell
            let mut c = if cmd.iter().any(|a| a == "{}") {
                let mut c = Command::new("sh");
                let script = (0..cmd.len()).map(|k| if cmd[k] == "{}" { "\"$TETHER_PORT\"".to_string() } else { format!("\"${}\"", k + 1) }).collect::<Vec<_>>().join(" ");
                c.arg("-c").arg(format!("exec {script}")).arg("tether").args(cmd);
                c
            } else {
                let mut c = Command::new(prog);
                c.args(rest);
                c
            };
            serial::run(h, port, baud, &mut c, "TETHER_PORT")
        }
        "pty" => {
            let h = need(args, 1, "host")?;
            let port = need(args, 2, "port")?;
            let (o, _) = options(&args[3..], &["-b"], &[])?;
            let mut r = serial::relay(h, port, opt(&o, "-b").unwrap_or(serial::DEFAULT_BAUD))?;
            println!("{}", r.pty);
            let s = r.wait();
            eprintln!("tether: the relay ended{}", s.map(|s| format!(" ({s})")).unwrap_or_default());
            Ok(1)
        }
        "run" => {
            let h = need(args, 1, "host")?;
            let (o, cmd) = options(&args[2..], &["-d"], &["-i"])?;
            if cmd.is_empty() {
                return Err(format!("a command is missing\n\n{USAGE}"));
            }
            let program = cmd[0].starts_with('@') && !cmd[0].starts_with("@@");
            let needs_arch = cmd.iter().any(|a| a.starts_with('@') && a.contains("{arch}"));
            let (base, arch) = match opt(&o, "-d") {
                Some(d) if !needs_arch => (d.to_string(), String::new()),
                d => {
                    let i = host::probe(h, &[])?;
                    let base = match d {
                        Some(d) => d.to_string(),
                        None if program => {
                            if i.exec.is_empty() {
                                return Err(format!("{h}: no folder there allows running a program (noexec tmpfs): tether check {h}"));
                            }
                            i.exec.clone()
                        }
                        None => i.write.clone(),
                    };
                    (base, i.arch)
                }
            };
            let mut job = Job::new(h, &base);
            for (k, a) in cmd.iter().enumerate() {
                if let Some(lit) = a.strip_prefix("@@") {
                    job.arg(format!("@{lit}"));
                } else if let Some(p) = a.strip_prefix('@') {
                    let p = PathBuf::from(p.replace("{arch}", &arch));
                    if !p.is_file() {
                        return Err(format!("{}: no such file", p.display()));
                    }
                    let there = if k == 0 { job.program(&p) } else { job.file(&p) };
                    job.arg(there);
                } else {
                    job.arg(a.clone());
                }
            }
            if opt(&o, "-i").is_some() {
                job.run_interactive()
            } else {
                job.run()
            }
        }
        other => Err(format!("{other}: unknown command\n\n{USAGE}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_stop_at_the_command() {
        let a: Vec<String> = ["-b", "9600", "--", "-x", "y"].iter().map(|s| s.to_string()).collect();
        let (o, rest) = options(&a, &["-b"], &[]).unwrap();
        assert_eq!(opt(&o, "-b"), Some("9600"));
        assert_eq!(rest, ["-x", "y"]);
        let a: Vec<String> = ["-i", "./x", "-c"].iter().map(|s| s.to_string()).collect();
        let (o, rest) = options(&a, &["-d"], &["-i"]).unwrap();
        assert_eq!(opt(&o, "-i"), Some(""));
        assert_eq!(rest, ["./x", "-c"]);
        assert!(options(&["-q".to_string()], &[], &[]).is_err());
    }
}
