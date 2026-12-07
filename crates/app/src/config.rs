//! 应用配置：TOML 文件 `config.toml`，位置见 [`Storage`]：平台配置目录、
//! 便携模式下的 exe 同目录，或 Scoop 的持久化目录。
//!
//! 字段都给默认值，缺失或类型不对的字段回退默认而不是整份失败——用户手改配置时
//! 一处笔误不应把全部设置清零。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub const APP_DIR_NAME: &str = "apkinfoplus";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Light,
    Dark,
    #[default]
    System,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(2)
    }
}

/// 渲染后端：自动（GPU 优先、不可用回退软件）/ 软件光栅 / 强制 GPU。改了要重启。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RendererMode {
    #[default]
    Auto,
    Software,
    Gpu,
}

impl RendererMode {
    pub const ALL: [RendererMode; 3] = [
        RendererMode::Auto,
        RendererMode::Software,
        RendererMode::Gpu,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolSource {
    /// 先看下载目录，再看 PATH，最后自定义。
    #[default]
    Builtin,
    /// 先看 PATH。
    System,
    /// 先用自定义路径。
    Custom,
}

impl ToolSource {
    pub const ALL: [ToolSource; 3] = [ToolSource::Builtin, ToolSource::System, ToolSource::Custom];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `auto` 跟随系统，否则是 BCP-47（`zh-CN` / `en`）。
    pub language: String,
    pub theme_mode: ThemeMode,
    pub renderer: RendererMode,
    /// `0xRRGGBB`；`None` 用 windui 默认强调色。
    pub accent_color: Option<u32>,
    /// 字段标题列宽（逻辑像素）。
    pub title_width: i32,
    pub enable_signature: bool,
    pub enable_hash: bool,
    pub enable_debug: bool,
    pub adb_source: ToolSource,
    pub adb_path: String,
    /// 空表示 `<data_dir>/bin`。
    pub download_dir: String,
    pub window_width: i32,
    pub window_height: i32,
    /// 左侧文件列表占窗口宽度的比例（分隔条可拖）。
    pub sidebar_ratio: f32,
    /// 资源页：资源列表占列表 + 预览总宽的比例（分隔条可拖）。
    pub res_split_ratio: f32,
    /// 资源页：名字 / 配置 / 大小三列的宽度权重（表头可拖）；空表示默认。
    pub res_col_weights: Vec<f32>,
    /// 上次打开的目录，文件对话框从这里开始。
    pub last_dir: String,
    /// 最近打开的文件（最新在前，最多 15 条）。
    pub recent_files: Vec<String>,
    /// 安装对话框的高级选项，记住上次勾选。
    pub install_allow_test: bool,
    pub install_allow_downgrade: bool,
    pub install_replace: bool,
    pub install_grant: bool,
}

/// 资源页列表默认占 64%：小窗口下预览面板也够看，列表不至于挤成一条。
pub const RES_SPLIT_DEFAULT: f32 = 0.64;
/// 资源页分栏比例的上下限（两栏都不能拖没）。
pub const RES_SPLIT_RANGE: (f32, f32) = (0.35, 0.8);

impl Default for Config {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            theme_mode: ThemeMode::System,
            renderer: RendererMode::Auto,
            accent_color: None,
            title_width: 110,
            enable_signature: true,
            enable_hash: true,
            enable_debug: false,
            adb_source: ToolSource::Builtin,
            adb_path: String::new(),
            download_dir: String::new(),
            window_width: 1180,
            window_height: 760,
            sidebar_ratio: 0.22,
            res_split_ratio: RES_SPLIT_DEFAULT,
            res_col_weights: Vec::new(),
            last_dir: String::new(),
            recent_files: Vec::new(),
            install_allow_test: false,
            install_allow_downgrade: false,
            install_replace: true,
            install_grant: false,
        }
    }
}

/// 便携模式的标记文件名：放在 exe 同目录即启用。
pub const PORTABLE_MARKER: &str = "portable";

/// 配置与数据的存放位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    /// 平台标准目录（`~/.config/apkinfoplus`、`%APPDATA%\apkinfoplus` 等）。
    Standard,
    /// 便携：exe 同目录有 `portable` 标记文件或 `config.toml`，配置与数据都放 exe 旁边。
    Portable(PathBuf),
    /// Scoop 安装：放 `<scoop>/persist/<app>`，升级（换版本目录）后仍保留。
    Scoop(PathBuf),
}

impl Storage {
    /// 按 exe 路径判定。Scoop 优先：Scoop 的版本目录升级时会被替换，
    /// 即使里面有 `portable` 标记也不能把配置写进去。
    pub fn detect(exe: &Path) -> Storage {
        let Some(exe_dir) = exe.parent() else {
            return Storage::Standard;
        };
        // Scoop 只有 Windows 版；别的平台不按目录名猜，免得误判。
        if cfg!(any(windows, test)) {
            if let Some(persist) = scoop_persist_dir(exe_dir) {
                return Storage::Scoop(persist);
            }
        }
        if exe_dir.join(PORTABLE_MARKER).exists() || exe_dir.join("config.toml").is_file() {
            return Storage::Portable(exe_dir.to_path_buf());
        }
        Storage::Standard
    }

    /// 当前进程的存放位置（首次调用时判定，之后不变）。
    pub fn current() -> &'static Storage {
        static CURRENT: OnceLock<Storage> = OnceLock::new();
        CURRENT.get_or_init(|| match std::env::current_exe() {
            Ok(exe) => Storage::detect(&exe),
            Err(_) => Storage::Standard,
        })
    }

    fn root(&self) -> Option<&Path> {
        match self {
            Storage::Standard => None,
            Storage::Portable(p) | Storage::Scoop(p) => Some(p),
        }
    }

    fn config_dir(&self) -> PathBuf {
        match self.root() {
            Some(root) => root.to_path_buf(),
            None => standard_config_dir(),
        }
    }

    fn data_dir(&self) -> PathBuf {
        match self.root() {
            Some(root) => root.join("data"),
            None => standard_data_dir(),
        }
    }
}

/// exe 位于 `<scoop>/apps/<app>/<版本或 current>/` 且 `<scoop>/shims` 存在时，
/// 返回 `<scoop>/persist/<app>`。
fn scoop_persist_dir(exe_dir: &Path) -> Option<PathBuf> {
    let app_dir = exe_dir.parent()?;
    let app_name = app_dir.file_name()?;
    let apps = app_dir.parent()?;
    if !apps.file_name()?.eq_ignore_ascii_case("apps") {
        return None;
    }
    let root = apps.parent()?;
    if !root.join("shims").is_dir() {
        return None;
    }
    Some(root.join("persist").join(app_name))
}

fn standard_config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

fn standard_data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(APP_DIR_NAME)
}

/// 配置目录。
pub fn config_dir() -> PathBuf {
    Storage::current().config_dir()
}

/// 数据目录：日志、下载的 platform-tools、规则包。
pub fn data_dir() -> PathBuf {
    Storage::current().data_dir()
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn log_path() -> PathBuf {
    data_dir().join("debug.log")
}

impl Config {
    pub fn load() -> Config {
        let path = config_path();
        if matches!(Storage::current(), Storage::Scoop(_)) {
            migrate_standard_config(&path);
        }
        match fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("配置文件解析失败，使用默认值: {} ({})", e, path.display());
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        }
    }

    pub fn save(&self) {
        let path = config_path();
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        match toml::to_string_pretty(self) {
            Ok(text) => {
                if let Err(e) = fs::write(&path, text) {
                    log::warn!("写配置失败: {} ({})", e, path.display());
                }
            }
            Err(e) => log::warn!("序列化配置失败: {}", e),
        }
    }

    /// 实际的下载目录。
    pub fn resolved_download_dir(&self) -> PathBuf {
        if self.download_dir.trim().is_empty() {
            data_dir().join("bin")
        } else {
            let p = PathBuf::from(&self.download_dir);
            if p.is_absolute() {
                p
            } else {
                data_dir().join(p)
            }
        }
    }
}

/// 改用 Scoop 持久化目录后的第一次启动：把标准目录里的旧配置复制过来，
/// 免得已有设置丢失。目标已存在则什么都不做。
fn migrate_standard_config(target: &Path) {
    migrate_config(&standard_config_dir().join("config.toml"), target);
}

fn migrate_config(source: &Path, target: &Path) {
    if target.exists() || !source.is_file() {
        return;
    }
    if let Some(dir) = target.parent() {
        let _ = fs::create_dir_all(dir);
    }
    match fs::copy(source, target) {
        Ok(_) => log::info!("已迁移配置 {} -> {}", source.display(), target.display()),
        Err(e) => log::warn!("迁移配置失败: {} ({})", e, source.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let c = Config {
            language: "en".into(),
            theme_mode: ThemeMode::Dark,
            accent_color: Some(0x2E9E5B),
            ..Config::default()
        };
        let text = toml::to_string(&c).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(back, c);
    }

    #[test]
    fn missing_fields_fall_back() {
        let back: Config = toml::from_str("language = \"zh-CN\"\n").unwrap();
        assert_eq!(back.language, "zh-CN");
        assert_eq!(back.title_width, Config::default().title_width);
        assert!(back.enable_hash);
    }

    /// 测试用临时目录，结束时删除。
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "apkinfoplus-storage-{}-{}",
                tag,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn plain_install_uses_standard_dirs() {
        let t = TempDir::new("plain");
        assert_eq!(
            Storage::detect(&t.0.join("apkinfoplus.exe")),
            Storage::Standard
        );
    }

    #[test]
    fn portable_marker_enables_portable() {
        let t = TempDir::new("marker");
        fs::write(t.0.join(PORTABLE_MARKER), "").unwrap();
        let s = Storage::detect(&t.0.join("apkinfoplus.exe"));
        assert_eq!(s, Storage::Portable(t.0.clone()));
        assert_eq!(s.config_dir(), t.0);
        assert_eq!(s.data_dir(), t.0.join("data"));
    }

    #[test]
    fn config_next_to_exe_enables_portable() {
        let t = TempDir::new("cfgfile");
        fs::write(t.0.join("config.toml"), "").unwrap();
        assert_eq!(
            Storage::detect(&t.0.join("apkinfoplus.exe")),
            Storage::Portable(t.0.clone())
        );
    }

    #[test]
    fn scoop_install_uses_persist_dir() {
        let t = TempDir::new("scoop");
        let ver = t.0.join("apps").join("apkinfoplus").join("current");
        fs::create_dir_all(&ver).unwrap();
        fs::create_dir_all(t.0.join("shims")).unwrap();
        // 版本目录里的 portable 标记不生效：升级时会被清掉。
        fs::write(ver.join(PORTABLE_MARKER), "").unwrap();
        let s = Storage::detect(&ver.join("apkinfoplus.exe"));
        let persist = t.0.join("persist").join("apkinfoplus");
        assert_eq!(s, Storage::Scoop(persist.clone()));
        assert_eq!(s.config_dir(), persist);
        assert_eq!(s.data_dir(), persist.join("data"));
    }

    #[test]
    fn apps_dir_without_shims_is_not_scoop() {
        let t = TempDir::new("noshims");
        let ver = t.0.join("apps").join("apkinfoplus").join("0.5.0");
        fs::create_dir_all(&ver).unwrap();
        assert_eq!(
            Storage::detect(&ver.join("apkinfoplus.exe")),
            Storage::Standard
        );
    }

    #[test]
    fn migrate_copies_only_when_target_missing() {
        let t = TempDir::new("migrate");
        let src = t.0.join("old.toml");
        let dst = t.0.join("persist").join("config.toml");
        fs::write(&src, "language = \"en\"\n").unwrap();
        migrate_config(&src, &dst);
        assert_eq!(fs::read_to_string(&dst).unwrap(), "language = \"en\"\n");

        fs::write(&src, "language = \"ja\"\n").unwrap();
        migrate_config(&src, &dst);
        assert_eq!(fs::read_to_string(&dst).unwrap(), "language = \"en\"\n");
    }
}
