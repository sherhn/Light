//! Completion setups the IDE installs and runs on this machine: an engine (the server program that answers completion
//! requests) and a model file, downloaded from their official sources after asking, every file checked against the
//! size and SHA-256 pinned in the catalog (`assets/ai/models.json`). The engine is MIT and the models in the catalog
//! are Apache-2.0; the IDE only downloads what the sources publish and keeps nothing but the files themselves.
//!
//! ```text
//! <ai>/engines/llama-<version>/llama-server...   the unpacked engine, a `.complete` marker with the SHA-256
//! <ai>/models/<id>.gguf                          the model, a `.complete` marker beside it
//! ```
//!
//! A running server answers the same completions format as a hosted one, so the rest of the feature does not care
//! where its endpoint points.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use serde::Deserialize;

use crate::modules::sha256::{sha256_hex, Sha256};

/// The name of the server program the catalog's engines are expected to contain.
pub const SERVER_BINARY: &str = "llama-server";

/// The compiled-in catalog; `LIGHT_AI_CATALOG` names a file to read instead (the tests install a small one).
pub fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let text = std::env::var("LIGHT_AI_CATALOG").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| include_str!("../../../assets/ai/models.json").to_string());
        catalog_from_str(&text).unwrap_or_else(|_| catalog_from_str(include_str!("../../../assets/ai/models.json")).expect("the built-in completion catalog is valid"))
    })
}

/// The catalog read from its JSON; an unknown shape or a bad hash is an error, never a silently empty list.
pub fn catalog_from_str(text: &str) -> Result<Catalog, String> {
    let c: RawCatalog = serde_json::from_str(text).map_err(|e| format!("invalid catalog: {e}"))?;
    if c.version != 1 {
        return Err(format!("unknown catalog version {}", c.version));
    }
    for a in c.engines.values().chain(c.models.iter().map(|m| &m.file)) {
        if a.sha256.len() != 64 || !a.sha256.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(format!("a SHA-256 in the catalog is not a hash: {}", a.url));
        }
        if !a.url.starts_with("https://") && !a.url.starts_with("file://") {
            // the built-in catalog speaks https; `file://` is for the tests' local override
            return Err(format!("a catalog address is not https: {}", a.url));
        }
    }
    Ok(Catalog { engine_version: c.engine_version, engine_license: c.engine_license, engine_homepage: c.engine_homepage, engines: c.engines, models: c.models })
}

/// What this machine is, as the catalog names its engines; `None`: no engine is published for it.
pub fn platform_key() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("win-x64"),
        ("linux", "x86_64") => Some("linux-x64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        _ => None,
    }
}

/// Where the engine and the models live: `LIGHT_AI_DIR`, else the platform's local data directory.
pub fn ai_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("LIGHT_AI_DIR") {
        return Some(PathBuf::from(p));
    }
    dirs::data_local_dir().map(|d| d.join("Light").join("ai"))
}

pub fn engines_dir(root: &Path) -> PathBuf {
    root.join("engines")
}

pub fn models_dir(root: &Path) -> PathBuf {
    root.join("models")
}

/// The unpacked engine of the catalog's version.
pub fn engine_dir(root: &Path) -> PathBuf {
    engines_dir(root).join(format!("llama-{}", catalog().engine_version))
}

/// The server program of an installed engine (`None`: not installed, or the unpacked archive has no server in it).
pub fn server_path(root: &Path) -> Option<PathBuf> {
    let dir = engine_dir(root);
    if !dir.join(".complete").is_file() {
        return None;
    }
    find_server(&dir)
}

/// The server program in an unpacked engine, at any depth (the archives differ in where they put their files). The
/// name without the extension must be the server's exactly: the archives also carry helpers like
/// `llama-server-impl.dll`, which is not the program.
fn find_server(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).ok()?;
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_stem().is_some_and(|n| n.eq_ignore_ascii_case(SERVER_BINARY)) {
                return Some(p);
            }
        }
    }
    None
}

/// Is the model of `entry` already on this machine, and where?
pub fn installed_model(root: &Path, entry: &ModelEntry) -> Option<PathBuf> {
    let p = models_dir(root).join(format!("{}.gguf", entry.id));
    (p.is_file() && p.with_extension("complete").is_file()).then_some(p)
}

/// The one-time parts of an installation, for the progress line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The engine archive.
    Engine,
    /// The model file.
    Model,
}

/// Download and unpack what `entry` needs, unless it is already there. `report` gets the bytes done of each step;
/// `cancel` stops everything (what is half-written is removed).
pub fn install_setup(entry: &ModelEntry, root: &Path, cancel: &AtomicBool, report: &(dyn Fn(Step, u64) + Send + Sync)) -> Result<(), String> {
    std::fs::create_dir_all(engines_dir(root)).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(models_dir(root)).map_err(|e| e.to_string())?;
    let platform = platform_key().ok_or("there is no engine for this kind of machine in the catalog")?;
    let engine = catalog().engines.get(platform).ok_or("there is no engine for this kind of machine in the catalog")?;

    if server_path(root).is_none() {
        let dir = engine_dir(root);
        let ext = Path::new(&engine.url).extension().and_then(|e| e.to_str()).unwrap_or("zip");
        let archive = engines_dir(root).join(format!("llama-{}.{}", catalog().engine_version, ext));
        download_artifact(engine, &archive, cancel, &|done| report(Step::Engine, done))?;
        let result = unpack_engine(&archive, &dir);
        let _ = std::fs::remove_file(&archive);
        result?;
        std::fs::write(dir.join(".complete"), &engine.sha256).map_err(|e| e.to_string())?;
    }

    if installed_model(root, entry).is_none() {
        let target = models_dir(root).join(format!("{}.gguf", entry.id));
        download_artifact(&entry.file, &target, cancel, &|done| report(Step::Model, done))?;
        std::fs::write(target.with_extension("complete"), &entry.file.sha256).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Delete the model of `entry` (its file and marker).
pub fn remove_model(root: &Path, entry: &ModelEntry) {
    if let Some(p) = installed_model(root, entry) {
        let marker = p.with_extension("complete");
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(marker);
    }
}

/// Download `artifact` to `target` (a `.part` file beside it while it runs), checking the size and the SHA-256 while
/// the bytes arrive, so the whole file is never held in memory and a wrong one is never put in place.
pub fn download_artifact(artifact: &Artifact, target: &Path, cancel: &AtomicBool, report: &(dyn Fn(u64) + Send + Sync)) -> Result<(), String> {
    let part = target.with_extension("part");
    let _ = std::fs::remove_file(&part);
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--connect-timeout", "15", "--max-filesize", &artifact.size.to_string(), "-A", "light"])
        .arg(&artifact.url)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| format!("cannot run curl: {e}"))?;
    let mut out = child.stdout.take().ok_or("curl has no output to read")?;
    let mut file = std::fs::File::create(&part).map_err(|e| format!("cannot write {}: {e}", part.display()))?;
    let mut hash = Sha256::new();
    let mut done: u64 = 0;
    let mut chunk = [0u8; 256 * 1024];
    let result = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            break Err("cancelled".into());
        }
        match out.read(&mut chunk) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                hash.update(&chunk[..n]);
                if file.write_all(&chunk[..n]).is_err() {
                    let _ = child.kill();
                    break Err("the disk is full or the folder is not writable".into());
                }
                done += n as u64;
                if done > artifact.size {
                    let _ = child.kill();
                    break Err("the download is larger than the catalog says".into());
                }
                report(done);
            }
            Err(e) => {
                let _ = child.kill();
                break Err(format!("the download failed: {e}"));
            }
        }
    };
    let status = child.wait().map_err(|e| e.to_string())?;
    drop(file);
    let bad = |why: String| -> Result<(), String> {
        let _ = std::fs::remove_file(&part);
        Err(why)
    };
    result?;
    if !status.success() {
        return bad("the download did not finish (curl failed)".into());
    }
    if done != artifact.size {
        return bad(format!("the download is {} bytes, the catalog says {}", done, artifact.size));
    }
    if hash.hex() != artifact.sha256.to_ascii_lowercase() {
        return bad("the download is not what the catalog pinned (SHA-256 differs)".into());
    }
    std::fs::rename(&part, target).map_err(|e| format!("cannot put the file in place: {e}"))
}

/// Unpack an engine archive (a `.zip` or a `.tar.gz`) into `dir` and return the server program's path. Files from
/// the archive may only land inside `dir`, and nothing but plain names is written.
pub fn unpack_engine(archive: &Path, dir: &Path) -> Result<PathBuf, String> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let name = archive.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if name == "zip" {
        unpack_zip(archive, dir)?;
    } else if name == "gz" {
        unpack_tar(archive, dir)?;
    } else {
        return Err(format!("unknown engine archive kind: {}", archive.display()));
    }
    find_server(dir).ok_or_else(|| "the engine archive has no server program in it".to_string())
}

/// The entries of a ZIP that may be written: plain names, no paths that leave `dir`, no links.
fn safe_zip_name(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    if p.is_absolute() || name.contains("..") || name.contains('\\') {
        return None;
    }
    Some(PathBuf::from(name))
}

fn unpack_zip(archive: &Path, dir: &Path) -> Result<(), String> {
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("invalid engine archive: {e}"))?;
    for i in 0..zip.len() {
        let mut file = zip.by_index(i).map_err(|e| e.to_string())?;
        if file.is_dir() {
            continue;
        }
        if file.unix_mode().is_some_and(|m| m & 0o170000 == 0o120000) {
            continue; // a symlink, not a file
        }
        let Some(rel) = safe_zip_name(file.name()) else { continue };
        let target = dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut out = std::fs::File::create(&target).map_err(|e| e.to_string())?;
        std::io::copy(&mut file, &mut out).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn unpack_tar(archive: &Path, dir: &Path) -> Result<(), String> {
    let mut tar = Command::new("tar");
    tar.arg("-xzf").arg(archive).arg("-C").arg(dir);
    no_window(&mut tar);
    let out = tar.output().map_err(|e| format!("cannot run tar: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

/// The command that runs the server for `model` on `port` (the GPU layers are all asked for; a machine without a
/// GPU reports an error through the log). A `.cmd`/`.bat` server goes through `cmd /C call`, which is how Windows
/// runs those anyway.
pub fn server_command(server: &Path, model: &Path, port: u16) -> Command {
    let args: Vec<String> = vec!["--host".to_string(), "127.0.0.1".into(), "--port".into(), port.to_string(), "--ctx-size".into(), "8192".into(), "-ngl".into(), "99".into(), "-m".into()];
    let kind = server.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut cmd = if kind == "cmd" || kind == "bat" {
        let mut c = Command::new("cmd");
        c.arg("/C").arg("call").arg(server);
        c
    } else {
        Command::new(server)
    };
    cmd.args(args).arg(model);
    cmd
}

fn no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// The JSON as it is written in `assets/ai/models.json`.
#[derive(Deserialize)]
struct RawCatalog {
    version: u32,
    engine_version: String,
    engine_license: String,
    engine_homepage: String,
    engines: HashMap<String, Artifact>,
    models: Vec<ModelEntry>,
}

/// A file to download, with what it must be.
#[derive(Clone, Debug, Deserialize)]
pub struct Artifact {
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// One entry of the catalog: a model and, on every page, the engine that runs it.
#[derive(Clone, Debug, Deserialize)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
    pub params: String,
    pub quant: String,
    pub license: String,
    pub homepage: String,
    pub file: Artifact,
}

/// The parsed catalog.
#[derive(Clone, Debug)]
pub struct Catalog {
    pub engine_version: String,
    pub engine_license: String,
    pub engine_homepage: String,
    pub engines: HashMap<String, Artifact>,
    pub models: Vec<ModelEntry>,
}

/// `bytes` as a person reads it: `1.9 GB`, `38.1 MB`.
pub fn human_bytes(bytes: u64) -> String {
    let gb = bytes as f64 / 1_000_000_000.0;
    if gb >= 1.0 {
        format!("{gb:.1} GB")
    } else {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    }
}

/// The SHA-256 of a small file, for the tests and for re-checking a marker.
#[allow(dead_code)]
pub fn file_sha256(path: &Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    Ok(sha256_hex(&data))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOG: &str = r#"{
        "version": 1,
        "engine_version": "b1",
        "engine_license": "MIT",
        "engine_homepage": "https://example.org/engine",
        "engines": {"win-x64": {"url": "https://example.org/e.zip", "size": 10, "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}},
        "models": [{"id": "m", "name": "Model M", "params": "1B", "quant": "Q4", "license": "Apache-2.0", "homepage": "https://example.org/m", "file": {"url": "https://example.org/m.gguf", "size": 20, "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}]
    }"#;

    #[test]
    fn the_catalog_parses_and_keeps_its_entries() {
        let c = catalog_from_str(CATALOG).unwrap();
        assert_eq!(c.engine_version, "b1");
        assert_eq!(c.models.len(), 1);
        assert_eq!(c.models[0].id, "m");
        assert!(c.engines.contains_key("win-x64"));
    }

    #[test]
    fn a_broken_catalog_is_an_error() {
        assert!(catalog_from_str("{\"version\":2}").is_err(), "unknown version");
        let bad_sha = CATALOG.replace("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "short");
        assert!(catalog_from_str(&bad_sha).is_err(), "a short hash");
        let http = CATALOG.replace("https://example.org/m.gguf", "http://example.org/m.gguf");
        assert!(catalog_from_str(&http).is_err(), "not https");
        assert!(catalog_from_str("not json").is_err());
    }

    #[test]
    fn the_compiled_in_catalog_is_valid_and_has_this_machine() {
        let c = catalog();
        assert!(!c.models.is_empty(), "the catalog offers models");
        for m in &c.models {
            assert_eq!(m.file.sha256.len(), 64);
            assert!(m.file.url.starts_with("https://"));
        }
        if let Some(p) = platform_key() {
            assert!(c.engines.contains_key(p), "an engine for {p}");
        }
    }

    #[test]
    fn the_server_command_names_the_host_the_port_and_the_model() {
        let cmd = server_command(Path::new("/bin/llama-server"), Path::new("/models/m.gguf"), 8191);
        let s = format!("{:?}", cmd);
        assert!(s.contains("llama-server"), "{s}");
        assert!(s.contains("8191"), "{s}");
        assert!(s.contains("m.gguf"), "{s}");
        assert!(s.contains("-ngl"), "{s}");
    }

    #[test]
    fn a_download_is_checked_against_its_size_and_hash() {
        let d = crate::testutil::TempDir::new("ai-download");
        let cancel = AtomicBool::new(false);
        // a tiny server that answers with 20 known bytes
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = b"0123456789abcdefghij".to_vec();
        let want = sha256_hex(&body);
        let served = body.clone();
        std::thread::spawn(move || {
            use std::io::Write as _;
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf);
            let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", served.len());
            let _ = s.write_all(reply.as_bytes());
            let _ = s.write_all(&served);
        });
        let mut artifact = Artifact { url: format!("http://{addr}/m.gguf"), size: body.len() as u64, sha256: want };
        let reported = std::sync::Mutex::new(Vec::new());
        let target = d.path().join("m.gguf");
        download_artifact(&artifact, &target, &cancel, &|n| reported.lock().unwrap().push(n)).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), body);
        assert!(!target.with_extension("part").exists(), "no .part left behind");
        assert_eq!(reported.lock().unwrap().last().copied(), Some(body.len() as u64));

        // a wrong pin: the file must not be put in place
        artifact.sha256 = "0".repeat(64);
        assert!(download_artifact(&artifact, &target, &cancel, &|_| {}).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), body, "the good file is not replaced by a bad one");

        // a wrong size
        artifact.sha256 = sha256_hex(&body);
        artifact.size = 19;
        assert!(download_artifact(&artifact, &target, &cancel, &|_| {}).is_err());

        // cancelled before anything is read
        cancel.store(true, Ordering::Relaxed);
        assert!(download_artifact(&artifact, &target, &cancel, &|_| {}).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), body, "cancelled download changes nothing");
    }

    #[test]
    fn an_engine_archive_is_unpacked_and_the_server_found() {
        let d = crate::testutil::TempDir::new("ai-unpack");
        // a zip with the server in a subfolder, like the real archives have
        let path = d.path().join("e.zip");
        {
            let f = std::fs::File::create(&path).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file("engine-1/llama-server", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"#!/bin/sh\n").unwrap();
            w.start_file("engine-1/llama-server-impl.dll", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"not the program").unwrap();
            w.start_file("engine-1/readme.txt", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"hi").unwrap();
            w.finish().unwrap();
        }
        let dir = engines_dir(d.path()).join("llama-b1");
        let server = unpack_engine(&path, &dir).unwrap();
        assert!(server.starts_with(&dir));
        assert!(server.file_name().unwrap().to_string_lossy().starts_with(SERVER_BINARY));
        assert!(!dir.join(".complete").exists(), "the marker is the caller's business");

        // a name that would leave the folder is skipped, and a zip without a server is an error
        let bad = d.path().join("bad.zip");
        {
            let f = std::fs::File::create(&bad).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file("../escape.txt", zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(b"no").unwrap();
            w.finish().unwrap();
        }
        assert!(unpack_engine(&bad, &dir).is_err());
        assert!(!d.path().join("escape.txt").exists(), "nothing is written outside the folder");
    }

    #[test]
    fn bytes_are_read_by_a_person() {
        assert_eq!(human_bytes(38_113_921), "38.1 MB");
        assert_eq!(human_bytes(2_100_493_280), "2.1 GB");
        assert_eq!(human_bytes(999_999), "1.0 MB");
    }
}
