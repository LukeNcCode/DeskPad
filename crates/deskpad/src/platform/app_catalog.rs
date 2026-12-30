use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{GUID, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, CLSCTX_LOCAL_SERVER,
};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::Shell::{
    AO_NONE, ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder,
    IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DEFAULT,
    SHGetKnownFolderItem, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, PostMessageW};

use crate::core::ipc::WM_DESKPAD_APPS_INDEXED;
use crate::platform::shortcuts;
use crate::core::win32_util::ComGuard;

/// `System.Link.TargetParsingPath` (`{B9B4B3FC-2B51-4A42-B5D8-324146AFCF25}`, pid 2).
const PKEY_LINK_TARGET_PARSING_PATH: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xB9B4B3FC_2B51_4A42_B5D8_324146AFCF25),
    pid: 2,
};

/// `System.AppUserModel.ID` (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`, pid 5).
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

#[derive(Debug, Clone)]
pub struct AppsFolderEntry {
    /// Stable Launchpad ID (`"appx:<lowercase_aumid>"`).
    pub id: String,
    /// Display name shown in Launchpad.
    pub name: String,
    /// Windows AppUserModelID or `shell:AppsFolder` parsing name.
    pub aumid: String,
    /// Optional resolved Win32 executable target (for Win32 Start Menu apps).
    pub target_path: Option<PathBuf>,
}

/// Logical application categories ordered from daily core workflows to specialized tools.
/// Used by Launchpad's smart affinity sort so similar apps naturally sit together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum AppCategory {
    Browser = 0,
    Social = 1,
    AiAndOffice = 2,
    DevAndScience = 3,
    CreativeMedia = 4,
    Games = 5,
    NetworkAndRemote = 6,
    SystemAndHardware = 7,
    Other = 8,
}

impl AppCategory {
    #[cfg(test)]
    pub fn label(self) -> &'static str {
        match self {
            Self::Browser => "浏览器",
            Self::Social => "社交与通讯",
            Self::AiAndOffice => "AI 与效率办公",
            Self::DevAndScience => "开发与科研工程",
            Self::CreativeMedia => "创作与影音",
            Self::Games => "游戏与平台",
            Self::NetworkAndRemote => "网络下载与远控",
            Self::SystemAndHardware => "系统与硬件",
            Self::Other => "其他应用",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AffinityRank {
    pub category: AppCategory,
    /// Fine-grained grouping within the same category (e.g. Chrome profiles together, game launchers before games).
    pub sub_rank: u8,
}

#[derive(Debug, Default)]
pub struct ClassifySignals<'a> {
    pub name: &'a str,
    pub stem: &'a str,
    pub target_path: Option<&'a Path>,
    pub url_target: Option<&'a str>,
    pub aumid: Option<&'a str>,
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn matches_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wb = word.as_bytes();
    if wb.is_empty() || wb.len() > bytes.len() {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right = abs + wb.len();
        let right_ok = right == bytes.len() || !bytes[right].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

fn matches_any_word(haystack: &str, words: &[&str]) -> bool {
    words.iter().any(|w| matches_word(haystack, w))
}

/// Multi-signal application classifier (display name, file stem, target path, URL protocol, AUMID).
/// Groups similar apps together automatically — including newly installed apps never seen before.
pub fn classify_app(sig: &ClassifySignals<'_>) -> AffinityRank {
    let name_l = sig.name.to_lowercase();
    let stem_l = sig.stem.to_lowercase();
    let path_l = sig
        .target_path
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let exe_stem = sig
        .target_path
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let url_l = sig.url_target.unwrap_or_default().to_lowercase();
    let aumid_l = sig.aumid.unwrap_or_default().to_lowercase();

    let text = format!("{} {} {}", name_l, stem_l, exe_stem);
    let full = format!("{} {} {} {}", text, path_l, url_l, aumid_l);

    // 1. Browsers (sub_rank keeps Chrome profiles together, then Edge, Firefox, others)
    if contains_any(&text, &["chrome", "chromium", "谷歌浏览器", "centbrowser"]) {
        return AffinityRank {
            category: AppCategory::Browser,
            sub_rank: 0,
        };
    }
    if contains_any(&text, &["msedge", "microsoft edge", "edge"])
        && !contains_any(&text, &["knowledge", "pledge", "wedge", "ledger", "sledge"])
    {
        return AffinityRank {
            category: AppCategory::Browser,
            sub_rank: 1,
        };
    }
    if contains_any(&text, &["firefox", "火狐", "waterfox", "librewolf", "zen browser"]) {
        return AffinityRank {
            category: AppCategory::Browser,
            sub_rank: 2,
        };
    }
    if contains_any(
        &text,
        &[
            "浏览器",
            "browser",
            "brave",
            "opera",
            "vivaldi",
            "tor browser",
            "360se",
            "360chrome",
            "sogouexplorer",
        ],
    ) || (contains_any(&text, &["quark", "夸克"]) && !contains_any(&text, &["网盘", "cloud", "drive"]))
        || matches_word(&text, "arc")
    {
        return AffinityRank {
            category: AppCategory::Browser,
            sub_rank: 3,
        };
    }

    // 2. Social & Communication
    if matches_any_word(&text, &["qq", "tim"])
        || contains_any(
            &text,
            &[
                "微信",
                "wechat",
                "weixin",
                "企业微信",
                "wxwork",
                "腾讯qq",
                "qqnt",
            ],
        )
    {
        return AffinityRank {
            category: AppCategory::Social,
            sub_rank: 0,
        };
    }
    if contains_any(
        &text,
        &[
            "钉钉",
            "dingtalk",
            "飞书",
            "feishu",
            "lark",
            "discord",
            "telegram",
            "slack",
            "whatsapp",
            "skype",
            "teams",
            "zoom",
            "腾讯会议",
            "wemeet",
            "kook",
            "oopz",
            "yy语音",
            "outlook",
            "thunderbird",
            "foxmail",
            "邮件",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::Social,
            sub_rank: 1,
        };
    }

    // Early exceptions for well-known non-game Steam apps & network toolkits (e.g. Wallpaper Engine, Watt Toolkit)
    if contains_any(&text, &["wallpaper engine", "壁纸引擎"]) {
        return AffinityRank {
            category: AppCategory::AiAndOffice,
            sub_rank: 2,
        };
    }
    if contains_any(&text, &["watt toolkit", "steam++"]) {
        return AffinityRank {
            category: AppCategory::NetworkAndRemote,
            sub_rank: 0,
        };
    }

    // 3. Games & Game Platforms (check URL schemes & install directories early so unknown games classify accurately!)
    if contains_any(
        &text,
        &[
            "steam",
            "epic games",
            "5e对战",
            "5eplay",
            "完美世界竞技",
            "wegame",
            "battle.net",
            "战网",
            "riot client",
            "ubisoft connect",
            "ea app",
            "origin",
            "gog galaxy",
            "xbox",
            "米哈游启动器",
            "hoyopla",
            "playnite",
            "prismlauncher",
            "hmcl",
            "pcl2",
        ],
    ) || contains_any(&aumid_l, &["microsoft.gamingapp", "microsoft.xbox"])
    {
        return AffinityRank {
            category: AppCategory::Games,
            sub_rank: 0,
        };
    }
    if contains_any(
        &url_l,
        &[
            "steam://",
            "com.epicgames.launcher://",
            "epicgames://",
            "uplay://",
            "battlenet://",
            "riotclient://",
            "origin://",
            "roblox-player://",
            "minecraft://",
        ],
    ) || contains_any(
        &path_l,
        &[
            "\\steamapps\\",
            "\\epic games\\",
            "\\riot games\\",
            "\\wegameapps\\",
            "\\ubisoft game launcher\\",
            "\\battle.net\\",
            "\\games\\",
        ],
    ) || contains_any(
        &text,
        &[
            "counter-strike",
            "cs2",
            "csgo",
            "balatro",
            "stardew",
            "valorant",
            "无畏契约",
            "league of legends",
            "英雄联盟",
            "dota",
            "apex legends",
            "pubg",
            "overwatch",
            "genshin",
            "原神",
            "星穹铁道",
            "绝区零",
            "鸣潮",
            "minecraft",
            "我的世界",
            "elden ring",
            "cyberpunk",
            "black myth",
            "黑神话",
            "terraria",
            "hollow knight",
            "palworld",
            "solitaire",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::Games,
            sub_rank: 1,
        };
    }

    // 4. Creative, 3D, Video, Audio & Media
    if contains_any(
        &full,
        &[
            "blender",
            "chatcut",
            "obs studio",
            "obs64",
            "photoshop",
            "premiere",
            "after effects",
            "illustrator",
            "lightroom",
            "indesign",
            "adobe ",
            "\\adobe\\",
            "davinci",
            "剪映",
            "jianying",
            "capcut",
            "figma",
            "cinema 4d",
            "maya",
            "3ds max",
            "zbrush",
            "substance",
            "unity hub",
            "unreal",
            "aseprite",
            "krita",
            "gimp",
            "inkscape",
            "audacity",
            "voicestudio",
            "voice studio",
            "fl studio",
            "ableton",
            "cubase",
            "canva",
            "mspaint",
            "画图",
            "clipchamp",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::CreativeMedia,
            sub_rank: 0,
        };
    }
    if contains_any(
        &text,
        &[
            "melos",
            "spotify",
            "网易云音乐",
            "cloudmusic",
            "qq音乐",
            "qqmusic",
            "酷狗",
            "酷我",
            "apple music",
            "foobar",
            "aimp",
            "potplayer",
            "vlc",
            "mpv",
            "iina",
            "哔哩哔哩",
            "bilibili",
            "爱奇艺",
            "腾讯视频",
            "优酷",
            "芒果tv",
            "douyin",
            "抖音",
            "电影和电视",
            "媒体播放器",
            "照片",
        ],
    ) || contains_any(
        &aumid_l,
        &[
            "windows.photos",
            "zunemusic",
            "zunevideo",
            "soundrecorder",
            "windowscamera",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::CreativeMedia,
            sub_rank: 1,
        };
    }

    // 5. Development, Programming, Scientific & Engineering Tools
    if contains_any(
        &full,
        &[
            "visual studio",
            "vscode",
            "vs code",
            "\\code.exe",
            "cursor",
            "windsurf",
            "trae",
            "jetbrains",
            "intellij",
            "pycharm",
            "clion",
            "webstorm",
            "goland",
            "rustrover",
            "rider",
            "android studio",
            "xcode",
            "sublime",
            "notepad++",
            "neovim",
            "helix",
            "zed",
            "hbuilder",
            "dev-c++",
            "codeblocks",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::DevAndScience,
            sub_rank: 0,
        };
    }
    if contains_any(
        &full,
        &[
            "git bash",
            "git-bash",
            "git gui",
            "github desktop",
            "sourcetree",
            "fork",
            "windows terminal",
            "windowsterminal",
            "终端",
            "powershell",
            "cmd.exe",
            "命令提示符",
            "wsl",
            "ubuntu",
            "debian",
            "docker",
            "postman",
            "apifox",
            "insomnia",
            "navicat",
            "dbeaver",
            "datagrip",
            "xshell",
            "finalshell",
            "mobaxterm",
            "putty",
            "winscp",
            "filezilla",
            "wireshark",
            "fiddler",
            "charles",
            "python",
            "anaconda",
            "miniconda",
            "node.js",
            "vmware",
            "virtualbox",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::DevAndScience,
            sub_rank: 1,
        };
    }
    if contains_any(
        &full,
        &[
            "matlab",
            "emu8086",
            "keil",
            "uvision",
            "multisim",
            "proteus",
            "ltspice",
            "altium",
            "kicad",
            "立创eda",
            "jlc",
            "vivado",
            "quartus",
            "modelsim",
            "labview",
            "simulink",
            "mathematica",
            "wolfram",
            "maple",
            "spss",
            "originpro",
            "comsol",
            "ansys",
            "autocad",
            "solidworks",
            "catia",
            "creo",
            "stm32cube",
            "arduino",
            "latex",
            "texstudio",
            "zotero",
            "cajviewer",
            "知网",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::DevAndScience,
            sub_rank: 2,
        };
    }

    // 6. AI Assistants, Office, Notes & Desktop Productivity Utilities
    if contains_any(
        &text,
        &[
            "antigravity",
            "gemini",
            "chatgpt",
            "openai",
            "claude",
            "deepseek",
            "kimi",
            "豆包",
            "doubao",
            "元宝",
            "通义",
            "文心",
            "copilot",
            "perplexity",
            "mizar",
            "cherry studio",
            "chatbox",
            "lm studio",
            "ollama",
            "poe",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::AiAndOffice,
            sub_rank: 0,
        };
    }
    if contains_any(
        &full,
        &[
            "wps",
            "microsoft word",
            "winword",
            "excel",
            "powerpoint",
            "onenote",
            "access",
            "visio",
            "office",
            "libreoffice",
            "notion",
            "obsidian",
            "typora",
            "logseq",
            "语雀",
            "印象笔记",
            "evernote",
            "有道云笔记",
            "xmind",
            "mindmaster",
            "幕布",
            "acrobat",
            "foxit",
            "福昕",
            "sumatrapdf",
            "pdf",
            "calibre",
            "anki",
            "翻译",
            "deepl",
            "pot ",
            "bob",
            "欧路词典",
            "有道词典",
            "记事本",
            "notepad",
            "便笺",
            "sticky notes",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::AiAndOffice,
            sub_rank: 1,
        };
    }
    if contains_any(
        &text,
        &[
            "everything",
            "ecopaste",
            "ditto",
            "paste",
            "keyviz",
            "carnac",
            "screentogif",
            "snipaste",
            "pixpin",
            "sharex",
            "faststone",
            "bandicam",
            "截图工具",
            "screensketch",
            "powertoys",
            "utools",
            "listary",
            "wox",
            "flow launcher",
            "quicklook",
            "quicker",
            "autohotkey",
            "translucenttb",
            "wallpaper engine",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::AiAndOffice,
            sub_rank: 2,
        };
    }

    // 7. Network Proxy, Accelerators, Downloaders, Cloud Drives & Remote Control
    if contains_any(
        &text,
        &[
            "clash",
            "mihomo",
            "v2ray",
            "sing-box",
            "nekoray",
            "hiddify",
            "flclash",
            "shadowsocks",
            "wireguard",
            "tailscale",
            "zerotier",
            "openvpn",
            "vpn",
            "uu加速器",
            "uu网游",
            "雷神加速器",
            "迅游",
            "奇游",
            "加速器",
            "watt toolkit",
            "steam++",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::NetworkAndRemote,
            sub_rank: 0,
        };
    }
    if contains_any(
        &text,
        &[
            "motrix",
            "idm",
            "internet download",
            "neat download",
            "fdm",
            "aria2",
            "qbittorrent",
            "bitcomet",
            "utorrent",
            "迅雷",
            "thunder",
            "openlist",
            "alist",
            "百度网盘",
            "baidunetdisk",
            "阿里云盘",
            "夸克网盘",
            "115",
            "onedrive",
            "dropbox",
            "google drive",
            "localsend",
            "landrop",
            "syncthing",
            "rclone",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::NetworkAndRemote,
            sub_rank: 1,
        };
    }
    if contains_any(
        &text,
        &[
            "todesk",
            "向日葵",
            "sunlogin",
            "rustdesk",
            "anydesk",
            "teamviewer",
            "parsec",
            "moonlight",
            "sunshine",
            "远程桌面",
            "mstsc",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::NetworkAndRemote,
            sub_rank: 2,
        };
    }

    // 8. System, Hardware, GPU, Monitoring, Uninstaller, Archivers & Windows Built-ins
    if contains_any(
        &full,
        &[
            "nvidia",
            "geforce",
            "legion zone",
            "legion",
            "lenovo",
            "联想",
            "armoury crate",
            "omen",
            "predator",
            "msi center",
            "afterburner",
            "amd software",
            "radeon",
            "intel",
            "logi",
            "ghub",
            "razer",
            "synapse",
            "icue",
            "argus",
            "hwinfo",
            "hwmonitor",
            "cpu-z",
            "gpu-z",
            "aida64",
            "crystaldisk",
            "图吧工具箱",
            "图吧",
            "鲁大师",
            "trafficmonitor",
            "fancontrol",
            "throttlestop",
        ],
    ) {
        return AffinityRank {
            category: AppCategory::SystemAndHardware,
            sub_rank: 0,
        };
    }
    if matches_word(&text, "geek")
        || contains_any(
            &text,
            &[
                "iobit",
                "unlocker",
                "uninstaller",
                "hibits",
                "bcuninstaller",
                "ccleaner",
                "dism++",
                "wiztree",
                "spacesniffer",
                "treesize",
                "7-zip",
                "7z",
                "winrar",
                "bandizip",
                "nanazip",
                "peazip",
                "rufus",
                "ventoy",
                "diskgenius",
                "火绒",
                "huorong",
                "360安全",
                "defender",
                "安全中心",
                "卡巴斯基",
                "bitwarden",
                "keepass",
                "1password",
            ],
        )
    {
        return AffinityRank {
            category: AppCategory::SystemAndHardware,
            sub_rank: 1,
        };
    }
    if contains_any(
        &text,
        &[
            "此电脑",
            "我的电脑",
            "this pc",
            "设置",
            "settings",
            "控制面板",
            "control panel",
            "任务管理器",
            "task manager",
            "计算器",
            "calculator",
            "时钟",
            "clock",
            "天气",
            "weather",
            "日历",
            "calendar",
            "microsoft store",
            "应用商店",
            "注册表",
            "regedit",
            "事件查看器",
            "设备管理器",
            "磁盘管理",
            "服务",
            "资源监视器",
            "磁盘清理",
            "文件资源管理器",
            "explorer",
            "回收站",
        ],
    ) || aumid_l.starts_with("microsoft.windows")
        || aumid_l.starts_with("windows.")
        || aumid_l.starts_with("::{")
        || aumid_l.starts_with("deskpad.sys:")
        || path_l.contains("\\windows\\system32\\")
    {
        return AffinityRank {
            category: AppCategory::SystemAndHardware,
            sub_rank: 2,
        };
    }

    AffinityRank {
        category: AppCategory::Other,
        sub_rank: 0,
    }
}

/// Filters out obvious installer clutter (uninstallers, docs, release notes, web links) from `shell:AppsFolder`.
pub fn is_noise_app_name(name: &str, aumid: &str) -> bool {
    let n = name.trim().to_lowercase();
    let a = aumid.trim().to_lowercase();
    if n.is_empty() || a.is_empty() {
        return true;
    }
    // Exclude DeskPad itself
    if n.contains("deskpad") || n == "启动台" {
        return true;
    }
    // Exclude uninstallers, readme/docs, release notes, help manuals, web links
    const NOISE_KEYWORDS: &[&str] = &[
        "uninstall",
        "卸载",
        "readme",
        "read me",
        "release notes",
        "发行说明",
        "changelog",
        "更新日志",
        "license",
        "许可协议",
        "manual",
        "documentation",
        "帮助文档",
        "获取帮助",
        "使用说明",
        "example scripts",
        "示例脚本",
        "faq",
        "website",
        "官方网站",
        "visit ",
        "主页",
        "report a bug",
        "report an issue",
        "修复工具",
        "modify setup",
    ];
    if contains_any(&n, NOISE_KEYWORDS) {
        return true;
    }
    // Exclude raw `.url` web bookmarks or `.chm` / `.html` / `.txt` / `.pdf` help shortcuts in Start Menu
    if a.ends_with(".chm")
        || a.ends_with(".html")
        || a.ends_with(".htm")
        || a.ends_with(".txt")
        || a.ends_with(".pdf")
    {
        return true;
    }
    false
}

/// Normalizes an app display name for cross-source deduplication (Desktop vs `shell:AppsFolder`).
pub fn normalize_dedup_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '.' | '·'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Enumerates all installed Win32 + Microsoft Store (UWP/MSIX) apps via Windows' native
/// `FOLDERID_AppsFolder` (`shell:AppsFolder`).
///
/// Metadata-only (no icon decoding), taking ~15-40ms for ~100 apps so startup stays instant.
pub fn enumerate_apps_folder() -> Vec<AppsFolderEntry> {
    let mut results = Vec::new();
    let mut seen_aumids = HashSet::new();

    unsafe {
        let Ok(folder_item): windows::core::Result<IShellItem> =
            SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
        else {
            return results;
        };

        let Ok(enumerator): windows::core::Result<IEnumShellItems> =
            folder_item.BindToHandler(None, &BHID_EnumItems)
        else {
            return results;
        };

        let mut batch: [Option<IShellItem>; 32] = Default::default();
        loop {
            let mut fetched: u32 = 0;
            let hr = enumerator.Next(&mut batch, Some(&mut fetched));
            if fetched == 0 {
                break;
            }
            for item_opt in batch.iter_mut().take(fetched as usize) {
                let Some(item) = item_opt.take() else {
                    continue;
                };
                let Some(name) = get_shell_item_name(&item, SIGDN_NORMALDISPLAY) else {
                    continue;
                };
                let parsing_aumid = get_shell_item_name(&item, SIGDN_PARENTRELATIVEPARSING);
                let mut prop_aumid = None;
                let mut target_path = None;
                if let Ok(item2) = item.cast::<IShellItem2>() {
                    prop_aumid = get_shell_item_prop_string(&item2, &PKEY_APP_USER_MODEL_ID);
                    if let Some(tp) =
                        get_shell_item_prop_string(&item2, &PKEY_LINK_TARGET_PARSING_PATH)
                    {
                        let trimmed = tp.trim();
                        let b = trimmed.as_bytes();
                        let is_unc = b.len() >= 2
                            && matches!(b[0], b'\\' | b'/')
                            && matches!(b[1], b'\\' | b'/');
                        if !trimmed.is_empty() && !is_unc {
                            let p = PathBuf::from(trimmed);
                            if p.exists() {
                                target_path = Some(p);
                            }
                        }
                    }
                }

                let Some(aumid) = parsing_aumid.or(prop_aumid) else {
                    continue;
                };
                if is_noise_app_name(&name, &aumid) {
                    continue;
                }
                let key = aumid.to_lowercase();
                if !seen_aumids.insert(key.clone()) {
                    continue;
                }

                results.push(AppsFolderEntry {
                    id: format!("appx:{}", key),
                    name,
                    aumid,
                    target_path,
                });
            }
            if hr.is_err() {
                break;
            }
        }
    }

    // Append essential Windows virtual Shell / MMC entries that Microsoft omits from shell:AppsFolder
    // (e.g. "此电脑" lives only as a virtual Desktop CLSID, not as a .lnk file or AppsFolder item).
    let sys32 = std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"));
    let builtin_entries: [(&str, &str, Option<PathBuf>); 4] = [
        ("此电脑", "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", None),
        ("设备管理器", "deskpad.sys:devmgmt.msc", Some(sys32.join("devmgmt.msc"))),
        ("磁盘管理", "deskpad.sys:diskmgmt.msc", Some(sys32.join("diskmgmt.msc"))),
        ("服务", "deskpad.sys:services.msc", Some(sys32.join("services.msc"))),
    ];
    for (name, aumid, tp) in builtin_entries {
        if let Some(ref p) = tp {
            if !p.exists() {
                continue;
            }
        }
        let key = aumid.to_lowercase();
        if seen_aumids.insert(key.clone()) {
            results.push(AppsFolderEntry {
                id: format!("appx:{}", key),
                name: name.to_string(),
                aumid: aumid.to_string(),
                target_path: tp,
            });
        }
    }

    results
}

/// Runs `enumerate_apps_folder()` on a lightweight background STA thread and posts
/// `WM_DESKPAD_APPS_INDEXED` to `notify_hwnd` when ready, keeping Launchpad open latency at 0ms.
pub fn spawn_apps_folder_refresh(
    notify_hwnd: HWND,
    out_slot: Arc<Mutex<Option<Vec<AppsFolderEntry>>>>,
    in_flight: Arc<AtomicBool>,
) {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let hwnd_raw = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let _com = ComGuard::init_sta();
        let entries = enumerate_apps_folder();
        if let Ok(mut guard) = out_slot.lock() {
            *guard = Some(entries);
        }
        in_flight.store(false, Ordering::Release);
        unsafe {
            let h = HWND(hwnd_raw as *mut _);
            if !h.is_invalid() {
                let _ = PostMessageW(h, WM_DESKPAD_APPS_INDEXED, WPARAM(0), LPARAM(0));
            }
        }
    });
}

unsafe fn get_shell_item_name(
    item: &IShellItem,
    sigdn: windows::Win32::UI::Shell::SIGDN,
) -> Option<String> {
    let pwstr = item.GetDisplayName(sigdn).ok()?;
    let s = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const _));
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

unsafe fn get_shell_item_prop_string(item: &IShellItem2, key: &PROPERTYKEY) -> Option<String> {
    let pwstr = item.GetString(key).ok()?;
    let s = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const _));
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Launches an app from `shell:AppsFolder` (both UWP/MSIX Store apps and Win32 Start Menu apps)
/// as well as virtual Windows Shell CLSIDs (e.g. `此电脑` `::{20D04FE0-...}`).
pub fn launch_apps_folder_app(aumid: &str, target_path: Option<&Path>, as_admin: bool) {
    // 0. Virtual Shell namespace CLSIDs (e.g. "此电脑", "回收站") open cleanly via Explorer (unelevated)
    if aumid.starts_with("::{") {
        let explorer = crate::core::win32_util::windows_exe("explorer.exe");
        let explorer_str = explorer.to_string_lossy();
        let shell_arg = shortcuts::quote_windows_arg(&format!("shell:{}", aumid));
        shortcuts::shell_execute_smart(&explorer_str, Some(&shell_arg), None, false);
        return;
    }

    // 0b. Built-in System32 MMC snap-ins (e.g. devmgmt.msc, diskmgmt.msc, services.msc)
    if aumid.starts_with("deskpad.sys:") {
        if let Some(tp) = target_path {
            let file = tp.to_string_lossy();
            shortcuts::shell_execute_smart(&file, None, None, as_admin);
            return;
        }
    }

    // 1. Elevated Win32 launch when explicitly requested and target exe is known
    if as_admin {
        if let Some(tp) = target_path {
            if tp.exists() {
                let file = tp.to_string_lossy();
                shortcuts::shell_execute_smart(&file, None, None, true);
                return;
            }
        }
    }

    // 2. When DeskPad itself is elevated (High integrity), delegate via Explorer's unelevated
    // IShellDispatch2 so UWP/Store/Win32 apps NEVER inherit Admin privileges!
    if shortcuts::is_current_process_elevated() {
        let explorer = crate::core::win32_util::windows_exe("explorer.exe");
        let explorer_str = explorer.to_string_lossy();
        let shell_arg = shortcuts::quote_windows_arg(&format!("shell:AppsFolder\\{}", aumid));
        shortcuts::shell_execute_smart(&explorer_str, Some(&shell_arg), None, false);
        return;
    }

    // 3. Native zero-flash activation via IApplicationActivationManager off the UI thread so
    //    slow-starting UWP/Store apps or busy Shell RPC never freeze DeskPad's Dock message loop!
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let aumid_owned = aumid.to_string();
    std::thread::spawn(move || {
        let _com = ComGuard::init_sta();
        let aumid_w = to_wide(OsStr::new(&aumid_owned));
        let activated = unsafe {
            if let Ok(mgr) = CoCreateInstance::<_, IApplicationActivationManager>(
                &ApplicationActivationManager,
                None,
                CLSCTX_LOCAL_SERVER,
            ) {
                mgr.ActivateApplication(PCWSTR(aumid_w.as_ptr()), PCWSTR::null(), AO_NONE)
                    .is_ok()
            } else {
                false
            }
        };
        if !activated {
            // 4. Universal fallback via shell:AppsFolder\<AUMID>
            let explorer = crate::core::win32_util::windows_exe("explorer.exe");
            let explorer_str = explorer.to_string_lossy();
            let shell_arg =
                shortcuts::quote_windows_arg(&format!("shell:AppsFolder\\{}", aumid_owned));
            shortcuts::shell_execute_smart_blocking(&explorer_str, Some(&shell_arg), None, false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_user_apps_into_coherent_categories() {
        let cases: &[(&str, Option<&str>, Option<&str>, AppCategory)] = &[
            ("Google Chrome", None, None, AppCategory::Browser),
            ("Naichuan - Chrome", None, None, AppCategory::Browser),
            ("Microsoft Edge", None, None, AppCategory::Browser),
            ("Firefox", None, None, AppCategory::Browser),
            ("QQ", None, None, AppCategory::Social),
            ("微信", None, None, AppCategory::Social),
            ("Antigravity", None, None, AppCategory::AiAndOffice),
            ("Gemini", None, None, AppCategory::AiAndOffice),
            ("Mizar", None, None, AppCategory::AiAndOffice),
            ("Everything", None, None, AppCategory::AiAndOffice),
            ("EcoPaste", None, None, AppCategory::AiAndOffice),
            ("keyviz", None, None, AppCategory::AiAndOffice),
            ("ScreenToGif", None, None, AppCategory::AiAndOffice),
            ("Git Bash", None, None, AppCategory::DevAndScience),
            ("MATLAB R2024a", None, None, AppCategory::DevAndScience),
            ("emu8086", None, None, AppCategory::DevAndScience),
            ("Blender 5.3", None, None, AppCategory::CreativeMedia),
            ("ChatCut", None, None, AppCategory::CreativeMedia),
            ("OBS Studio", None, None, AppCategory::CreativeMedia),
            ("Melos", None, None, AppCategory::CreativeMedia),
            ("Steam", None, None, AppCategory::Games),
            ("Epic Games Launcher", None, None, AppCategory::Games),
            ("5E对战平台", None, None, AppCategory::Games),
            ("Counter-Strike 2", None, Some("steam://rungameid/730"), AppCategory::Games),
            ("Unknown Indie Game", None, Some("steam://rungameid/999999"), AppCategory::Games),
            ("Balatro", None, None, AppCategory::Games),
            ("Stardew Valley", None, None, AppCategory::Games),
            ("Clash Verge", None, None, AppCategory::NetworkAndRemote),
            ("UU加速器", None, None, AppCategory::NetworkAndRemote),
            ("Motrix", None, None, AppCategory::NetworkAndRemote),
            ("OpenList-Desktop", None, None, AppCategory::NetworkAndRemote),
            ("ToDesk", None, None, AppCategory::NetworkAndRemote),
            ("NVIDIA App", None, None, AppCategory::SystemAndHardware),
            ("Legion Zone", None, None, AppCategory::SystemAndHardware),
            ("Argus", None, None, AppCategory::SystemAndHardware),
            ("geek", None, None, AppCategory::SystemAndHardware),
            ("IObit Unlocker", None, None, AppCategory::SystemAndHardware),
            ("计算器", Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None, AppCategory::SystemAndHardware),
        ];

        for &(name, aumid, url, expected) in cases {
            let r = classify_app(&ClassifySignals {
                name,
                stem: name,
                target_path: None,
                url_target: url,
                aumid,
            });
            assert_eq!(
                r.category, expected,
                "App '{}' classified as {:?} ({}), expected {:?} ({})",
                name, r.category, r.category.label(), expected, expected.label()
            );
        }

        // Verify sub-ranking puts Chrome profiles together & game launchers before games
        let r_chrome = classify_app(&ClassifySignals { name: "Google Chrome", ..Default::default() });
        let r_edge = classify_app(&ClassifySignals { name: "Microsoft Edge", ..Default::default() });
        assert!(r_chrome < r_edge);

        let r_steam = classify_app(&ClassifySignals { name: "Steam", ..Default::default() });
        let r_cs2 = classify_app(&ClassifySignals { name: "Counter-Strike 2", ..Default::default() });
        assert!(r_steam < r_cs2);
    }

    #[test]
    fn enumerates_live_apps_folder_quickly_and_filters_noise() {
        let _com = ComGuard::init_sta();
        let t0 = std::time::Instant::now();
        let apps = enumerate_apps_folder();
        let elapsed = t0.elapsed();
        println!(
            "AppsFolder enumerated {} clean apps in {:.2}s (sample: {:?})",
            apps.len(),
            elapsed.as_secs_f32(),
            apps.iter().take(10).map(|a| &a.name).collect::<Vec<_>>()
        );
        assert!(!apps.is_empty(), "Expected live shell:AppsFolder to contain installed apps");
        assert!(
            apps.iter().all(|a| !is_noise_app_name(&a.name, &a.aumid)),
            "Noise apps must be filtered out"
        );
    }
}
