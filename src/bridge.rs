//! JSON-lines client for the slfm bridge (C# / LibreMetaverse).
//! Protocol: one request per stdin line `{"op": "...", ...}`, one reply per stdout line.
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

pub fn localappdata() -> PathBuf {
    PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_else(|_| r"C:\Users\Public".into()))
}

pub fn creds_dir() -> PathBuf {
    localappdata().join("hermes").join("slfm")
}

pub fn default_creds() -> PathBuf {
    match std::env::var("SLFM_CREDS") {
        Ok(p) if !p.trim().is_empty() => PathBuf::from(p),
        _ => creds_dir().join("default.json"),
    }
}

pub fn default_dll() -> PathBuf {
    creds_dir().join("bin").join("bridge").join("Bridge.dll")
}

fn dotnet_exe() -> PathBuf {
    localappdata().join("Microsoft").join("dotnet").join("dotnet.exe")
}

pub struct Bridge {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub ready: Value,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl Bridge {
    /// Starts the bridge and waits for the login reply (ready). Login can take up to 60 s.
    pub fn start(creds: &Path, dll: &Path) -> Result<Bridge, String> {
        if !creds.exists() {
            return Err(format!(
                "credentials file not found: {}\n  create it with: python tools/slfm_creds.py --user \"First Last\"",
                creds.display()
            ));
        }
        if !dll.exists() {
            return Err(format!("bridge DLL not found: {}", dll.display()));
        }
        let dotnet_root = localappdata().join("Microsoft").join("dotnet");
        let mut exe = dotnet_exe();
        if !exe.exists() {
            exe = PathBuf::from("dotnet");
        }
        let path_old = std::env::var("PATH").unwrap_or_default();
        let mut cmd = Command::new(&exe);
        cmd.arg(dll).arg("--creds").arg(creds);
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.env("DOTNET_ROOT", &dotnet_root);
        cmd.env("PATH", format!("{};{}", dotnet_root.display(), path_old));
        cmd.env("DOTNET_CLI_TELEMETRY_OPTOUT", "1");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start bridge ({}): {e}", exe.display()))?;
        let stdin = child.stdin.take().ok_or("could not take bridge stdin")?;
        let stdout = child.stdout.take().ok_or("could not take bridge stdout")?;
        let stderr = child.stderr.take().ok_or("could not take bridge stderr")?;
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        {
            let tail = Arc::clone(&stderr_tail);
            thread::spawn(move || {
                let r = BufReader::new(stderr);
                for line in r.lines().map_while(Result::ok) {
                    let mut t = tail.lock().unwrap();
                    t.push_back(line);
                    while t.len() > 40 {
                        t.pop_front();
                    }
                }
            });
        }
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        let n = stdout.read_line(&mut line).map_err(|e| format!("could not read bridge: {e}"))?;
        if n == 0 {
            let tail = stderr_tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join(" | ");
            return Err(format!("bridge exited without replying. stderr: {tail}"));
        }
        let ready: Value = serde_json::from_str(line.trim())
            .map_err(|e| format!("bridge first line is not JSON: {e}: {line:?}"))?;
        if ready.get("ready").and_then(Value::as_bool) != Some(true) {
            let msg = ready
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string();
            let _ = child.kill();
            return Err(msg);
        }
        Ok(Bridge { child, stdin, stdout, ready, stderr_tail })
    }

    fn stderr_text(&self) -> String {
        let t = self.stderr_tail.lock().unwrap();
        t.iter().rev().take(4).cloned().collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ")
    }

    pub fn call(&mut self, op: &str, params: Value) -> Result<Value, String> {
        let mut req = serde_json::Map::new();
        req.insert("op".to_string(), Value::String(op.to_string()));
        if let Value::Object(m) = params {
            for (k, v) in m {
                req.insert(k, v);
            }
        }
        let line = serde_json::to_string(&Value::Object(req)).map_err(|e| e.to_string())?;
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.write_all(b"\n"))
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("could not write to bridge: {e}"))?;
        let mut buf = String::new();
        let n = self
            .stdout
            .read_line(&mut buf)
            .map_err(|e| format!("could not read bridge: {e}"))?;
        if n == 0 {
            return Err(format!("bridge closed (stderr: {})", self.stderr_text()));
        }
        serde_json::from_str(buf.trim()).map_err(|e| format!("malformed response: {e}: {}", buf.chars().take(160).collect::<String>()))
    }

    pub fn close(&mut self) {
        let _ = self.call("quit", Value::Null);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ------------------------------------------------------------------ GUI background worker

pub enum Cmd {
    Call { op: String, params: Value },
    Stop,
}

pub enum Ev {
    Ready(Result<Value, String>),
    Resp { op: String, result: Result<Value, String> },
    Stopped,
}

/// Opens the bridge on its own thread, logs in, then processes calls one at a time.
pub fn spawn_worker(creds: PathBuf, dll: PathBuf, ev_tx: Sender<Ev>, cmd_rx: Receiver<Cmd>) {
    thread::spawn(move || {
        match Bridge::start(&creds, &dll) {
            Ok(mut b) => {
                let ready = b.ready.clone();
                if ev_tx.send(Ev::Ready(Ok(ready))).is_err() {
                    b.close();
                    return;
                }
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        Cmd::Call { op, params } => {
                            let result = b.call(&op, params);
                            if ev_tx.send(Ev::Resp { op, result }).is_err() {
                                break;
                            }
                        }
                        Cmd::Stop => break,
                    }
                }
                b.close();
            }
            Err(e) => {
                let _ = ev_tx.send(Ev::Ready(Err(e)));
            }
        }
        let _ = ev_tx.send(Ev::Stopped);
    });
}
