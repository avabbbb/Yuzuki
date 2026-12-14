//! Web video sources: YouTube, Bilibili, Douyin and TikTok.
//!
//! The app opens the site in an in-app browser window (see `browse`); one
//! click on "Add to YUZUKI" queues a `web_video.download` job. The job runs
//! yt-dlp (Unlicense, run as an external program, never linked), saves the
//! file into the chosen folder and hands it to the normal media import.
//!
//! yt-dlp is resolved from `YUZUKI_YTDLP`, then the app's runtime folder,
//! then PATH. When none is found it is fetched once from yt-dlp's official
//! GitHub release and checked against the release's SHA2-256SUMS before use.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tauri::Url;

use crate::jobs::{JobError, JobRunner, JobStore, NewJob};

pub const WEB_VIDEO_JOB: &str = "web_video.download";

/// A site this adapter knows, by the host of a page URL.
pub fn site_for(url: &Url) -> Option<&'static str> {
    if !matches!(url.scheme(), "https" | "http") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let on = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if on("youtube.com") || on("youtu.be") {
        Some("youtube")
    } else if on("bilibili.com") || on("b23.tv") {
        Some("bilibili")
    } else if on("douyin.com") || on("iesdouyin.com") {
        Some("douyin")
    } else if on("tiktok.com") {
        Some("tiktok")
    } else {
        None
    }
}

/// Start page for each site's browser window.
pub fn home_url(site: &str) -> Option<&'static str> {
    Some(match site {
        "youtube" => "https://www.youtube.com/results?search_query=ASMR",
        "bilibili" => "https://search.bilibili.com/all?keyword=ASMR",
        "douyin" => "https://www.douyin.com/search/ASMR",
        "tiktok" => "https://www.tiktok.com/search?q=ASMR",
        _ => return None,
    })
}

/// Hosts whose cookies yt-dlp may need for a signed-in or region-gated video.
pub fn cookie_hosts(site: &str) -> &'static [&'static str] {
    match site {
        "youtube" => &["https://www.youtube.com/", "https://accounts.google.com/"],
        "bilibili" => &[
            "https://www.bilibili.com/",
            "https://passport.bilibili.com/",
        ],
        "douyin" => &["https://www.douyin.com/"],
        "tiktok" => &["https://www.tiktok.com/"],
        _ => &[],
    }
}

/// One cookie in Netscape cookie-file form (what yt-dlp's --cookies reads).
pub fn netscape_line(
    domain: &str,
    path: &str,
    secure: bool,
    expires: i64,
    name: &str,
    value: &str,
) -> String {
    let include_sub = if domain.starts_with('.') {
        "TRUE"
    } else {
        "FALSE"
    };
    let secure = if secure { "TRUE" } else { "FALSE" };
    format!("{domain}\t{include_sub}\t{path}\t{secure}\t{expires}\t{name}\t{value}")
}

/// yt-dlp arguments for one download. `audio` keeps the best audio-only
/// stream (no conversion, so no ffmpeg is needed); otherwise the best single
/// file that already has audio and video.
pub fn ytdlp_args(url: &str, dest: &Path, audio: bool, cookies: Option<&Path>) -> Vec<String> {
    let format = if audio {
        "ba[ext=m4a]/ba/b"
    } else {
        "b[ext=mp4]/b"
    };
    let mut args = vec![
        "--no-playlist".to_string(),
        "--newline".to_string(),
        // --print implies --quiet; --progress keeps the progress lines.
        "--progress".to_string(),
        // Japanese/Chinese titles must survive the Windows console codepage.
        "--encoding".to_string(),
        "utf-8".to_string(),
        "--no-mtime".to_string(),
        "--no-part".to_string(),
        "-f".to_string(),
        format.to_string(),
        "-P".to_string(),
        dest.display().to_string(),
        "-o".to_string(),
        "%(title).120B [%(id)s].%(ext)s".to_string(),
        "--print".to_string(),
        "after_move:YUZUKI_FILE %(filepath)s".to_string(),
        "--progress-template".to_string(),
        "download:YUZUKI_PROGRESS %(progress._percent_str)s".to_string(),
    ];
    if let Some(path) = cookies {
        args.push("--cookies".to_string());
        args.push(path.display().to_string());
    }
    args.push("--".to_string());
    args.push(url.to_string());
    args
}

/// Percentage from a `YUZUKI_PROGRESS  42.3%` line.
pub fn parse_progress(line: &str) -> Option<f64> {
    let rest = line.strip_prefix("YUZUKI_PROGRESS")?.trim();
    rest.trim_end_matches('%').trim().parse::<f64>().ok()
}

fn release_asset() -> &'static str {
    let arm = cfg!(target_arch = "aarch64");
    if cfg!(target_os = "windows") {
        if arm {
            "yt-dlp_arm64.exe"
        } else {
            "yt-dlp.exe"
        }
    } else if cfg!(target_os = "macos") {
        "yt-dlp_macos" // universal binary
    } else if arm {
        "yt-dlp_linux_aarch64"
    } else {
        "yt-dlp_linux"
    }
}

fn runtime_path() -> Option<PathBuf> {
    crate::data_root::get().map(|root| root.join("runtimes").join("yt-dlp").join(release_asset()))
}

fn on_path() -> Option<PathBuf> {
    let name = if cfg!(target_os = "windows") {
        "yt-dlp.exe"
    } else {
        "yt-dlp"
    };
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

/// The expected sha256 for `asset` in a SHA2-256SUMS body.
pub fn sum_for(sums: &str, asset: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == asset && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

async fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let response = reqwest::Client::builder()
        .user_agent("YUZUKI")
        .build()
        .map_err(|e| e.to_string())?
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download of {url} failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "download of {url} failed: HTTP {}",
            response.status()
        ));
    }
    Ok(response.bytes().await.map_err(|e| e.to_string())?.to_vec())
}

/// Installs yt-dlp from the official release into the runtime folder,
/// verified against SHA2-256SUMS.
fn install_ytdlp(target: &Path) -> Result<(), String> {
    let asset = release_asset();
    let base = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
    let (binary, sums) = tauri::async_runtime::block_on(async {
        let sums = fetch(&format!("{base}/SHA2-256SUMS")).await?;
        let binary = fetch(&format!("{base}/{asset}")).await?;
        Ok::<_, String>((binary, sums))
    })?;
    let expected = sum_for(&String::from_utf8_lossy(&sums), asset)
        .ok_or("yt-dlp SHA2-256SUMS has no entry for this platform")?;
    let actual = format!("{:x}", Sha256::digest(&binary));
    if actual != expected {
        return Err("yt-dlp download failed its sha256 check; nothing was installed".into());
    }
    let dir = target.parent().ok_or("bad runtime path")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let staging = target.with_extension("staging");
    std::fs::write(&staging, &binary).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
    }
    std::fs::rename(&staging, target).map_err(|e| e.to_string())
}

fn ytdlp_binary() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("YUZUKI_YTDLP").map(PathBuf::from) {
        return Ok(path);
    }
    if let Some(path) = runtime_path().filter(|path| path.is_file()) {
        return Ok(path);
    }
    if let Some(path) = on_path() {
        return Ok(path);
    }
    let target = runtime_path().ok_or("app data folder is not ready")?;
    install_ytdlp(&target)?;
    Ok(target)
}

fn job_error(message: impl Into<String>) -> JobError {
    JobError::new("web_video", true, message)
}

/// Runs one queued web video download, then imports each saved file.
pub fn runner(landed: Arc<dyn Fn(&Path) + Send + Sync>) -> JobRunner {
    Arc::new(move |job| {
        let input = job.input();
        let url = input["url"].as_str().unwrap_or_default().to_string();
        let dest = PathBuf::from(input["dest_dir"].as_str().unwrap_or_default());
        let audio = input["media"].as_str() != Some("video");
        let cookies = input["cookies_file"].as_str().map(PathBuf::from);
        let cleanup = || {
            if let Some(path) = &cookies {
                let _ = std::fs::remove_file(path);
            }
        };
        job.progress(0, 100, "preparing yt-dlp");
        let binary = ytdlp_binary().map_err(|e| {
            cleanup();
            job_error(e)
        })?;
        std::fs::create_dir_all(&dest).map_err(|e| job_error(e.to_string()))?;
        let mut child = Command::new(&binary)
            .args(ytdlp_args(&url, &dest, audio, cookies.as_deref()))
            .env("PYTHONIOENCODING", "utf-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                cleanup();
                job_error(format!("could not start yt-dlp: {e}"))
            })?;
        let mut stderr = child.stderr.take();
        let stderr_reader = std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(pipe) = stderr.as_mut() {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        });
        let mut files = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            let mut reader = BufReader::new(stdout);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                match reader.read_until(b'\n', &mut raw) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\r', '\n']);
                if job.is_cancelled() {
                    let _ = child.kill();
                    break;
                }
                if let Some(percent) = parse_progress(line) {
                    job.progress(percent.round() as i64, 100, "downloading");
                } else if let Some(path) = line.strip_prefix("YUZUKI_FILE ") {
                    files.push(PathBuf::from(path.trim()));
                }
            }
        }
        let status = child.wait().map_err(|e| job_error(e.to_string()))?;
        let errors = stderr_reader.join().unwrap_or_default();
        cleanup();
        if job.is_cancelled() {
            return Err(JobError::cancelled());
        }
        if !status.success() || files.is_empty() {
            let reason = errors
                .lines()
                .rev()
                .find(|line| line.contains("ERROR"))
                .unwrap_or("yt-dlp did not save a file")
                .to_string();
            return Err(job_error(reason));
        }
        job.progress(100, 100, "importing");
        for file in &files {
            landed(file);
        }
        Ok(json!({ "files": files.iter().map(|f| f.display().to_string()).collect::<Vec<_>>() }))
    })
}

/// Job input for `web_video.download`.
pub fn job_input(url: &str, dest_dir: &str, media: &str, cookies_file: Option<&Path>) -> Value {
    json!({
        "url": url,
        "dest_dir": dest_dir,
        "media": media,
        "cookies_file": cookies_file.map(|p| p.display().to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        text.parse().unwrap()
    }

    #[test]
    fn site_for_recognizes_supported_hosts_only() {
        assert_eq!(
            site_for(&url("https://www.youtube.com/watch?v=abc")),
            Some("youtube")
        );
        assert_eq!(site_for(&url("https://youtu.be/abc")), Some("youtube"));
        assert_eq!(
            site_for(&url("https://www.bilibili.com/video/BV1xx")),
            Some("bilibili")
        );
        assert_eq!(site_for(&url("https://b23.tv/xyz")), Some("bilibili"));
        assert_eq!(
            site_for(&url("https://www.douyin.com/video/123")),
            Some("douyin")
        );
        assert_eq!(
            site_for(&url("https://www.tiktok.com/@a/video/1")),
            Some("tiktok")
        );
        assert_eq!(site_for(&url("https://notyoutube.com/watch")), None);
        assert_eq!(site_for(&url("file:///etc/passwd")), None);
    }

    #[test]
    fn args_keep_url_after_separator_and_pick_audio_by_default() {
        let args = ytdlp_args("-oops", Path::new("/tmp/x"), true, None);
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[sep + 1], "-oops");
        assert!(args.contains(&"ba[ext=m4a]/ba/b".to_string()));
        let video = ytdlp_args(
            "https://a",
            Path::new("/tmp/x"),
            false,
            Some(Path::new("/tmp/c.txt")),
        );
        assert!(video.contains(&"b[ext=mp4]/b".to_string()));
        assert!(video.contains(&"--cookies".to_string()));
    }

    #[test]
    fn progress_and_sums_parse() {
        assert_eq!(parse_progress("YUZUKI_PROGRESS  42.5%"), Some(42.5));
        assert_eq!(parse_progress("[download] 1%"), None);
        let sums = format!(
            "{} yt-dlp.exe\n{} yt-dlp_linux\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        assert_eq!(sum_for(&sums, "yt-dlp_linux"), Some("b".repeat(64)));
        assert_eq!(sum_for(&sums, "yt-dlp_macos"), None);
    }

    #[test]
    fn netscape_lines_have_seven_fields() {
        let line = netscape_line(".bilibili.com", "/", true, 0, "SESSDATA", "v");
        assert_eq!(line.split('\t').count(), 7);
        assert!(line.starts_with(".bilibili.com\tTRUE"));
    }
}

/// A queued web video download.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
pub struct WebVideoQueued {
    pub job_id: String,
    pub site: String,
}

/// Validates the link and folder and queues one download. Shared by the
/// in-app "Add to YUZUKI" button (which passes the site window's cookies)
/// and the web_video.enqueue operation used by the CLI and MCP (no cookies).
pub fn enqueue(
    jobs: &Arc<JobStore>,
    url: &str,
    dest_dir: &str,
    media: Option<&str>,
    cookies: Option<PathBuf>,
) -> Result<WebVideoQueued, String> {
    let discard = |cookies: &Option<PathBuf>| {
        if let Some(path) = cookies {
            let _ = std::fs::remove_file(path);
        }
    };
    let parsed: Url = match url.trim().parse() {
        Ok(parsed) => parsed,
        Err(_) => {
            discard(&cookies);
            return Err(format!("Not a link: {url}"));
        }
    };
    let Some(site) = site_for(&parsed) else {
        discard(&cookies);
        return Err("Only YouTube, Bilibili, Douyin and TikTok links can be added this way".into());
    };
    let dest = dest_dir.trim();
    if dest.is_empty() || !Path::new(dest).is_absolute() {
        discard(&cookies);
        return Err("Choose a download folder first (an absolute path)".into());
    }
    let media = match media {
        Some("video") => "video",
        _ => "audio",
    };
    let job = jobs
        .submit(NewJob::new(WEB_VIDEO_JOB, 0).input(job_input(
            parsed.as_str(),
            dest,
            media,
            cookies.as_deref(),
        )))
        .inspect_err(|_| discard(&cookies))?;
    Ok(WebVideoQueued {
        job_id: job.id,
        site: site.to_string(),
    })
}
