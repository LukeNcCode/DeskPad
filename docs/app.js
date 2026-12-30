(() => {
  "use strict";

  const REPO = "LukeNcCode/DeskPad";

  /* ==================== 1. Clean Light / Dark Theme Toggle ==================== */
  const root = document.documentElement;
  const themeToggle = document.getElementById("themeToggle");
  const metaTheme = document.querySelector('meta[name="theme-color"]');

  function applyTheme(mode) {
    const next = mode === "dark" ? "dark" : "light";
    root.setAttribute("data-theme", next);
    if (themeToggle) {
      themeToggle.textContent = next === "dark" ? "浅色" : "深色";
    }
    if (metaTheme) {
      metaTheme.setAttribute("content", next === "dark" ? "#0a0b0f" : "#f5f5f7");
    }
  }

  try {
    const saved = localStorage.getItem("deskpad_site_theme");
    if (saved === "dark" || saved === "light") {
      applyTheme(saved);
    } else if (window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches) {
      applyTheme("dark");
    }
  } catch {
    applyTheme("light");
  }

  if (themeToggle) {
    themeToggle.addEventListener("click", () => {
      const next = root.getAttribute("data-theme") === "dark" ? "light" : "dark";
      applyTheme(next);
      try {
        localStorage.setItem("deskpad_site_theme", next);
      } catch {
        // Ignore storage errors in private browsing
      }
    });
  }

  function isTrustedReleaseUrl(raw) {
    try {
      const u = new URL(String(raw || ""));
      return (
        u.protocol === "https:" &&
        u.hostname === "github.com" &&
        u.pathname.startsWith(`/${REPO}/releases/`)
      );
    } catch {
      return false;
    }
  }

  function isSafeLocalMediaSrc(raw) {
    const s = String(raw || "").trim();
    if (!s || s.startsWith("/") || s.includes("\\") || s.includes("..")) return false;
    if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(s)) return false;
    return /^media\/[A-Za-z0-9._/-]+\.(png|jpe?g|webp|gif|mp4|webm)$/i.test(s);
  }

  /* ==================== 2. Live GitHub Release Auto-Sync ==================== */
  async function syncLatestRelease() {
    try {
      const resp = await fetch(`https://api.github.com/repos/${REPO}/releases/latest`, {
        headers: { Accept: "application/vnd.github+json" },
      });
      if (!resp.ok) return;
      const rel = await resp.json();
      const tag = String(rel?.tag_name || "").trim();
      const assets = Array.isArray(rel?.assets) ? rel.assets : [];
      const exe = assets.find((a) => /\.exe$/i.test(String(a?.name || "")));

      if (tag) {
        document.querySelectorAll(".js-version-tag, .js-version-short").forEach((el) => {
          el.textContent = tag;
        });
      }
      if (isTrustedReleaseUrl(rel?.html_url)) {
        document.querySelectorAll(".js-release-link").forEach((el) => {
          el.setAttribute("href", rel.html_url);
        });
      }
      if (isTrustedReleaseUrl(exe?.browser_download_url)) {
        document.querySelectorAll(".js-download-link").forEach((el) => {
          el.setAttribute("href", exe.browser_download_url);
        });
      }
      if (exe?.size) {
        const mb = (Number(exe.size) / (1024 * 1024)).toFixed(1) + " MB";
        document.querySelectorAll(".js-installer-size").forEach((el) => {
          el.textContent = mb;
        });
      }
    } catch {
      // Offline / API rate limit: static v4.11.0 fallback stays intact
    }
  }
  syncLatestRelease();

  /* ==================== 3. Optional Real Windows 11 Screenshot / Video Gallery ==================== */
  const mediaSection = document.getElementById("mediaShowcase");
  const mediaTabs = document.getElementById("mediaTabs");
  const mediaViewport = document.getElementById("mediaViewport");
  const mediaCaption = document.getElementById("mediaCaption");

  async function initRealMediaShowcase() {
    if (!mediaSection || !mediaTabs || !mediaViewport) return;
    try {
      const resp = await fetch("media/manifest.json");
      if (!resp.ok) return;
      const cfg = await resp.json();
      const items = Array.isArray(cfg?.items)
        ? cfg.items.filter((it) => it && typeof it.src === "string" && isSafeLocalMediaSrc(it.src))
        : [];
      if (!items.length) return;

      const renderItem = (idx) => {
        const item = items[idx] || items[0];
        const src = item.src.trim();
        mediaViewport.replaceChildren();
        if (/\.(mp4|webm)$/i.test(src)) {
          const video = document.createElement("video");
          video.src = src;
          video.autoplay = true;
          video.loop = true;
          video.muted = true;
          video.playsInline = true;
          video.controls = true;
          mediaViewport.appendChild(video);
        } else {
          const img = document.createElement("img");
          img.src = src;
          img.alt = String(item.label || "DeskPad Windows 11 实机截图");
          mediaViewport.appendChild(img);
        }
        if (mediaCaption) {
          mediaCaption.textContent = String(item.caption || "");
          mediaCaption.hidden = !item.caption;
        }
        mediaTabs.querySelectorAll(".media-tab").forEach((b, i) => {
          b.classList.toggle("is-active", i === idx);
          b.setAttribute("aria-selected", String(i === idx));
        });
      };

      mediaTabs.replaceChildren();
      if (items.length > 1) {
        items.forEach((it, idx) => {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "media-tab" + (idx === 0 ? " is-active" : "");
          btn.role = "tab";
          btn.textContent = String(it.label || `画面 ${idx + 1}`);
          btn.addEventListener("click", () => renderItem(idx));
          mediaTabs.appendChild(btn);
        });
      }
      renderItem(0);
      mediaSection.hidden = false;
    } catch {
      // Keep media showcase cleanly hidden when no manifest items are configured
    }
  }
  initRealMediaShowcase();
})();
