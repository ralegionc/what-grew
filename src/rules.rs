//! Built-in knowledge of where developer and ML tools keep caches, and how safe each is to clear.

use crate::{paths, size};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Safety {
    /// The tool rebuilds it automatically and cheaply.
    Safe,
    /// The tool re-downloads or rebuilds it the next time it is needed, which can be slow.
    Redownload,
    /// Not touched by whatgrew. Shown with the command that cleans it properly.
    Manual,
}

impl Safety {
    pub fn label(self) -> &'static str {
        match self {
            Safety::Safe => "safe",
            Safety::Redownload => "re-download",
            Safety::Manual => "manual",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One item per root: everything inside it (the root folder itself is kept).
    Contents,
    /// One item per subfolder (a model, a package, an IDE version), plus loose files.
    Subdirs,
    /// Entries inside the root not modified for this many days.
    OlderThan(u64),
    /// Sizes only; cleaning is left to the listed commands.
    Info,
    /// Sizes only, one total per root (for folders like the Recycle Bin).
    Total,
    /// One item per file directly in the root with one of these extensions, older than `days`.
    OldFiles { days: u64, exts: &'static [&'static str] },
    /// Files of at least `min_mb` anywhere below the root, unchanged for `days`. Your own
    /// files, so always information only.
    BigFiles { min_mb: u64, days: u64 },
    /// Repeat downloads directly in the root: `name (1).ext` next to `name.ext`, same size and
    /// same first and last 64 KB.
    Copies,
}

/// Rules whose subfolders are versions of the same thing (PyCharm2024.3, PyCharm2025.2),
/// so older ones can be flagged as superseded.
const VERSIONED: &[&str] = &["jetbrains", "playwright", "gradle", "android-images"];

pub struct Rule {
    pub id: &'static str,
    pub name: &'static str,
    pub group: &'static str,
    pub safety: Safety,
    pub about: &'static str,
    /// Environment variables that relocate the cache, with a subfolder to append.
    pub env: &'static [(&'static str, &'static str)],
    /// Default locations. `%VAR%`, a leading `~` and one `*` per path component are allowed.
    pub paths: &'static [&'static str],
    pub kind: Kind,
    pub commands: &'static [&'static str],
}

pub static RULES: &[Rule] = &[
    Rule {
        id: "pip",
        name: "pip download cache",
        group: "Python",
        safety: Safety::Safe,
        about: "Wheels and downloads pip keeps to speed up installs. Installed packages are not affected.",
        env: &[("PIP_CACHE_DIR", "")],
        paths: &["%LOCALAPPDATA%/pip/cache", "~/.cache/pip", "~/Library/Caches/pip"],
        kind: Kind::Contents,
        commands: &["pip cache purge"],
    },
    Rule {
        id: "uv",
        name: "uv cache",
        group: "Python",
        safety: Safety::Safe,
        about: "uv's package cache. Environments made by uv keep working; new installs download again.",
        env: &[("UV_CACHE_DIR", "")],
        paths: &["%LOCALAPPDATA%/uv/cache", "~/.cache/uv"],
        kind: Kind::Contents,
        commands: &["uv cache clean", "uv cache prune"],
    },
    Rule {
        id: "conda",
        name: "conda package cache",
        group: "Python",
        safety: Safety::Manual,
        about: "Conda environments can hard-link files from this folder, so only conda itself should clean it.",
        env: &[("CONDA_PKGS_DIRS", "")],
        paths: &[
            "~/miniconda3/pkgs",
            "~/anaconda3/pkgs",
            "~/miniforge3/pkgs",
            "~/mambaforge/pkgs",
            "~/.conda/pkgs",
            "%LOCALAPPDATA%/conda/conda/pkgs",
        ],
        kind: Kind::Info,
        commands: &["conda clean --all"],
    },
    Rule {
        id: "hf",
        name: "Hugging Face models",
        group: "AI models",
        safety: Safety::Redownload,
        about: "Models and datasets fetched by transformers, diffusers and huggingface_hub. Each folder is one repo; it downloads again on next use.",
        env: &[("HF_HUB_CACHE", ""), ("HUGGINGFACE_HUB_CACHE", ""), ("HF_HOME", "hub")],
        paths: &["~/.cache/huggingface/hub"],
        kind: Kind::Subdirs,
        commands: &["huggingface-cli delete-cache"],
    },
    Rule {
        id: "hf-datasets",
        name: "Hugging Face datasets (processed)",
        group: "AI models",
        safety: Safety::Redownload,
        about: "Arrow files written by the datasets library. Rebuilt from the hub on next load_dataset().",
        env: &[("HF_DATASETS_CACHE", ""), ("HF_HOME", "datasets")],
        paths: &["~/.cache/huggingface/datasets"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "torch",
        name: "PyTorch hub checkpoints",
        group: "AI models",
        safety: Safety::Redownload,
        about: "Pretrained weights fetched by torch.hub and torchvision. Downloaded again when a model is loaded.",
        env: &[("TORCH_HOME", "hub")],
        paths: &["~/.cache/torch/hub"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "ollama",
        name: "Ollama models",
        group: "AI models",
        safety: Safety::Manual,
        about: "Models share layer blobs, so remove them through Ollama to free the right files.",
        env: &[("OLLAMA_MODELS", "")],
        paths: &["~/.ollama/models"],
        kind: Kind::Info,
        commands: &["ollama list", "ollama rm <model>"],
    },
    Rule {
        id: "ollama-updates",
        name: "Ollama downloaded updates",
        group: "AI models",
        safety: Safety::Redownload,
        about: "Update installers Ollama downloaded in the background. Your models are not here; Ollama downloads the update again if it still needs it.",
        env: &[],
        paths: &["%LOCALAPPDATA%/Ollama/updates_v2", "%LOCALAPPDATA%/Ollama/updates"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "lmstudio",
        name: "LM Studio models",
        group: "AI models",
        safety: Safety::Redownload,
        about: "Downloaded GGUF and MLX models, one folder per publisher.",
        env: &[],
        paths: &["~/.lmstudio/models", "~/.cache/lm-studio/models"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "npm",
        name: "npm cache",
        group: "JavaScript",
        safety: Safety::Safe,
        about: "npm's content cache. Projects keep their node_modules; installs download again.",
        env: &[("npm_config_cache", "")],
        paths: &["%LOCALAPPDATA%/npm-cache", "~/.npm"],
        kind: Kind::Contents,
        commands: &["npm cache clean --force"],
    },
    Rule {
        id: "yarn",
        name: "Yarn cache",
        group: "JavaScript",
        safety: Safety::Safe,
        about: "Yarn classic and Berry global cache.",
        env: &[("YARN_CACHE_FOLDER", "")],
        paths: &["%LOCALAPPDATA%/Yarn/Cache", "~/.cache/yarn", "~/.yarn/berry/cache"],
        kind: Kind::Contents,
        commands: &["yarn cache clean"],
    },
    Rule {
        id: "pnpm",
        name: "pnpm store",
        group: "JavaScript",
        safety: Safety::Manual,
        about: "Projects hard-link into this store. Pruning through pnpm removes only unreferenced packages.",
        env: &[],
        paths: &["%LOCALAPPDATA%/pnpm/store", "~/.local/share/pnpm/store"],
        kind: Kind::Info,
        commands: &["pnpm store prune"],
    },
    Rule {
        id: "playwright",
        name: "Playwright browsers",
        group: "JavaScript",
        safety: Safety::Redownload,
        about: "Browser builds used by Playwright tests. Old versions pile up after upgrades.",
        env: &[("PLAYWRIGHT_BROWSERS_PATH", "")],
        paths: &["%LOCALAPPDATA%/ms-playwright", "~/.cache/ms-playwright"],
        kind: Kind::Subdirs,
        commands: &["npx playwright install"],
    },
    Rule {
        id: "cargo",
        name: "Cargo registry and git cache",
        group: "Rust",
        safety: Safety::Redownload,
        about: "Downloaded crate sources and git checkouts. Fetched again on the next build.",
        env: &[("CARGO_HOME", "registry"), ("CARGO_HOME", "git")],
        paths: &["~/.cargo/registry", "~/.cargo/git"],
        kind: Kind::Contents,
        commands: &["cargo install cargo-cache && cargo cache --autoclean"],
    },
    Rule {
        id: "rustup",
        name: "Rust toolchains",
        group: "Rust",
        safety: Safety::Manual,
        about: "Installed toolchains. Remove ones you no longer use with rustup.",
        env: &[("RUSTUP_HOME", "toolchains")],
        paths: &["~/.rustup/toolchains"],
        kind: Kind::Info,
        commands: &["rustup toolchain list", "rustup toolchain uninstall <name>"],
    },
    Rule {
        id: "go",
        name: "Go build cache",
        group: "Go",
        safety: Safety::Safe,
        about: "Compiled package cache. Go rebuilds it as needed.",
        env: &[("GOCACHE", "")],
        paths: &["%LOCALAPPDATA%/go-build", "~/.cache/go-build", "~/Library/Caches/go-build"],
        kind: Kind::Contents,
        commands: &["go clean -cache"],
    },
    Rule {
        id: "gomod",
        name: "Go module cache",
        group: "Go",
        safety: Safety::Manual,
        about: "Module sources are stored read-only; Go's own command removes them cleanly.",
        env: &[("GOMODCACHE", "")],
        paths: &["~/go/pkg/mod"],
        kind: Kind::Info,
        commands: &["go clean -modcache"],
    },
    Rule {
        id: "gradle",
        name: "Gradle caches and wrappers",
        group: "Java / Android",
        safety: Safety::Redownload,
        about: "Dependency caches and downloaded Gradle distributions. Old wrapper versions are usually dead weight.",
        env: &[("GRADLE_USER_HOME", "caches"), ("GRADLE_USER_HOME", "wrapper/dists")],
        paths: &["~/.gradle/caches", "~/.gradle/wrapper/dists"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "maven",
        name: "Maven local repository",
        group: "Java / Android",
        safety: Safety::Redownload,
        about: "Every artifact Maven has downloaded. Rebuilt from remote repositories on the next build.",
        env: &[],
        paths: &["~/.m2/repository"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "nuget",
        name: "NuGet packages",
        group: ".NET",
        safety: Safety::Redownload,
        about: "Global packages folder. Restored on the next dotnet restore.",
        env: &[("NUGET_PACKAGES", "")],
        paths: &["~/.nuget/packages"],
        kind: Kind::Subdirs,
        commands: &["dotnet nuget locals all --clear"],
    },
    Rule {
        id: "vscode",
        name: "VS Code caches",
        group: "Editors",
        safety: Safety::Safe,
        about: "Renderer caches and downloaded extension packages. Close VS Code first.",
        env: &[],
        paths: &[
            "%APPDATA%/Code/Cache",
            "%APPDATA%/Code/CachedData",
            "%APPDATA%/Code/CachedExtensionVSIXs",
            "%APPDATA%/Code/logs",
            "~/.config/Code/Cache",
            "~/.config/Code/CachedData",
        ],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "jetbrains",
        name: "JetBrains IDE caches",
        group: "Editors",
        safety: Safety::Redownload,
        about: "Index and log folders, one per IDE version. Folders for versions you no longer run are safe to drop; current ones rebuild their index.",
        env: &[],
        paths: &["%LOCALAPPDATA%/JetBrains", "~/.cache/JetBrains"],
        kind: Kind::Subdirs,
        commands: &[],
    },
    Rule {
        id: "temp",
        name: "Temp files older than 3 days",
        group: "Windows",
        safety: Safety::Safe,
        about: "Leftovers in your temp folder untouched for 3 days. Files still in use are skipped.",
        env: &[("TEMP", "")],
        paths: &["%LOCALAPPDATA%/Temp"],
        kind: Kind::OlderThan(3),
        commands: &[],
    },
    Rule {
        id: "crashdumps",
        name: "Crash dumps",
        group: "Windows",
        safety: Safety::Safe,
        about: "Memory dumps written when apps crash. Only useful if you are sending them to a developer.",
        env: &[],
        paths: &["%LOCALAPPDATA%/CrashDumps"],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "hf-xet",
        name: "Hugging Face download chunk cache",
        group: "AI models",
        safety: Safety::Safe,
        about: "Chunk cache used by newer huggingface_hub versions (Xet storage) to speed up downloads. Your downloaded models are kept separately.",
        env: &[("HF_XET_CACHE", ""), ("HF_HOME", "xet")],
        paths: &["~/.cache/huggingface/xet"],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "bun",
        name: "Bun install cache",
        group: "JavaScript",
        safety: Safety::Safe,
        about: "Packages Bun has downloaded. Installs fetch them again.",
        env: &[("BUN_INSTALL_CACHE_DIR", "")],
        paths: &["~/.bun/install/cache"],
        kind: Kind::Contents,
        commands: &["bun pm cache rm"],
    },
    Rule {
        id: "deno",
        name: "Deno cache",
        group: "JavaScript",
        safety: Safety::Safe,
        about: "Remote modules and compiled code cached by Deno.",
        env: &[("DENO_DIR", "")],
        paths: &["%LOCALAPPDATA%/deno", "~/.cache/deno"],
        kind: Kind::Contents,
        commands: &["deno clean"],
    },
    Rule {
        id: "sccache",
        name: "sccache compiler cache",
        group: "Rust",
        safety: Safety::Safe,
        about: "Cached compiler outputs. Builds fill it again, a little slower the first time.",
        env: &[("SCCACHE_DIR", "")],
        paths: &["%LOCALAPPDATA%/Mozilla/sccache/cache", "~/.cache/sccache"],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "composer",
        name: "Composer cache",
        group: "PHP",
        safety: Safety::Safe,
        about: "Packages downloaded by Composer.",
        env: &[("COMPOSER_CACHE_DIR", "")],
        paths: &["%LOCALAPPDATA%/Composer", "~/.cache/composer"],
        kind: Kind::Contents,
        commands: &["composer clear-cache"],
    },
    Rule {
        id: "android-images",
        name: "Android emulator system images",
        group: "Java / Android",
        safety: Safety::Redownload,
        about: "Emulator images, one folder per Android version. Each is several GB; reinstall from the SDK Manager if needed.",
        env: &[("ANDROID_SDK_ROOT", "system-images"), ("ANDROID_HOME", "system-images")],
        paths: &["%LOCALAPPDATA%/Android/Sdk/system-images", "~/Android/Sdk/system-images"],
        kind: Kind::Subdirs,
        commands: &["sdkmanager --uninstall \"system-images;android-<n>;...\""],
    },
    Rule {
        id: "browsers",
        name: "Web browser caches",
        group: "Everyday apps",
        safety: Safety::Safe,
        about: "Cached pages, images and scripts of Chrome, Edge, Brave and Firefox. Logins, history and bookmarks are not here. Close the browser first, or files in use are skipped.",
        env: &[],
        paths: &[
            "%LOCALAPPDATA%/Google/Chrome/User Data/*/Cache",
            "%LOCALAPPDATA%/Google/Chrome/User Data/*/Code Cache",
            "%LOCALAPPDATA%/Microsoft/Edge/User Data/*/Cache",
            "%LOCALAPPDATA%/Microsoft/Edge/User Data/*/Code Cache",
            "%LOCALAPPDATA%/BraveSoftware/Brave-Browser/User Data/*/Cache",
            "%LOCALAPPDATA%/BraveSoftware/Brave-Browser/User Data/*/Code Cache",
            "%LOCALAPPDATA%/Mozilla/Firefox/Profiles/*/cache2",
            "~/.cache/google-chrome/*/Cache",
            "~/.cache/mozilla/firefox/*/cache2",
        ],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "chat-apps",
        name: "Discord, Slack and Teams caches",
        group: "Everyday apps",
        safety: Safety::Safe,
        about: "Electron app caches of images, videos and scripts. Messages live on the server. Quit the app first.",
        env: &[],
        paths: &[
            "%APPDATA%/discord/Cache",
            "%APPDATA%/discord/Code Cache",
            "%APPDATA%/Slack/Cache",
            "%APPDATA%/Slack/Code Cache",
            "%APPDATA%/Slack/Service Worker/CacheStorage",
            "%APPDATA%/Microsoft/Teams/Cache",
            "%LOCALAPPDATA%/Packages/MSTeams_8wekyb3d8bbwe/LocalCache/Microsoft/MSTeams/EBWebView/Default/Cache",
        ],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "shaders",
        name: "GPU shader caches",
        group: "Everyday apps",
        safety: Safety::Redownload,
        about: "Compiled shaders from NVIDIA, AMD, Intel and DirectX. Games rebuild them, so the first launch afterwards may stutter.",
        env: &[],
        paths: &[
            "%LOCALAPPDATA%/NVIDIA/DXCache",
            "%LOCALAPPDATA%/NVIDIA/GLCache",
            "%LOCALAPPDATA%/D3DSCache",
            "%LOCALAPPDATA%/AMD/DxCache",
            "%LOCALAPPDATA%/AMD/DxcCache",
            "%LOCALAPPDATA%/AMD/VkCache",
            "%LOCALAPPDATA%/Intel/ShaderCache",
        ],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "error-reports",
        name: "Windows error reports",
        group: "Windows",
        safety: Safety::Safe,
        about: "Crash reports Windows collected for your apps, already sent or never to be sent.",
        env: &[],
        paths: &["%LOCALAPPDATA%/Microsoft/Windows/WER/ReportArchive", "%LOCALAPPDATA%/Microsoft/Windows/WER/ReportQueue"],
        kind: Kind::Contents,
        commands: &[],
    },
    Rule {
        id: "installers",
        name: "Old installers and disk images in Downloads",
        group: "Everyday apps",
        safety: Safety::Redownload,
        about: "Setup files (.exe, .msi, .iso) in Downloads older than 30 days. Usually already installed; keep any you cannot download again.",
        env: &[],
        paths: &["~/Downloads"],
        kind: Kind::OldFiles { days: 30, exts: &["exe", "msi", "msix", "msixbundle", "appx", "iso", "img", "dmg"] },
        commands: &[],
    },
    Rule {
        id: "copies",
        name: "Repeat downloads",
        group: "Everyday apps",
        safety: Safety::Safe,
        about: "Files downloaded twice, like setup (1).exe next to setup.exe with the same contents. The original stays.",
        env: &[],
        paths: &["~/Downloads"],
        kind: Kind::Copies,
        commands: &[],
    },
    Rule {
        id: "bigfiles",
        name: "Big files you may have forgotten",
        group: "Your files",
        safety: Safety::Manual,
        about: "Your own files over 1 GB that have not changed in a year: videos, disk images, archives. whatgrew never removes these; have a look and decide.",
        env: &[],
        paths: &["~/Downloads", "~/Videos", "~/Desktop", "~/Documents"],
        kind: Kind::BigFiles { min_mb: 1024, days: 365 },
        commands: &["Use Show folder to open it, then delete what you do not need"],
    },
    Rule {
        id: "recyclebin",
        name: "Recycle Bin",
        group: "Windows",
        safety: Safety::Manual,
        about: "Files you deleted are still taking space until the Recycle Bin is emptied, one bin per drive.",
        env: &[],
        paths: &["*:/$Recycle.Bin/*"],
        kind: Kind::Total,
        commands: &["Clear-RecycleBin -Force   (PowerShell, all drives)", "or right-click Recycle Bin > Empty Recycle Bin"],
    },
    Rule {
        id: "docker",
        name: "Docker Desktop disk",
        group: "Virtual disks",
        safety: Safety::Manual,
        about: "Docker's virtual disk only grows. Prune inside Docker, quit Docker Desktop from its tray menu (killing it can break the next start), then compact the disk.",
        env: &[],
        paths: &[
            "%LOCALAPPDATA%/Docker/wsl/disk/docker_data.vhdx",
            "%LOCALAPPDATA%/Docker/wsl/data/ext4.vhdx",
            "%LOCALAPPDATA%/Docker/wsl/main/ext4.vhdx",
        ],
        kind: Kind::Info,
        commands: &[
            "docker system prune        (add --volumes only if you mean it)",
            "wsl -d docker-desktop -u root fstrim -av",
            "Quit Docker Desktop from the tray, then: wsl --shutdown",
            "Elevated diskpart: select vdisk file=\"<vhdx>\"  attach vdisk readonly  compact vdisk  detach vdisk",
            "(Optimize-VHD also works, but needs Hyper-V, which Windows Home lacks)",
        ],
    },
    Rule {
        id: "wsl",
        name: "WSL distro disks",
        group: "Virtual disks",
        safety: Safety::Manual,
        about: "Each WSL distro lives in an ext4.vhdx that does not shrink by itself when you delete files inside it.",
        env: &[],
        paths: &["%LOCALAPPDATA%/Packages/*/LocalState/ext4.vhdx", "%LOCALAPPDATA%/wsl/*/ext4.vhdx"],
        kind: Kind::Info,
        commands: &[
            "wsl --manage <distro> --set-sparse true   (shrinks automatically from now on)",
            "or: wsl --shutdown, then the diskpart steps shown for Docker",
        ],
    },
    Rule {
        id: "hiberfil",
        name: "Hibernation file",
        group: "Windows",
        safety: Safety::Manual,
        about: "Reserved for hibernate and Fast Startup, sized to a share of your RAM.",
        env: &[],
        paths: &["%SystemDrive%/hiberfil.sys"],
        kind: Kind::Info,
        commands: &[
            "Elevated: powercfg /h /type reduced   (keeps Fast Startup, about half the size)",
            "Elevated: powercfg /h off             (removes it, disables hibernate)",
        ],
    },
    Rule {
        id: "winupdate",
        name: "Windows Update downloads",
        group: "Windows",
        safety: Safety::Manual,
        about: "Installer files Windows keeps after updates. Needs admin rights to clear.",
        env: &[],
        paths: &["%SystemRoot%/SoftwareDistribution/Download"],
        kind: Kind::Info,
        commands: &[
            "Settings > System > Storage > Temporary files > Windows Update Cleanup",
            "Elevated: Dism /Online /Cleanup-Image /StartComponentCleanup",
        ],
    },
];

/// Pseudo-rule for build folders inside old projects (see `projects.rs`).
pub static PROJECTS: Rule = Rule {
    id: "projects",
    name: "Build folders in old projects",
    group: "Projects",
    safety: Safety::Redownload,
    about: "node_modules, Python venvs, Rust target and similar folders in projects you have not touched for a while. Reinstall or rebuild when you return to the project.",
    env: &[],
    paths: &[],
    kind: Kind::Subdirs,
    commands: &["npm install / pip install -r requirements.txt / cargo build"],
};

#[derive(Clone, Debug, Serialize)]
pub struct Item {
    pub label: String,
    /// The folder the item came from. Every path must be strictly inside it.
    pub root: PathBuf,
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    pub files: u64,
    #[serde(skip)]
    pub newest: Option<SystemTime>,
    pub cleanable: bool,
    /// Why this item is worth a look, e.g. `superseded by PyCharm2025.2`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Picked by `whatgrew clean --suggested` and the `a` key: safe caches, superseded versions, old project folders.
    pub suggested: bool,
}

pub struct Found {
    pub rule: &'static Rule,
    pub roots: Vec<PathBuf>,
    pub items: Vec<Item>,
}

impl Found {
    pub fn bytes(&self) -> u64 {
        self.items.iter().map(|i| i.bytes).sum()
    }
}

pub fn find_rule(id: &str) -> Option<&'static Rule> {
    if id == PROJECTS.id {
        return Some(&PROJECTS);
    }
    RULES.iter().find(|r| r.id.eq_ignore_ascii_case(id))
}

/// `cache-dir` from pip's config file, if the user moved the cache there.
fn pip_config_dir() -> Vec<PathBuf> {
    let candidates = ["%APPDATA%/pip/pip.ini", "~/pip/pip.ini", "~/.config/pip/pip.conf", "~/.pip/pip.conf"];
    candidates
        .iter()
        .filter_map(|c| paths::expand(c))
        .filter_map(|p| fs::read_to_string(p).ok())
        .flat_map(|text| {
            text.lines()
                .filter_map(|l| {
                    let (k, v) = l.split_once('=')?;
                    (k.trim() == "cache-dir").then(|| PathBuf::from(v.trim()))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn exists(p: &Path) -> bool {
    p.exists() || paths::file_size(p).is_some()
}

pub fn resolve_roots(rule: &Rule) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vec![];
    for (var, sub) in rule.env {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let first = v.to_string_lossy().split(';').next().unwrap_or("").to_string();
            let mut p = PathBuf::from(first);
            if !sub.is_empty() {
                p.push(sub);
            }
            out.push(p);
        }
    }
    if rule.id == "pip" {
        out.extend(pip_config_dir());
    }
    for t in rule.paths {
        out.extend(paths::expand_glob(t));
    }
    let mut seen = HashSet::new();
    let mut roots: Vec<PathBuf> = out.into_iter().filter(|p| exists(p)).filter(|p| seen.insert(paths::key(p))).collect();
    // Drop a root nested inside another root of the same rule, to avoid double counting.
    let snapshot = roots.clone();
    roots.retain(|r| !snapshot.iter().any(|o| paths::is_within(r, o)));
    roots
}

fn children(dir: &Path) -> Vec<(PathBuf, bool)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            Some((e.path(), ft.is_dir() && !ft.is_symlink()))
        })
        .collect()
}

fn measure_all(ps: &[PathBuf]) -> size::Totals {
    ps.par_iter().map(|p| size::measure(p.as_path())).reduce(size::Totals::default, |mut a, b| {
        a.add(&b);
        a
    })
}

fn item(label: String, root: &Path, ps: Vec<PathBuf>, cleanable: bool) -> Item {
    let t = measure_all(&ps);
    Item {
        label,
        root: root.to_path_buf(),
        paths: ps,
        bytes: t.bytes,
        files: t.files,
        newest: t.newest,
        cleanable,
        note: None,
        suggested: false,
    }
}

/// Readable name for a cache subfolder: `models--Qwen--Qwen2.5-0.5B` becomes `Qwen/Qwen2.5-0.5B (model)`.
pub fn pretty(rule_id: &str, name: &str) -> String {
    if rule_id == "hf" {
        for (pre, kind) in [("models--", "model"), ("datasets--", "dataset"), ("spaces--", "space")] {
            if let Some(rest) = name.strip_prefix(pre) {
                return format!("{} ({kind})", rest.replace("--", "/"));
            }
        }
    }
    name.to_string()
}

/// Big, old files below `dir`, skipping hidden folders, program folders and code projects.
fn find_big(dir: &Path, min: u64, cutoff: SystemTime, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let name = e.file_name().to_string_lossy().to_lowercase();
        if ft.is_dir() {
            let skip = name.starts_with('.')
                || ["node_modules", "target", ".venv", "venv", "site-packages", "appdata", "my music", "my pictures", "my videos"].contains(&name.as_str());
            if !skip {
                find_big(&e.path(), min, cutoff, depth + 1, out);
            }
        } else if ft.is_file() {
            if let Ok(m) = e.metadata() {
                let old = m.modified().map(|t| t < cutoff).unwrap_or(false);
                if m.len() >= min && old {
                    out.push(e.path());
                }
            }
        }
    }
}

/// `setup (1).exe` -> `setup.exe`; `report(2).pdf` -> `report.pdf`.
fn original_name(name: &str) -> Option<String> {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let stem = stem.strip_suffix(')')?;
    let open = stem.rfind('(')?;
    let n = &stem[open + 1..];
    if n.is_empty() || n.len() > 3 || !n.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("{}{ext}", stem[..open].trim_end()))
}

fn same_contents(a: &Path, b: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else { return false };
    if ma.len() != mb.len() || ma.len() == 0 {
        return false;
    }
    let chunk = |p: &Path, from_end: bool| -> Option<Vec<u8>> {
        let mut f = fs::File::open(p).ok()?;
        let n = ma.len().min(65536);
        if from_end {
            f.seek(SeekFrom::End(-(n as i64))).ok()?;
        }
        let mut buf = vec![0; n as usize];
        f.read_exact(&mut buf).ok()?;
        Some(buf)
    };
    [false, true].iter().all(|&end| matches!((chunk(a, end), chunk(b, end)), (Some(x), Some(y)) if x == y))
}

/// Pairs of (copy, original) among the files of one folder.
fn repeat_downloads(kids: &[(PathBuf, bool)]) -> Vec<(PathBuf, PathBuf)> {
    kids.iter()
        .filter(|(_, d)| !d)
        .filter_map(|(p, _)| {
            let orig = p.with_file_name(original_name(&p.file_name()?.to_string_lossy())?);
            (orig.is_file() && same_contents(p, &orig)).then(|| (p.clone(), orig))
        })
        .collect()
}

pub fn discover(rule: &'static Rule) -> Option<Found> {
    let roots = resolve_roots(rule);
    if roots.is_empty() {
        return None;
    }
    let mut items: Vec<Item> = vec![];
    for root in &roots {
        if !root.is_dir() {
            // A single file (hiberfil.sys, a .vhdx): information only.
            let name = root.to_string_lossy().to_string();
            items.push(item(name, root.parent().unwrap_or(root), vec![root.clone()], false));
            continue;
        }
        let kids = children(root);
        match rule.kind {
            Kind::Contents => {
                let ps: Vec<PathBuf> = kids.into_iter().map(|(p, _)| p).collect();
                items.push(item(root.to_string_lossy().into(), root, ps, true));
            }
            Kind::Total => {
                items.push(item(root.to_string_lossy().into(), root.parent().unwrap_or(root), vec![root.clone()], false));
            }
            Kind::OldFiles { days, exts } => {
                let cutoff = SystemTime::now() - Duration::from_secs(days * 86400);
                for (p, is_dir) in kids {
                    let ext = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    let old = fs::metadata(&p).and_then(|m| m.modified()).map(|m| m < cutoff).unwrap_or(false);
                    if !is_dir && old && exts.contains(&ext.as_str()) {
                        let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                        items.push(item(name, root, vec![p], true));
                    }
                }
            }
            Kind::BigFiles { min_mb, days } => {
                let cutoff = SystemTime::now() - Duration::from_secs(days * 86400);
                let mut big = vec![];
                find_big(root, min_mb * 1024 * 1024, cutoff, 0, &mut big);
                for p in big {
                    let name = p.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let parent = p.parent().unwrap_or(root).to_path_buf();
                    items.push(item(name, &parent, vec![p], false));
                }
            }
            Kind::Copies => {
                for (copy, original) in repeat_downloads(&kids) {
                    let name = copy.file_name().unwrap_or_default().to_string_lossy().to_string();
                    let mut it = item(name, root, vec![copy], true);
                    it.note = Some(format!("same as {}", original.file_name().unwrap_or_default().to_string_lossy()));
                    items.push(it);
                }
            }
            Kind::Subdirs | Kind::Info => {
                let cleanable = rule.kind == Kind::Subdirs;
                let (dirs, files): (Vec<_>, Vec<_>) = kids.into_iter().partition(|(_, d)| *d);
                let mut found: Vec<Item> = dirs
                    .par_iter()
                    .map(|(p, _)| {
                        let n = p.file_name().unwrap_or_default().to_string_lossy();
                        item(pretty(rule.id, &n), root, vec![p.clone()], cleanable)
                    })
                    .collect();
                if !files.is_empty() {
                    let ps = files.into_iter().map(|(p, _)| p).collect();
                    found.push(item("(loose files)".into(), root, ps, cleanable));
                }
                if roots.len() > 1 {
                    let tag = root.to_string_lossy();
                    for it in found.iter_mut() {
                        it.label = format!("{}  [{}]", it.label, tag);
                    }
                }
                items.extend(found);
            }
            Kind::OlderThan(days) => {
                let cutoff = SystemTime::now() - Duration::from_secs(days * 86400);
                let measured: Vec<(PathBuf, size::Totals)> =
                    kids.par_iter().map(|(p, _)| (p.clone(), size::measure(p))).collect();
                let total = measured.len();
                let old: Vec<(PathBuf, size::Totals)> = measured
                    .into_iter()
                    .filter(|(p, t)| {
                        let own = fs::symlink_metadata(p).and_then(|m| m.modified()).ok();
                        size::max_time(t.newest, own).map(|n| n < cutoff).unwrap_or(false)
                    })
                    .collect();
                if old.is_empty() {
                    continue;
                }
                let mut t = size::Totals::default();
                for (_, x) in &old {
                    t.add(x);
                }
                items.push(Item {
                    label: format!("{} of {} entries in {}", old.len(), total, root.display()),
                    root: root.clone(),
                    paths: old.into_iter().map(|(p, _)| p).collect(),
                    bytes: t.bytes,
                    files: t.files,
                    newest: t.newest,
                    cleanable: true,
                    note: None,
                    suggested: false,
                });
            }
        }
    }
    items.retain(|i| i.bytes > 0);
    if VERSIONED.contains(&rule.id) {
        mark_superseded(&mut items);
    }
    for i in items.iter_mut() {
        i.suggested = i.cleanable && (rule.safety == Safety::Safe || i.note.is_some());
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
    Some(Found { rule, roots, items })
}

/// Split a folder name into a family and a version: PyCharm2024.3 gives (PyCharm#, [2024, 3]),
/// chromium-1228 gives (chromium-#, [1228]), gradle-9.1.0-bin gives (gradle-#-bin, [9, 1, 0]).
pub fn family_version(name: &str) -> (String, Vec<u64>) {
    let mut family = String::new();
    let mut version = vec![];
    let mut num = String::new();
    let mut in_run = false;
    for c in name.chars() {
        if c.is_ascii_digit() || (in_run && c == '.') {
            if !in_run {
                family.push('#');
                in_run = true;
            }
            if c == '.' {
                if !num.is_empty() {
                    version.push(num.parse().unwrap_or(0));
                    num.clear();
                }
            } else {
                num.push(c);
            }
        } else {
            if !num.is_empty() {
                version.push(num.parse().unwrap_or(0));
                num.clear();
            }
            in_run = false;
            family.push(c);
        }
    }
    if !num.is_empty() {
        version.push(num.parse().unwrap_or(0));
    }
    (family.to_lowercase(), version)
}

/// Within each root, flag every versioned folder that has a newer sibling of the same family.
/// (root key, family, version, folder name)
type Versioned = (String, String, Vec<u64>, String);

fn mark_superseded(items: &mut [Item]) {
    let keyed: Vec<Option<Versioned>> = items
        .iter()
        .map(|i| {
            if i.paths.len() != 1 {
                return None;
            }
            let name = i.paths[0].file_name()?.to_string_lossy().to_string();
            let (fam, ver) = family_version(&name);
            (!ver.is_empty()).then(|| (paths::key(&i.root), fam, ver, name))
        })
        .collect();
    for (idx, k) in keyed.iter().enumerate() {
        let Some((root, fam, ver, _)) = k else { continue };
        let newest = keyed
            .iter()
            .flatten()
            .filter(|(r, f, v, _)| r == root && f == fam && v > ver)
            .max_by(|a, b| a.2.cmp(&b.2));
        if let Some((_, _, _, newer)) = newest {
            items[idx].note = Some(format!("superseded by {newer}"));
        }
    }
}


/// Which rule a path belongs to (for annotating growth), if any.
pub fn rule_for(path: &Path, roots: &[(&'static Rule, PathBuf)]) -> Option<&'static Rule> {
    roots
        .iter()
        .filter(|(_, r)| paths::is_within_or_eq(path, r))
        .max_by_key(|(_, r)| r.as_os_str().len())
        .map(|(rule, _)| *rule)
}

pub fn all_roots() -> Vec<(&'static Rule, PathBuf)> {
    RULES.iter().flat_map(|r| resolve_roots(r).into_iter().map(move |p| (r, p))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_texts_have_no_em_dash() {
        let mut seen = HashSet::new();
        for r in RULES.iter().chain(std::iter::once(&PROJECTS)) {
            assert!(seen.insert(r.id), "duplicate rule id {}", r.id);
            assert!(!r.about.contains('\u{2014}') && !r.name.contains('\u{2014}'));
            if r.safety == Safety::Manual {
                assert!(matches!(r.kind, Kind::Info | Kind::Total | Kind::BigFiles { .. }), "{} is manual, so it must be info-only", r.id);
            }
        }
    }

    #[test]
    fn hf_names_are_readable() {
        assert_eq!(pretty("hf", "models--Qwen--Qwen2.5-0.5B"), "Qwen/Qwen2.5-0.5B (model)");
        assert_eq!(pretty("hf", "datasets--imdb"), "imdb (dataset)");
        assert_eq!(pretty("npm", "models--x"), "models--x");
    }

    #[test]
    fn versions_and_superseded() {
        assert_eq!(family_version("PyCharm2024.3"), ("pycharm#".into(), vec![2024, 3]));
        assert_eq!(family_version("gradle-9.1.0-bin"), ("gradle-#-bin".into(), vec![9, 1, 0]));
        assert_eq!(family_version("chromium_headless_shell-1228").0, "chromium_headless_shell-#");
        let root = PathBuf::from("/j");
        let mk = |n: &str| Item {
            label: n.into(),
            root: root.clone(),
            paths: vec![root.join(n)],
            bytes: 1,
            files: 1,
            newest: None,
            cleanable: true,
            note: None,
            suggested: false,
        };
        let mut v = vec![mk("PyCharm2024.3"), mk("PyCharm2025.2"), mk("PyCharm2023.1"), mk("PyCharmCE2022.1"), mk("Toolbox")];
        mark_superseded(&mut v);
        assert_eq!(v[0].note.as_deref(), Some("superseded by PyCharm2025.2"));
        assert_eq!(v[2].note.as_deref(), Some("superseded by PyCharm2025.2"));
        assert!(v[1].note.is_none() && v[3].note.is_none() && v[4].note.is_none());
        // Version 10 beats version 9 numerically, not as text.
        let mut w = vec![mk("chromium-9"), mk("chromium-10")];
        mark_superseded(&mut w);
        assert!(w[0].note.is_some() && w[1].note.is_none());
    }

    #[test]
    fn old_installers_only() {
        let d = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - Duration::from_secs(60 * 86400);
        for (n, t) in [("setup.exe", old), ("new.msi", SystemTime::now()), ("thesis.pdf", old), ("Win.ISO", old)] {
            let p = d.path().join(n);
            fs::write(&p, b"x").unwrap();
            fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        static R: Rule = Rule {
            id: "t",
            name: "t",
            group: "t",
            safety: Safety::Redownload,
            about: "",
            env: &[("WHATGREW_TEST_DL", "")],
            paths: &[],
            kind: Kind::OldFiles { days: 30, exts: &["exe", "iso"] },
            commands: &[],
        };
        std::env::set_var("WHATGREW_TEST_DL", d.path());
        let mut names: Vec<String> = discover(&R).unwrap().items.into_iter().map(|i| i.label).collect();
        names.sort();
        assert_eq!(names, vec!["Win.ISO", "setup.exe"]);
    }

    #[test]
    fn repeat_downloads_need_same_contents() {
        assert_eq!(original_name("setup (1).exe").as_deref(), Some("setup.exe"));
        assert_eq!(original_name("report(12).pdf").as_deref(), Some("report.pdf"));
        assert_eq!(original_name("notes (draft).txt"), None);
        assert_eq!(original_name("plain.txt"), None);
        let d = tempfile::tempdir().unwrap();
        for (n, body) in [("a.exe", "same"), ("a (1).exe", "same"), ("b.zip", "one"), ("b (1).zip", "two")] {
            fs::write(d.path().join(n), body).unwrap();
        }
        let kids = children(d.path());
        let pairs = repeat_downloads(&kids);
        assert_eq!(pairs.len(), 1, "only the identical copy counts");
        assert!(pairs[0].0.ends_with("a (1).exe"));
    }
}