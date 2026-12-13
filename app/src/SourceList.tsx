import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

// Content sources in the sidebar (docs/08). Every row does something:
// local opens a folder import, the others open the site in an in-app browser
// window whose "添加到 YUZUKI" button sends the page back here
// (source-browse-add). Downloads land in the media library on their own.

export const DOWNLOAD_DIR_KEY = "yuzuki.dlsite.destDir";
const ADD_EVENT = "source-browse-add";

export const WEB_SOURCES = [
  { id: "dlsite", label: "DLsite", glyph: "◉", hint: "已购作品官方下载" },
  { id: "youtube", label: "YouTube", glyph: "▶", hint: "长视频 ASMR" },
  { id: "bilibili", label: "Bilibili", glyph: "▣", hint: "B 站视频" },
  { id: "douyin", label: "抖音", glyph: "♪", hint: "Douyin" },
  { id: "tiktok", label: "TikTok", glyph: "♫", hint: "TikTok" },
] as const;

interface AddRequest {
  site: string;
  url: string;
  rj: string | null;
}

function text(err: unknown) {
  return err instanceof Error ? err.message : String(err);
}

async function downloadDir(): Promise<string | null> {
  const saved = localStorage.getItem(DOWNLOAD_DIR_KEY)?.trim();
  if (saved) return saved;
  const picked = await open({ directory: true, title: "选择下载文件夹（只问一次）" });
  if (typeof picked !== "string" || !picked) return null;
  localStorage.setItem(DOWNLOAD_DIR_KEY, picked);
  return picked;
}

/** Queues one page (from the browser button or a pasted link). */
export async function addFromSource(request: AddRequest): Promise<string> {
  const dest = await downloadDir();
  if (!dest) throw new Error("没有选择下载文件夹");
  if (request.site === "dlsite") {
    if (!request.rj) throw new Error("请先打开一个 DLsite 作品页面，再点添加");
    const enqueue = () =>
      invoke("download_enqueue", {
        input: { source_id: "dlsite", remote_id: request.rj, asset_ids: ["dlsite-owned-archive"], dest_dir: dest },
      });
    try {
      await enqueue();
    } catch (err) {
      if (!/sign in|session|unauthor/i.test(text(err))) throw err;
      // Signed in inside the DLsite window only: take that session and retry.
      await invoke("dlsite_browse_session");
      await enqueue();
    }
    return `${request.rj} 已加入下载队列，下载完成后自动进入媒体库`;
  }
  await invoke("web_video_enqueue", { url: request.url, destDir: dest, media: "audio" });
  return "已加入下载队列，完成后自动进入媒体库";
}

export function siteForLink(link: string): string | null {
  try {
    const host = new URL(link).hostname.toLowerCase();
    const on = (domain: string) => host === domain || host.endsWith("." + domain);
    if (on("dlsite.com")) return "dlsite";
    if (on("youtube.com") || on("youtu.be")) return "youtube";
    if (on("bilibili.com") || on("b23.tv")) return "bilibili";
    if (on("douyin.com") || on("iesdouyin.com")) return "douyin";
    if (on("tiktok.com")) return "tiktok";
  } catch {
    // not a URL
  }
  return null;
}

export function rjFromLink(link: string): string | null {
  const match = /product_id\/(RJ\d{6,8})/i.exec(link);
  return match ? match[1].toUpperCase() : null;
}

/** Listens for the browser windows' add button for the app's lifetime. */
export function useSourceAdd(notify: (message: string, error?: boolean) => void) {
  useEffect(() => {
    const pending = listen<AddRequest>(ADD_EVENT, (event) => {
      addFromSource(event.payload).then(
        (message) => notify(message),
        (err) => notify(text(err), true),
      );
    });
    return () => void pending.then((stop) => stop());
  }, [notify]);
}

export default function SourceList({
  onImportFolder,
  notify,
}: {
  onImportFolder: () => void;
  notify: (message: string, error?: boolean) => void;
}) {
  const [link, setLink] = useState("");
  const [busy, setBusy] = useState(false);

  const openSite = (site: string) =>
    invoke("source_browse_open", { site, url: null }).catch((err) => notify(text(err), true));

  const addLink = async () => {
    const value = link.trim();
    const site = siteForLink(value);
    if (!site) {
      notify("支持 DLsite / YouTube / Bilibili / 抖音 / TikTok 链接", true);
      return;
    }
    setBusy(true);
    try {
      notify(await addFromSource({ site, url: value, rj: rjFromLink(value) }));
      setLink("");
    } catch (err) {
      notify(text(err), true);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <button className="source-row" onClick={onImportFolder} title="Import a local folder">
        <span>⌁</span>
        <span>本地文件夹</span>
      </button>
      {WEB_SOURCES.map((source) => (
        <button
          key={source.id}
          className="source-row"
          title={`在 YUZUKI 里打开 ${source.label}，页面右下角一键添加`}
          onClick={() => void openSite(source.id)}
        >
          <span>{source.glyph}</span>
          <span>{source.label}</span>
          <small>{source.hint}</small>
        </button>
      ))}
      <form
        className="source-link"
        onSubmit={(event) => {
          event.preventDefault();
          void addLink();
        }}
      >
        <input
          type="url"
          value={link}
          placeholder="粘贴链接，一键添加"
          onChange={(event) => setLink(event.target.value)}
        />
        <button type="submit" disabled={busy || !link.trim()}>
          {busy ? "…" : "添加"}
        </button>
      </form>
    </>
  );
}
