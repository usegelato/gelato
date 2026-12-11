//! A scratch world for end-to-end tests: gelato runs as a subprocess against a temporary root,
//! config, Start menu and registry key, and downloads from a local HTTP server. Nothing touches
//! the real user environment or the network.

#![allow(dead_code)] // each test file uses a different part

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

static NEXT_KEY: AtomicUsize = AtomicUsize::new(0);

pub struct World {
    pub dir: tempfile::TempDir,
    pub root: PathBuf,
    pub server: Server,
    env_key: String,
}

impl World {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("gelato-test-")
            .tempdir()
            .unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let env_key = format!(
            r"Software\gelato-test-{}-{}",
            std::process::id(),
            NEXT_KEY.fetch_add(1, Ordering::Relaxed)
        );
        let world = Self {
            root,
            server: Server::start(),
            env_key,
            dir,
        };
        // Fresh `last_update` and a local release API: no test ever reaches the network.
        world.write_config(&json!({
            "proxy": "none",
            "last_update": jiff::Timestamp::now().to_string(),
            "self_update_url": world.server.url("/release.json"),
        }));
        world.server.put(
            "/release.json",
            br#"{"tag_name":"v0.0.1","assets":[]}"#.to_vec(),
        );
        world
    }

    pub fn write_config(&self, config: &Value) {
        let dir = self.dir.path().join("config").join("scoop");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            serde_json::to_string_pretty(config).unwrap(),
        )
        .unwrap();
    }

    pub fn config(&self) -> Value {
        let path = self.dir.path().join(r"config\scoop\config.json");
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Sets one config value, keeping the rest.
    pub fn set_config(&self, key: &str, value: Value) {
        let mut config = self.config();
        config[key] = value;
        self.write_config(&config);
    }

    pub fn command(&self, exe: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(exe);
        command
            .args(args)
            .env("SCOOP", &self.root)
            .env("SCOOP_CACHE", self.root.join("cache"))
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("APPDATA", self.dir.path().join("appdata"))
            .env("LOCALAPPDATA", self.dir.path().join("localappdata"))
            .env("USERPROFILE", self.dir.path().join("home"))
            .env("GELATO_TEST_ENV_KEY", &self.env_key)
            .env("GELATO_TEST_GITHUB_API", self.server.url("/api"))
            .env("NO_COLOR", "1")
            .env_remove("SCOOP_GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .stdin(Stdio::null());
        command
    }

    /// Runs `gelato` and returns its output.
    pub fn run(&self, args: &[&str]) -> Run {
        ensure_shim_launcher();
        Run::from(
            self.command(Path::new(env!("CARGO_BIN_EXE_gelato")), args)
                .output()
                .unwrap(),
        )
    }

    /// Runs gelato and asserts it succeeded.
    #[track_caller]
    pub fn ok(&self, args: &[&str]) -> Run {
        let run = self.run(args);
        assert!(run.success, "gelato {args:?} failed:\n{run}");
        run
    }

    /// Runs gelato and asserts it failed.
    #[track_caller]
    pub fn fails(&self, args: &[&str]) -> Run {
        let run = self.run(args);
        assert!(!run.success, "gelato {args:?} should have failed:\n{run}");
        run
    }

    /// Writes a manifest into a plain-folder bucket (created if needed).
    pub fn manifest(&self, bucket: &str, app: &str, manifest: &Value) {
        let dir = self.root.join("buckets").join(bucket).join("bucket");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{app}.json")),
            serde_json::to_string_pretty(manifest).unwrap(),
        )
        .unwrap();
    }

    /// Serves `bytes` at `path` and returns its URL and SHA-256.
    pub fn serve(&self, path: &str, bytes: Vec<u8>) -> (String, String) {
        let hash = sha256(&bytes);
        self.server.put(path, bytes);
        (self.server.url(path), hash)
    }

    pub fn apps(&self) -> PathBuf {
        self.root.join("apps")
    }

    pub fn current(&self, app: &str) -> PathBuf {
        self.apps().join(app).join("current")
    }

    pub fn shims(&self) -> PathBuf {
        self.root.join("shims")
    }

    pub fn appdata(&self) -> PathBuf {
        self.dir.path().join("appdata")
    }

    pub fn local_appdata(&self) -> PathBuf {
        self.dir.path().join("localappdata")
    }

    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    pub fn start_menu(&self) -> PathBuf {
        self.dir
            .path()
            .join(r"appdata\Microsoft\Windows\Start Menu\Programs\Scoop Apps")
    }

    /// A user environment variable as gelato stored it (in the test key).
    pub fn env_var(&self, name: &str) -> Option<String> {
        windows_registry::CURRENT_USER
            .open(&self.env_key)
            .ok()?
            .get_string(name)
            .ok()
    }

    pub fn path_entries(&self) -> Vec<String> {
        self.env_var("PATH")
            .unwrap_or_default()
            .split(';')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    pub fn set_env_var(&self, name: &str, value: &str) {
        windows_registry::CURRENT_USER
            .create(&self.env_key)
            .unwrap()
            .set_string(name, value)
            .unwrap();
    }

    /// Names in a directory, sorted; empty if it doesn't exist.
    pub fn names(dir: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = windows_registry::CURRENT_USER.remove_tree(&self.env_key);
    }
}

pub struct Run {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl From<Output> for Run {
    fn from(output: Output) -> Self {
        Self {
            success: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl std::fmt::Display for Run {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "--- exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// A tiny HTTP/1.1 server: GET only, files from memory, `Connection: close`.
#[derive(Clone)]
pub struct Server {
    port: u16,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    headers: Arc<Mutex<HashMap<String, Vec<String>>>>,
    /// How many more responses for a path break off halfway through the body.
    failures: Arc<Mutex<HashMap<String, usize>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            files: Arc::default(),
            hits: Arc::default(),
            headers: Arc::default(),
            failures: Arc::default(),
        };
        let handler = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                std::thread::spawn(move || handler.handle(stream));
            }
        });
        server
    }

    fn handle(&self, mut stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request = String::new();
        if reader.read_line(&mut request).is_err() {
            return;
        }
        let mut headers = Vec::new();
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                break;
            }
            headers.push(header.trim().to_owned());
        }
        // A request through a proxy names the whole URL; serve it as if asked directly.
        let target = request.split_whitespace().nth(1).unwrap_or("/");
        let path = match target.strip_prefix("http://") {
            Some(rest) => rest.find('/').map_or("/", |i| &rest[i..]).to_owned(),
            None => target.to_owned(),
        };
        *self.hits.lock().unwrap().entry(path.clone()).or_default() += 1;
        // `Range: bytes=<start>-`, the only form gelato sends.
        let range_start = headers.iter().find_map(|h| {
            let (name, value) = h.split_once(':')?;
            if !name.eq_ignore_ascii_case("range") {
                return None;
            }
            let start = value.trim().strip_prefix("bytes=")?.strip_suffix('-')?;
            start.parse::<usize>().ok()
        });
        self.headers.lock().unwrap().insert(path.clone(), headers);
        let fail = match self.failures.lock().unwrap().get_mut(&path) {
            Some(left) if *left > 0 => {
                *left -= 1;
                true
            }
            _ => false,
        };
        let body = self.files.lock().unwrap().get(&path).cloned();
        let response = match body {
            Some(body) => {
                let (status, part) = match range_start {
                    Some(start) if start <= body.len() => ("206 Partial Content", &body[start..]),
                    _ => ("200 OK", &body[..]),
                };
                let mut head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    part.len()
                )
                .into_bytes();
                head.extend(if fail { &part[..part.len() / 2] } else { part });
                head
            }
            None => {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        };
        let _ = stream.write_all(&response);
        let _ = stream.flush();
        if fail {
            // The client sees the body end early, as on a dropped connection.
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let _ = reader.read(&mut [0; 1]);
    }

    /// Makes the next `count` responses for `path` break off halfway through the body.
    pub fn fail_next(&self, path: &str, count: usize) {
        self.failures.lock().unwrap().insert(path.to_owned(), count);
    }

    pub fn put(&self, path: &str, bytes: Vec<u8>) {
        self.files.lock().unwrap().insert(path.to_owned(), bytes);
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The headers of the last request for `path`.
    pub fn headers(&self, path: &str) -> Vec<String> {
        self.headers
            .lock()
            .unwrap()
            .get(path)
            .cloned()
            .unwrap_or_default()
    }

    /// The server's `host:port`, to use it as a proxy.
    pub fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// How often `path` was requested.
    pub fn hits(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .get(path)
            .copied()
            .unwrap_or_default()
    }
}

/// gelato copies `gelato-shim.exe` and `gelato-shim-gui.exe` from its own folder for `.exe`
/// shims. Cargo builds only this package's binaries for its tests, so the launchers are built
/// here when missing, into a separate target directory (no waiting on the outer cargo's lock).
pub fn ensure_shim_launcher() -> &'static Path {
    static SHIM: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    SHIM.get_or_init(|| {
        let gelato = Path::new(env!("CARGO_BIN_EXE_gelato"));
        let shim = gelato.with_file_name("gelato-shim.exe");
        let gui = gelato.with_file_name("gelato-shim-gui.exe");
        if shim.is_file() && gui.is_file() {
            return shim;
        }
        let target_dir = gelato.parent().unwrap().parent().unwrap().join("test-shim");
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "--quiet",
                "--package",
                "gelato-shim",
                "--target-dir",
            ])
            .arg(&target_dir)
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("CARGO_LLVM_COV")
            .status()
            .unwrap();
        assert!(status.success(), "can't build gelato-shim");
        // Copy under a unique name and rename: test binaries may race to put them in place.
        for name in ["gelato-shim.exe", "gelato-shim-gui.exe"] {
            let dest = gelato.with_file_name(name);
            let staged = dest.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::copy(target_dir.join("debug").join(name), &staged).unwrap();
            if std::fs::rename(&staged, &dest).is_err() {
                let _ = std::fs::remove_file(&staged);
            }
        }
        shim
    })
}

pub fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

/// A zip archive with the given files.
pub fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// The demo app at `version`: a `.cmd` command, a shortcut, persisted data, environment
/// variables and notes, in a zip with a top folder (`extract_dir`).
pub fn demo_app(world: &World, version: &str) -> Value {
    let top = format!("demo-{version}");
    let script = format!("@echo demo {version} %*\r\n");
    let archive = zip(&[
        (&format!("{top}/bin/demo.cmd"), script.as_bytes()),
        (&format!("{top}/readme.txt"), b"read me"),
        (&format!("{top}/data/settings.ini"), b"default=1"),
    ]);
    let (url, hash) = world.serve(&format!("/demo-{version}.zip"), archive);
    json!({
        "version": version,
        "description": "A demo app",
        "homepage": "https://example.com/demo",
        "license": "MIT",
        "url": url,
        "hash": hash,
        "extract_dir": top,
        "bin": "bin\\demo.cmd",
        "shortcuts": [["bin\\demo.cmd", "Demo"]],
        "persist": "data",
        "env_set": { "DEMO_HOME": "$dir" },
        "env_add_path": "bin",
        "notes": "Thanks for installing $app",
        "suggest": { "editor": ["notepad-plus"] }
    })
}

/// Runs a `.cmd` file and returns its trimmed output.
pub fn run_cmd(path: &Path) -> String {
    let output = Command::new("cmd.exe")
        .arg("/c")
        .arg(path)
        .arg("x")
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}
