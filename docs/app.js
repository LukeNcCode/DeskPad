(() => {
  "use strict";

  const REPO = "LukeNcCode/DeskPad";
  const toastEl = document.getElementById("toastBar");
  let toastTimer = null;

  function showToast(msg) {
    if (!toastEl) return;
    toastEl.textContent = msg;
    toastEl.classList.add("is-shown");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => toastEl.classList.remove("is-shown"), 2200);
  }

  /* ==================== 1. Live GitHub Release Auto-Sync ==================== */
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
      if (rel?.html_url) {
        document.querySelectorAll(".js-release-link").forEach((el) => {
          el.setAttribute("href", rel.html_url);
        });
      }
      if (exe?.browser_download_url) {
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
      // Offline / API rate limit: fallback static v4.11.0 URLs stay intact
    }
  }
  syncLatestRelease();

  /* ==================== 2. Optional Real Screenshot Manifest ==================== */
  const heroRealShot = document.getElementById("heroRealShot");
  const realShotTab = document.getElementById("realShotTab");
  if (heroRealShot && realShotTab) {
    fetch("media/manifest.json")
      .then((r) => (r.ok ? r.json() : null))
      .then((cfg) => {
        const src = cfg && typeof cfg.heroDesktop === "string" ? cfg.heroDesktop.trim() : "";
        if (!src) return;
        const probe = new Image();
        probe.onload = () => {
          heroRealShot.src = src;
          realShotTab.hidden = false;
        };
        probe.src = src;
      })
      .catch(() => {});
  }

  /* ==================== 3. Interactive Hero Desktop Stage ==================== */
  const stage = document.getElementById("heroStage");
  const stageHint = document.getElementById("stageHint");
  const simDock = document.getElementById("simDock");
  const simThemeBtn = document.getElementById("simThemeBtn");
  const simThemeLabel = document.getElementById("simThemeLabel");
  const topbarAppLabel = document.getElementById("topbarAppLabel");
  const trayFlyout = document.getElementById("simTrayFlyout");
  const lpInput = document.getElementById("lpSearchInput");
  const lpClear = document.getElementById("lpClearBtn");
  const lpGrid = document.getElementById("lpGrid");
  const spInput = document.getElementById("spSearchInput");
  const spResults = document.getElementById("spResults");
  const spLatency = document.getElementById("spLatency");

  const popovers = {
    audio: document.getElementById("popoverAudio"),
    power: document.getElementById("popoverPower"),
    clock: document.getElementById("popoverClock"),
  };

  const STAGE_HINTS = {
    dock: "把鼠标移到底部 Dock 体验放大手感，或点击右上角切换黑曜石暗色玻璃。",
    launchpad: "直接在搜索框输入 wx、vsc、qq 或中文，体验启动台拼音实时过滤。",
    spotlight: "输入 pdf、deskpad 或 wx，模拟 NTFS 内存映射 0.1 ms 检索结果。",
    realshot: "当前展示 Windows 11 真机实拍图，点左侧按钮可切回可交互演示。",
  };

  function closeAllPopovers() {
    Object.values(popovers).forEach((el) => {
      if (el) el.hidden = true;
    });
    if (trayFlyout) trayFlyout.hidden = true;
  }

  function setStageMode(mode) {
    if (!stage) return;
    closeAllPopovers();
    stage.dataset.mode = mode;
    if (heroRealShot) heroRealShot.hidden = mode !== "realshot";
    document.querySelectorAll(".seg-btn").forEach((btn) => {
      const on = btn.dataset.stageMode === mode;
      btn.classList.toggle("is-active", on);
      btn.setAttribute("aria-selected", String(on));
    });
    if (stageHint && STAGE_HINTS[mode]) {
      stageHint.textContent = STAGE_HINTS[mode];
    }
    if (mode === "launchpad" && lpInput) {
      setTimeout(() => lpInput.focus({ preventScroll: true }), 140);
    } else if (mode === "spotlight" && spInput) {
      setTimeout(() => spInput.focus({ preventScroll: true }), 120);
    }
  }

  document.querySelectorAll(".seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => setStageMode(btn.dataset.stageMode));
  });

  if (simThemeBtn && stage) {
    simThemeBtn.addEventListener("click", () => {
      const next = stage.dataset.theme === "dark" ? "light" : "dark";
      stage.dataset.theme = next;
      if (simThemeLabel) simThemeLabel.textContent = next === "dark" ? "黑曜石暗色" : "浅色玻璃";
    });
  }

  const topbarLaunchBtn = document.getElementById("topbarLaunchBtn");
  if (topbarLaunchBtn) {
    topbarLaunchBtn.addEventListener("click", () => {
      setStageMode(stage?.dataset.mode === "launchpad" ? "dock" : "launchpad");
    });
  }

  const lpCloseBtn = document.getElementById("lpCloseBtn");
  if (lpCloseBtn) lpCloseBtn.addEventListener("click", () => setStageMode("dock"));

  const simLaunchpad = document.getElementById("simLaunchpad");
  if (simLaunchpad) {
    simLaunchpad.addEventListener("click", (e) => {
      if (e.target === simLaunchpad) setStageMode("dock");
    });
  }

  const simSpotlight = document.getElementById("simSpotlight");
  if (simSpotlight) {
    simSpotlight.addEventListener("click", (e) => {
      if (e.target === simSpotlight) setStageMode("dock");
    });
  }

  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && stage && stage.dataset.mode !== "dock") {
      setStageMode("dock");
    }
  });

  // Topbar Popovers
  document.querySelectorAll("[data-popover]").forEach((btn) => {
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      const key = btn.dataset.popover;
      const target = popovers[key];
      if (!target) return;
      const wasHidden = target.hidden;
      closeAllPopovers();
      target.hidden = !wasHidden;
    });
  });

  if (stage) {
    stage.addEventListener("click", (e) => {
      if (!e.target.closest(".sim-popover, [data-popover], .sim-tray-flyout, [data-action='tray']")) {
        closeAllPopovers();
      }
    });
  }

  // Volume slider + selectable rows
  const volSlider = document.getElementById("volSlider");
  const volValue = document.getElementById("volValue");
  if (volSlider && volValue) {
    volSlider.addEventListener("input", () => {
      volValue.textContent = `${volSlider.value}%`;
    });
  }

  ["audioDeviceList", "powerPlanList"].forEach((id) => {
    const list = document.getElementById(id);
    if (!list) return;
    list.addEventListener("click", (e) => {
      const btn = e.target.closest(".pop-row");
      if (!btn) return;
      list.querySelectorAll(".pop-row").forEach((r) => r.classList.remove("is-selected"));
      btn.classList.add("is-selected");
      showToast(`已切换：${btn.textContent.trim()}`);
    });
  });

  // Real-time simulated Topbar clock + mini calendar
  const simClock = document.getElementById("simClock");
  const popClockBig = document.getElementById("popClockBig");
  const popClockDate = document.getElementById("popClockDate");
  const miniCalGrid = document.getElementById("miniCalGrid");

  function updateClock() {
    const now = new Date();
    const pad = (n) => String(n).padStart(2, "0");
    const hm = `${pad(now.getHours())}:${pad(now.getMinutes())}`;
    const hms = `${hm}:${pad(now.getSeconds())}`;
    if (simClock) simClock.textContent = hm;
    if (popClockBig) popClockBig.textContent = hms;
    if (popClockDate) {
      const dows = ["星期日", "星期一", "星期二", "星期三", "星期四", "星期五", "星期六"];
      popClockDate.textContent = `${now.getFullYear()} 年 ${now.getMonth() + 1} 月 ${now.getDate()} 日 · ${dows[now.getDay()]}`;
    }
  }
  updateClock();
  setInterval(updateClock, 1000);

  if (miniCalGrid) {
    const now = new Date();
    const y = now.getFullYear();
    const m = now.getMonth();
    const today = now.getDate();
    const firstDow = new Date(y, m, 1).getDay();
    const daysInMonth = new Date(y, m + 1, 0).getDate();
    const frag = document.createDocumentFragment();
    ["日", "一", "二", "三", "四", "五", "六"].forEach((d) => {
      const s = document.createElement("span");
      s.className = "cal-dow";
      s.textContent = d;
      frag.appendChild(s);
    });
    for (let i = 0; i < firstDow; i++) {
      frag.appendChild(document.createElement("span"));
    }
    for (let d = 1; d <= daysInMonth; d++) {
      const s = document.createElement("span");
      s.textContent = String(d);
      if (d === today) s.className = "cal-today";
      frag.appendChild(s);
    }
    miniCalGrid.appendChild(frag);
  }

  // Gaussian Magnification on Simulated Dock
  if (simDock) {
    const items = [...simDock.querySelectorAll(".dock-item")];
    simDock.addEventListener("mousemove", (e) => {
      const mouseX = e.clientX;
      items.forEach((item) => {
        const rect = item.getBoundingClientRect();
        const center = rect.left + rect.width / 2;
        const dist = Math.abs(mouseX - center);
        const sigma = 68;
        const boost = Math.exp(-(dist * dist) / (2 * sigma * sigma));
        const scale = 1 + boost * 0.44;
        const lift = boost * 10;
        const margin = boost * 8;
        item.style.transform = `translateY(${-lift.toFixed(1)}px) scale(${scale.toFixed(3)})`;
        item.style.marginLeft = `${margin.toFixed(1)}px`;
        item.style.marginRight = `${margin.toFixed(1)}px`;
      });
    });

    simDock.addEventListener("mouseleave", () => {
      items.forEach((item) => {
        item.style.transform = "";
        item.style.marginLeft = "";
        item.style.marginRight = "";
      });
    });

    items.forEach((item) => {
      item.addEventListener("click", (e) => {
        e.stopPropagation();
        const act = item.dataset.action;
        if (act === "launchpad") {
          setStageMode("launchpad");
        } else if (act === "spotlight") {
          setStageMode("spotlight");
        } else if (act === "tray" && trayFlyout) {
          const wasHidden = trayFlyout.hidden;
          closeAllPopovers();
          trayFlyout.hidden = !wasHidden;
        } else if (act === "focus" && item.dataset.app) {
          if (topbarAppLabel) topbarAppLabel.textContent = item.dataset.app;
          showToast(`已切到 ${item.dataset.app}`);
        }
      });
    });
  }

  // Launchpad Pinyin Search Demo
  const LP_APPS = [
    { name: "微信", py: "wx weixin wechat", glyph: "微", bg: "#1ea849" },
    { name: "QQ", py: "qq tengxun", glyph: "Q", bg: "#1f9be8" },
    { name: "VS Code", py: "vsc vscode code kaifa", glyph: "</>", bg: "#147cd4" },
    { name: "Chrome", py: "chrome liulanqi gg", glyph: "C", bg: "#df483a" },
    { name: "网易云音乐", py: "wy wyy wangyiyun yinyue music", glyph: "乐", bg: "#d62634" },
    { name: "飞书", py: "fs feishu lark", glyph: "飞", bg: "#2969f0" },
    { name: "剪映", py: "jy jianying shipin", glyph: "剪", bg: "#1d2028" },
    { name: "Steam", py: "steam youxi", glyph: "S", bg: "#1b3352" },
    { name: "Photoshop", py: "ps photoshop sheji", glyph: "Ps", bg: "#0d284d" },
    { name: "终端", py: "zd zhongduan terminal wt cmd", glyph: ">_", bg: "#242934" },
  ];

  function renderLaunchpad(query = "") {
    if (!lpGrid) return;
    const q = query.trim().toLowerCase();
    const list = q
      ? LP_APPS.filter((a) => a.name.toLowerCase().includes(q) || a.py.includes(q))
      : LP_APPS;
    lpGrid.innerHTML = "";
    if (!list.length) {
      const empty = document.createElement("div");
      empty.className = "lp-empty";
      empty.textContent = `未找到匹配 "${query.trim()}" 的应用`;
      lpGrid.appendChild(empty);
      return;
    }
    list.forEach((app) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "lp-app";
      btn.innerHTML = `<span class="lp-app-ico" style="background:${app.bg}">${app.glyph}</span><span class="lp-app-name">${app.name}</span>`;
      btn.addEventListener("click", () => {
        if (topbarAppLabel) topbarAppLabel.textContent = app.name;
        setStageMode("dock");
        showToast(`启动 ${app.name}`);
      });
      lpGrid.appendChild(btn);
    });
  }
  renderLaunchpad();

  if (lpInput) {
    lpInput.addEventListener("input", () => {
      if (lpClear) lpClear.hidden = !lpInput.value;
      renderLaunchpad(lpInput.value);
    });
  }
  if (lpClear && lpInput) {
    lpClear.addEventListener("click", () => {
      lpInput.value = "";
      lpClear.hidden = true;
      renderLaunchpad("");
      lpInput.focus();
    });
  }

  // Spotlight NTFS Search Demo
  const SP_ITEMS = [
    { name: "DeskPad-Setup-4.11.0.exe", path: "D:\\MyProject\\DeskPad\\dist", kind: "安装包", keys: "deskpad exe setup 4.11" },
    { name: "交付清单.pdf", path: "C:\\Users\\Desktop", kind: "PDF 文档", keys: "pdf jiaofu qingdan *.pdf" },
    { name: "产品设计评审.pdf", path: "D:\\Documents\\2026", kind: "PDF 文档", keys: "pdf chanpin sheji *.pdf" },
    { name: "微信", path: "C:\\Program Files\\Tencent\\Weixin", kind: "应用", keys: "wx weixin wechat" },
    { name: "Visual Studio Code", path: "C:\\Users\\AppData\\Local\\Programs\\VS Code", kind: "应用", keys: "vsc vscode code" },
    { name: "renderer.rs", path: "D:\\MyProject\\DeskPad\\crates\\deskpad\\src\\graphics", kind: "Rust 源码", keys: "deskpad rs renderer" },
    { name: "产品方案.docx", path: "C:\\Users\\Desktop", kind: "Word 文档", keys: "doc docx chanpin fangan" },
  ];

  function renderSpotlight(query = "") {
    if (!spResults) return;
    const raw = query.trim().toLowerCase();
    const tokens = raw.replace(/\*\./g, "").split(/\s+/).filter(Boolean);
    const list = tokens.length
      ? SP_ITEMS.filter((it) =>
          tokens.every((t) => it.name.toLowerCase().includes(t) || it.path.toLowerCase().includes(t) || it.keys.includes(t))
        )
      : SP_ITEMS.slice(0, 5);
    if (spLatency) {
      spLatency.textContent = tokens.length ? "0.1 ms" : "就绪";
    }
    spResults.innerHTML = "";
    if (!list.length) {
      const row = document.createElement("div");
      row.className = "sp-row";
      row.innerHTML = `<span class="sp-row-path">未找到匹配文件，试试输入 pdf、deskpad 或 wx</span>`;
      spResults.appendChild(row);
      return;
    }
    list.slice(0, 5).forEach((it) => {
      const row = document.createElement("div");
      row.className = "sp-row";
      row.innerHTML = `
        <div style="min-width:0">
          <div class="sp-row-name">${it.name}</div>
          <div class="sp-row-path mono">${it.path}</div>
        </div>
        <span class="sp-row-kind">${it.kind}</span>
      `;
      spResults.appendChild(row);
    });
  }
  renderSpotlight();

  if (spInput) {
    spInput.addEventListener("input", () => renderSpotlight(spInput.value));
  }

  /* ==================== 4. Before / After Split Curtain ==================== */
  const compareStage = document.getElementById("compareStage");
  const compareBefore = document.getElementById("compareBefore");
  const compareDivider = document.getElementById("compareDivider");

  if (compareStage && compareBefore && compareDivider) {
    let pct = 46;
    let dragging = false;

    function applySplit(nextPct) {
      pct = Math.max(8, Math.min(92, nextPct));
      compareBefore.style.clipPath = `inset(0 ${(100 - pct).toFixed(2)}% 0 0)`;
      compareDivider.style.left = `${pct.toFixed(2)}%`;
      compareDivider.setAttribute("aria-valuenow", String(Math.round(pct)));
    }

    function updateFromClientX(clientX) {
      const rect = compareStage.getBoundingClientRect();
      if (rect.width <= 0) return;
      applySplit(((clientX - rect.left) / rect.width) * 100);
    }

    compareStage.addEventListener("pointerdown", (e) => {
      e.preventDefault();
      dragging = true;
      compareStage.setPointerCapture(e.pointerId);
      updateFromClientX(e.clientX);
    });
    compareStage.addEventListener("pointermove", (e) => {
      if (dragging) {
        e.preventDefault();
        updateFromClientX(e.clientX);
      }
    });
    compareStage.addEventListener("pointerup", () => {
      dragging = false;
    });
    compareStage.addEventListener("pointercancel", () => {
      dragging = false;
    });
    compareDivider.addEventListener("keydown", (e) => {
      if (e.key === "ArrowLeft") applySplit(pct - 5);
      if (e.key === "ArrowRight") applySplit(pct + 5);
    });
  }

  /* ==================== 5. Cinema Liquid Glass Lab ==================== */
  const glassViewport = document.getElementById("glassViewport");
  const glassModeTag = document.getElementById("glassModeTag");
  const angleSlider = document.getElementById("angleSlider");
  const angleVal = document.getElementById("angleVal");

  document.querySelectorAll("[data-glass-mode]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const mode = btn.dataset.glassMode;
      if (glassViewport) glassViewport.dataset.glass = mode;
      if (glassModeTag) {
        glassModeTag.textContent =
          mode === "dark" ? "OBSIDIAN DARK · HLSL D3D11" : "CRYSTAL LIGHT · HLSL D3D11";
      }
      document.querySelectorAll("[data-glass-mode]").forEach((b) => {
        b.classList.toggle("is-active", b === btn);
      });
    });
  });

  if (angleSlider && glassViewport && angleVal) {
    angleSlider.addEventListener("input", () => {
      glassViewport.style.setProperty("--light-angle", `${angleSlider.value}deg`);
      angleVal.textContent = `${angleSlider.value}°`;
    });
  }

  /* ==================== 6. Screenshot Color Loupe & Pin Opacity ==================== */
  const capCanvas = document.getElementById("capCanvas");
  const capLoupe = document.getElementById("capLoupe");
  const loupeSwatch = document.getElementById("loupeSwatch");
  const loupeHex = document.getElementById("loupeHex");
  const pinSlider = document.getElementById("pinOpacitySlider");
  const pinCard = document.getElementById("capPinCard");
  const pinText = document.getElementById("pinOpacityText");

  const SAMPLE_COLORS = ["#2E6BE6", "#1D9A7A", "#D9822B", "#263147", "#36294A", "#1F3C3D"];
  let currentHex = "#2E6BE6";

  if (capCanvas && capLoupe && loupeSwatch && loupeHex) {
    capCanvas.addEventListener("mousemove", (e) => {
      const rect = capCanvas.getBoundingClientRect();
      const rx = (e.clientX - rect.left) / Math.max(1, rect.width);
      const ry = (e.clientY - rect.top) / Math.max(1, rect.height);
      let idx = 0;
      if (ry < 0.52) {
        idx = rx < 0.38 ? 0 : rx < 0.72 ? 1 : 2;
      } else {
        idx = rx < 0.34 ? 3 : rx < 0.67 ? 4 : 5;
      }
      currentHex = SAMPLE_COLORS[idx];
      loupeSwatch.style.background = currentHex;
      loupeHex.textContent = currentHex;

      const x = Math.min(rect.width - 132, Math.max(10, e.clientX - rect.left + 14));
      const y = Math.min(rect.height - 56, Math.max(10, e.clientY - rect.top - 20));
      capLoupe.style.left = `${x}px`;
      capLoupe.style.top = `${y}px`;
      capLoupe.style.right = "auto";
    });

    capCanvas.addEventListener("click", () => {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(currentHex).catch(() => {});
      }
      showToast(`已复制色值 ${currentHex}`);
    });
  }

  if (pinSlider && pinCard && pinText) {
    pinSlider.addEventListener("input", () => {
      pinCard.style.opacity = String(Number(pinSlider.value) / 100);
      pinText.textContent = `${pinSlider.value}%`;
    });
  }

  /* ==================== 7. Clipboard History Filter Demo ==================== */
  const CLIP_ITEMS = [
    { kind: "text", pin: true, text: "RUSTFLAGS='-D warnings' cargo check --workspace", meta: "收藏 · 刚刚" },
    { kind: "image", pin: false, text: "PNG 截图 · 2560 × 1440 · 可一键贴图", meta: "图片 · 3 分钟前" },
    { kind: "text", pin: false, text: "https://github.com/LukeNcCode/DeskPad/releases", meta: "文本 · 12 分钟前" },
    { kind: "text", pin: true, text: "已自动过滤密码管理器隐私条目", meta: "收藏 · 昨天" },
  ];

  const clipList = document.getElementById("clipList");
  function renderClips(filter = "all") {
    if (!clipList) return;
    const rows =
      filter === "all"
        ? CLIP_ITEMS
        : filter === "pin"
          ? CLIP_ITEMS.filter((c) => c.pin)
          : CLIP_ITEMS.filter((c) => c.kind === filter);
    clipList.innerHTML = "";
    rows.forEach((c) => {
      const div = document.createElement("div");
      div.className = "clip-row";
      div.innerHTML = `<span class="clip-row-text">${c.text}</span><span class="clip-row-meta mono">${c.meta}</span>`;
      clipList.appendChild(div);
    });
  }
  renderClips("all");

  document.querySelectorAll("[data-clip-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll("[data-clip-filter]").forEach((b) => b.classList.remove("is-active"));
      btn.classList.add("is-active");
      renderClips(btn.dataset.clipFilter);
    });
  });
})();
