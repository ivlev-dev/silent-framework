use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

enum ServerEvent {
    Listening(String),
}

pub fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable(candidate))
}

pub fn read_rss_kb(pid: u32) -> Option<u64> {
    read_status_kb(pid, "VmRSS:")
}

pub fn read_rss_anon_kb(pid: u32) -> Option<u64> {
    read_status_kb(pid, "RssAnon:")
}

fn read_status_kb(pid: u32, field: &str) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix(field) {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

pub struct StartOptions<'a> {
    pub name: &'a str,
    pub binary: &'a Path,
    pub addr: &'a str,
    pub port: u16,
    pub workers: usize,
    pub pin: Option<&'a str>,
    pub taskset: Option<&'a Path>,
    pub log_path: &'a Path,
    pub run_index: usize,
    pub timeout: Duration,
}

pub struct ServerProcess {
    child: Child,
    address: String,
    pid: u32,
    rss_start_kb: Option<u64>,
    rss_peak_kb: Arc<AtomicU64>,
    rss_anon_start_kb: Option<u64>,
    rss_anon_peak_kb: Arc<AtomicU64>,
    sampling: Arc<AtomicBool>,
    sampler: Option<JoinHandle<()>>,
    readers: Vec<JoinHandle<()>>,
    stopped: bool,
}

fn open_log(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("cannot open log {}: {error}", path.display()))
}

fn spawn_log_reader<R>(
    reader: R,
    mut log: File,
    address_sender: mpsc::Sender<ServerEvent>,
    label: &str,
) -> Result<JoinHandle<()>, String>
where
    R: std::io::Read + Send + 'static,
{
    thread::Builder::new()
        .name(format!("bench-server-{label}"))
        .spawn(move || {
            let reader = BufReader::new(reader);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                let _ = writeln!(log, "{line}");
                if let Some(rest) = line.trim().strip_prefix("listening on ") {
                    let _ = address_sender.send(ServerEvent::Listening(rest.trim().to_string()));
                }
            }
            let _ = log.flush();
        })
        .map_err(|error| format!("cannot start {label} reader thread: {error}"))
}

fn stop_child(child: &mut Child, pid: u32) {
    let _ = signal(pid, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

impl ServerProcess {
    pub fn start(options: &StartOptions<'_>) -> Result<Self, String> {
        let mut log = open_log(options.log_path)?;
        let _ = writeln!(
            log,
            "\n===== run {}: {} ({}) =====",
            options.run_index,
            options.name,
            options.binary.display()
        );

        let mut command = match (options.pin, options.taskset) {
            (Some(cpus), Some(taskset)) => {
                let mut command = Command::new(taskset);
                command.arg("-c").arg(cpus).arg(options.binary);
                command
            }
            _ => Command::new(options.binary),
        };
        command
            .env("ADDR", options.addr)
            .env("PORT", options.port.to_string())
            .env("WORKERS", options.workers.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|error| {
            format!(
                "cannot start {} ({}): {error}",
                options.name,
                options.binary.display()
            )
        })?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (sender, receiver) = mpsc::channel();

        let mut readers: Vec<JoinHandle<()>> = Vec::new();
        if let Some(stdout) = stdout {
            let log_stdout = match log.try_clone() {
                Ok(log) => log,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("cannot clone server log: {error}"));
                }
            };
            match spawn_log_reader(stdout, log_stdout, sender.clone(), "stdout") {
                Ok(handle) => readers.push(handle),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }
        if let Some(stderr) = stderr {
            let log_stderr = match log.try_clone() {
                Ok(log) => log,
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("cannot clone server log: {error}"));
                }
            };
            match spawn_log_reader(stderr, log_stderr, sender, "stderr") {
                Ok(handle) => readers.push(handle),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }

        let deadline = Instant::now() + options.timeout;
        let address = loop {
            if let Ok(ServerEvent::Listening(value)) =
                receiver.recv_timeout(Duration::from_millis(20))
            {
                break value;
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    for handle in readers.drain(..) {
                        let _ = handle.join();
                    }
                    return Err(format!(
                        "{} exited before listening ({status})",
                        options.name
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    stop_child(&mut child, pid);
                    for handle in readers.drain(..) {
                        let _ = handle.join();
                    }
                    return Err(format!("cannot poll {}: {error}", options.name));
                }
            }
            if Instant::now() >= deadline {
                stop_child(&mut child, pid);
                for handle in readers.drain(..) {
                    let _ = handle.join();
                }
                return Err(format!(
                    "{} did not print `listening on ...` within {} ms",
                    options.name,
                    options.timeout.as_millis()
                ));
            }
        };

        let rss_start_kb = read_rss_kb(pid);
        let rss_peak_kb = Arc::new(AtomicU64::new(rss_start_kb.unwrap_or(0)));
        let rss_anon_start_kb = read_rss_anon_kb(pid);
        let rss_anon_peak_kb = Arc::new(AtomicU64::new(rss_anon_start_kb.unwrap_or(0)));
        let sampling = Arc::new(AtomicBool::new(true));
        let sampler_peak = Arc::clone(&rss_peak_kb);
        let sampler_anon_peak = Arc::clone(&rss_anon_peak_kb);
        let sampler_flag = Arc::clone(&sampling);
        let sampler = thread::Builder::new()
            .name("bench-server-rss".to_string())
            .spawn(move || {
                while sampler_flag.load(Ordering::Relaxed) {
                    if let Some(value) = read_rss_kb(pid) {
                        sampler_peak.fetch_max(value, Ordering::Relaxed);
                    }
                    if let Some(value) = read_rss_anon_kb(pid) {
                        sampler_anon_peak.fetch_max(value, Ordering::Relaxed);
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            })
            .ok();

        Ok(Self {
            child,
            address,
            pid,
            rss_start_kb,
            rss_peak_kb,
            rss_anon_start_kb,
            rss_anon_peak_kb,
            sampling,
            sampler,
            readers,
            stopped: false,
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn rss_start_kb(&self) -> Option<u64> {
        self.rss_start_kb
    }

    pub fn rss_peak_kb(&self) -> Option<u64> {
        let peak = self.rss_peak_kb.load(Ordering::Relaxed);
        (peak > 0).then_some(peak)
    }

    pub fn rss_anon_start_kb(&self) -> Option<u64> {
        self.rss_anon_start_kb
    }

    pub fn rss_anon_peak_kb(&self) -> Option<u64> {
        let peak = self.rss_anon_peak_kb.load(Ordering::Relaxed);
        (peak > 0).then_some(peak)
    }

    pub fn terminate(&mut self) -> Option<String> {
        if self.stopped {
            return None;
        }
        self.stopped = true;
        self.sampling.store(false, Ordering::Relaxed);
        if let Some(handle) = self.sampler.take() {
            let _ = handle.join();
        }

        let mut message = None;
        let alive = matches!(self.child.try_wait(), Ok(None));
        if alive {
            let _ = signal(self.pid, libc::SIGTERM);
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            message = Some(format!(
                                "process {} did not stop after SIGTERM; sent SIGKILL",
                                self.pid
                            ));
                            let _ = self.child.kill();
                            break;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(error) => {
                        message = Some(format!("cannot wait for process {}: {error}", self.pid));
                        let _ = self.child.kill();
                        break;
                    }
                }
            }
        }
        let _ = self.child.wait();
        for handle in self.readers.drain(..) {
            let _ = handle.join();
        }
        message
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

fn signal(pid: u32, signal: i32) -> Result<(), String> {
    let result = unsafe { libc::kill(pid as i32, signal) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}
