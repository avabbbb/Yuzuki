//! In-app browser windows for content sources (DLsite, YouTube, Bilibili,
//! Douyin, TikTok).
//!
//! Each site opens in its own window and webview profile, so a sign-in there
//! stays there. A small script adds an "Add to YUZUKI" button to every page.
//! The button does not call the app: it navigates to a sentinel URL, which
//! `on_navigation` catches and cancels, then tells the main window which page
//! to add. Remote pages therefore get no IPC access at all.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Url, WebviewUrl, WebviewWindowBuilder};

use super::dlsite_auth;
use super::web_video;
use crate::jobs::{JobsState, NewJob};

/// Emitted to the main window when the user clicks "Add to YUZUKI".
pub const BROWSE_ADD_EVENT: &str = "source-browse-add";
/// The button's sentinel host; `.invalid` can never resolve.
const ADD_HOST: &str = "add.yuzuki.invalid";

const ADD_BUTTON_SCRIPT: &str = r#"
(() => {
  if (window.top !== window) return;
  const ID = "yuzuki-add-button";
  const mount = () => {
    if (!document.body || document.getElementById(ID)) return;
    const button = document.createElement("button");
    button.id = ID;
    button.type = "button";
    button.textContent = "＋ 添加到 YUZUKI";
    button.title = "Add this page's audio or work to YUZUKI";
    button.style.cssText = [
      "position:fixed", "right:20px", "bottom:20px", "z-index:2147483647",
      "padding:12px 18px", "border:0", "border-radius:999px",
      "background:#fa2d48", "color:#fff", "font:600 14px/1 system-ui,sans-serif",
      "box-shadow:0 8px 24px rgba(0,0,0,.35)", "cursor:pointer"
    ].join(";");
    button.addEventListener("click", (event) => {
      event.preventDefault();
      event.stopPropagation();
      button.textContent = "已发送到 YUZUKI ✓";
      setTimeout(() => { button.textContent = "＋ 添加到 YUZUKI"; }, 2500);
      window.location.href = "https://add.yuzuki.invalid/?u=" + encodeURIComponent(window.location.href);
    }, true);
    document.body.appendChild(button);
  };
  new MutationObserver(mount).observe(document.documentElement, { childList: true, subtree: true });
  document.addEventListener("DOMContentLoaded", mount);
  mount();
})();
"#;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AddRequest {
    pub site: String,
    pub url: String,
    /// DLsite work code when the page is a DLsite work.
    pub rj: Option<String>,
}

pub fn window_label(site: &str) -> String {
    format!("browse-{site}")
}

fn start_url(site: &str, url: Option<&str>) -> Result<Url, String> {
    if let Some(text) = url {
        let parsed: Url = text.parse().map_err(|e| format!("{e}"))?;
        let ok = match site {
            "dlsite" => dlsite_auth::is_dlsite_host(&parsed),
            other => web_video::site_for(&parsed) == Some(other),
        };
        return if ok {
            Ok(parsed)
        } else {
            Err(format!("{text} is not a {site} page"))
        };
    }
    let home = match site {
        "dlsite" => dlsite_auth::https(dlsite_auth::WWW_HOST, "/maniax/"),
        other => web_video::home_url(other)
            .ok_or_else(|| format!("unknown source {other}"))?
            .to_string(),
    };
    home.parse().map_err(|e| format!("{e}"))
}

/// What a click on the button asks for, or None for any other navigation.
pub fn add_request(site: &str, url: &Url) -> Option<AddRequest> {
    if url.host_str() != Some(ADD_HOST) {
        return None;
    }
    let page = url
        .query_pairs()
        .find(|(key, _)| key == "u")
        .map(|(_, value)| value.into_owned())?;
    let parsed: Url = page.parse().ok()?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return None;
    }
    Some(AddRequest {
        site: site.to_string(),
        rj: dlsite_auth::rj_from_url(&parsed),
        url: page,
    })
}

/// Opens (or focuses) the browser window for a source, optionally on a page.
#[tauri::command]
pub async fn source_browse_open(
    app: AppHandle,
    site: String,
    url: Option<String>,
) -> Result<(), String> {
    let target = start_url(&site, url.as_deref())?;
    let label = window_label(&site);
    if let Some(window) = app.get_webview_window(&label) {
        if url.is_some() {
            window.navigate(target).map_err(|e| e.to_string())?;
        }
        let _ = window.unminimize();
        return window.set_focus().map_err(|e| e.to_string());
    }
    let notify = app.clone();
    let site_for_nav = site.clone();
    let title = match site.as_str() {
        "dlsite" => "DLsite",
        "youtube" => "YouTube",
        "bilibili" => "Bilibili",
        "douyin" => "抖音",
        "tiktok" => "TikTok",
        _ => "Source",
    };
    let mut builder = WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(target))
        .title(format!("{title} · YUZUKI"))
        .inner_size(1200.0, 820.0)
        .initialization_script(ADD_BUTTON_SCRIPT)
        .on_navigation(move |url| {
            if let Some(request) = add_request(&site_for_nav, url) {
                let _ = notify.emit_to("main", BROWSE_ADD_EVENT, request);
                return false;
            }
            url.host_str() != Some(ADD_HOST)
                && matches!(url.scheme(), "https" | "http" | "about" | "blob" | "data")
        });
    if let Some(dir) = crate::webview_data_dir() {
        builder = builder.data_directory(dir.join(label));
    }
    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

/// Takes the DLsite session from the DLsite browser window, so signing in
/// there is enough for official downloads.
#[tauri::command]
pub async fn dlsite_browse_session(app: AppHandle) -> Result<dlsite_auth::SessionStatus, String> {
    let window = app
        .get_webview_window(&window_label("dlsite"))
        .ok_or("Open DLsite in YUZUKI and sign in first")?;
    dlsite_auth::capture_session(&window).await?;
    Ok(dlsite_auth::status())
}

/// Writes the site window's cookies as a private Netscape cookie file for one
/// yt-dlp run (deleted by the job when it ends).
fn export_cookies(app: &AppHandle, site: &str) -> Option<PathBuf> {
    let window = app.get_webview_window(&window_label(site))?;
    let mut lines = vec!["# Netscape HTTP Cookie File".to_string()];
    for host in web_video::cookie_hosts(site) {
        let url: Url = host.parse().ok()?;
        let fallback = url.host_str().unwrap_or_default().to_string();
        for cookie in window.cookies_for_url(url).ok()? {
            let expires = cookie
                .expires_datetime()
                .map(|time| time.unix_timestamp())
                .unwrap_or(0);
            lines.push(web_video::netscape_line(
                cookie.domain().unwrap_or(&fallback),
                cookie.path().unwrap_or("/"),
                cookie.secure().unwrap_or(false),
                expires,
                cookie.name(),
                cookie.value(),
            ));
        }
    }
    if lines.len() == 1 {
        return None;
    }
    let dir = crate::data_root::get()?.join("tmp");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("cookies-{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, lines.join("\n") + "\n").ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Some(path)
}

#[derive(Debug, Serialize)]
pub struct WebVideoQueued {
    pub job_id: String,
    pub site: String,
}

/// Queues a YouTube / Bilibili / Douyin / TikTok page for download and import.
/// Async on purpose: reading a webview's cookies from a sync command (which
/// runs on the main thread) deadlocks on Windows (Tauri cookies_for_url docs).
#[tauri::command]
pub async fn web_video_enqueue(
    app: AppHandle,
    url: String,
    dest_dir: String,
    media: Option<String>,
) -> Result<WebVideoQueued, String> {
    let parsed: Url = url
        .trim()
        .parse()
        .map_err(|_| format!("Not a link: {url}"))?;
    let site = web_video::site_for(&parsed)
        .ok_or("Only YouTube, Bilibili, Douyin and TikTok links can be added this way")?;
    let dest = dest_dir.trim();
    if dest.is_empty() || !std::path::Path::new(dest).is_absolute() {
        return Err("Choose a download folder first".into());
    }
    let media = match media.as_deref() {
        Some("video") => "video",
        _ => "audio",
    };
    let cookies = export_cookies(&app, site);
    let jobs = app.state::<JobsState>();
    let job = jobs
        .0
        .submit(
            NewJob::new(web_video::WEB_VIDEO_JOB, 0).input(web_video::job_input(
                parsed.as_str(),
                dest,
                media,
                cookies.as_deref(),
            )),
        )
        .inspect_err(|_| {
            if let Some(path) = &cookies {
                let _ = std::fs::remove_file(path);
            }
        })?;
    Ok(WebVideoQueued {
        job_id: job.id,
        site: site.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_button_navigation_becomes_a_request() {
        let click: Url =
            "https://add.yuzuki.invalid/?u=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3Dabc"
                .parse()
                .unwrap();
        let request = add_request("youtube", &click).unwrap();
        assert_eq!(request.url, "https://www.youtube.com/watch?v=abc");
        assert_eq!(request.rj, None);

        let work = format!(
            "https://add.yuzuki.invalid/?u={}",
            "https%3A%2F%2Fwww.dlsite.com%2Fmaniax%2Fwork%2F%3D%2Fproduct_id%2FRJ01234567.html"
        );
        let request = add_request("dlsite", &work.parse().unwrap()).unwrap();
        assert_eq!(request.rj.as_deref(), Some("RJ01234567"));
    }

    #[test]
    fn other_navigation_and_bad_targets_are_not_requests() {
        let page: Url = "https://www.youtube.com/watch?v=abc".parse().unwrap();
        assert_eq!(add_request("youtube", &page), None);
        let script: Url = "https://add.yuzuki.invalid/?u=javascript%3Aalert(1)"
            .parse()
            .unwrap();
        assert_eq!(add_request("youtube", &script), None);
    }

    #[test]
    fn start_url_rejects_pages_from_other_sites() {
        assert!(start_url("youtube", Some("https://www.bilibili.com/video/BV1")).is_err());
        assert!(start_url("bilibili", Some("https://www.bilibili.com/video/BV1")).is_ok());
        assert!(start_url("youtube", None).is_ok());
        assert!(start_url("nope", None).is_err());
    }
}
