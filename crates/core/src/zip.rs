//! ZIP 读取封装：APK 本身就是 ZIP，归档包（XAPK 等）也是。
//! 提供按名查找（含大小写不敏感回退）、读取到内存、流式解压到文件。

use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::{Component, Path};

#[derive(Debug, thiserror::Error)]
pub enum ZipError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("entry not found: {0}")]
    NotFound(String),
    #[error("unsafe path rejected: {0}")]
    UnsafePath(String),
    #[error("entry too large (> {limit} bytes): {name}")]
    TooLarge { name: String, limit: u64 },
}

/// 读进内存的单个条目上限。APK 内最大的条目是 resources.arsc / classes.dex，
/// 几十 MB 量级；归档包里的 base.apk 另走 `read_limited`。
pub const MAX_READ_BYTES: u64 = 512 * 1024 * 1024;

/// 可装箱的读取源；`Send` 让上层可以把读取器放进 `Mutex` 跨线程共享。
pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// 读入内存时预分配容量的上限：条目头里的 size 来自用户文件，不可盲信。
const MAX_PREALLOC: u64 = 64 * 1024 * 1024;

pub struct Archive<R: Read + Seek> {
    inner: zip::ZipArchive<R>,
    /// 小写条目名 → 原名，首次大小写不敏感查找时建一次；否则每次未命中都要扫全部条目。
    lower_names: std::cell::OnceCell<std::collections::HashMap<String, String>>,
}

impl Archive<BufReader<File>> {
    /// 打开磁盘上的 ZIP 文件。
    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, ZipError> {
        let file = File::open(path)?;
        Self::new(BufReader::new(file))
    }
}

impl Archive<Cursor<Vec<u8>>> {
    /// 从内存字节打开（归档包内嵌的 base.apk 等）。
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, ZipError> {
        Self::new(Cursor::new(data))
    }
}

impl<R: Read + Seek> Archive<R> {
    pub fn new(reader: R) -> Result<Self, ZipError> {
        Ok(Self {
            inner: open_archive(reader)?,
            lower_names: std::cell::OnceCell::new(),
        })
    }

    pub fn inner_mut(&mut self) -> &mut zip::ZipArchive<R> {
        &mut self.inner
    }

    /// 全部文件条目名（不含目录条目），保持中央目录顺序。
    pub fn file_names(&self) -> Vec<String> {
        self.inner
            .file_names()
            .filter_map(|n| n.ok())
            .filter(|n| !n.ends_with('/') && !n.ends_with('\\'))
            .map(|n| n.into_owned())
            .collect()
    }

    /// 全部文件条目的（名字, 解压后大小），只读中央目录、不解压。
    pub fn file_sizes(&mut self) -> Vec<(String, u64)> {
        (0..self.inner.len())
            .filter_map(|i| {
                let f = self.inner.by_index_raw(i).ok()?;
                if f.is_dir() {
                    return None;
                }
                Some((f.name().ok()?.into_owned(), f.size()))
            })
            .collect()
    }

    /// 解析出实际存在的条目名：精确 → 去前导 `/` → 大小写不敏感。
    /// 混淆或手工打包的 APK 偶尔出现大小写不一致或带前导斜杠的条目名。
    fn resolve_name(&self, name: &str) -> Option<String> {
        if self.inner.index_for_name(name).is_some() {
            return Some(name.to_string());
        }
        let trimmed = name.trim_start_matches('/');
        if trimmed != name && self.inner.index_for_name(trimmed).is_some() {
            return Some(trimmed.to_string());
        }
        let lower = trimmed.to_lowercase();
        let map = self.lower_names.get_or_init(|| {
            let mut m = std::collections::HashMap::new();
            for n in self.file_names() {
                m.entry(n.trim_start_matches('/').to_lowercase())
                    .or_insert(n);
            }
            m
        });
        map.get(&lower).cloned()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.resolve_name(name).is_some()
    }

    /// 条目解压后的大小。
    pub fn entry_size(&mut self, name: &str) -> Option<u64> {
        let real = self.resolve_name(name)?;
        self.inner.by_name(&real).ok().map(|f| f.size())
    }

    /// 读取条目全部内容到内存（上限 [`MAX_READ_BYTES`]，防 zip bomb）。
    pub fn read(&mut self, name: &str) -> Result<Vec<u8>, ZipError> {
        self.read_limited(name, MAX_READ_BYTES)
    }

    /// 同 [`read`](Self::read)，但由调用方给上限。解压后超过上限返回 `TooLarge`，
    /// 而不是按条目头声明的大小盲信——声明值也可以造假。
    pub fn read_limited(&mut self, name: &str, limit: u64) -> Result<Vec<u8>, ZipError> {
        let real = self
            .resolve_name(name)
            .ok_or_else(|| ZipError::NotFound(name.to_string()))?;
        let mut file = self.inner.by_name(&real)?;
        if file.size() > limit {
            return Err(ZipError::TooLarge {
                name: name.to_string(),
                limit,
            });
        }
        let mut buf = Vec::with_capacity(file.size().min(MAX_PREALLOC) as usize);
        file.by_ref().take(limit + 1).read_to_end(&mut buf)?;
        if buf.len() as u64 > limit {
            return Err(ZipError::TooLarge {
                name: name.to_string(),
                limit,
            });
        }
        Ok(buf)
    }

    /// 只解压条目开头的至多 `n` 个字节（认文件格式用，不把整个大文件读进内存）。
    pub fn read_head(&mut self, name: &str, n: usize) -> Result<Vec<u8>, ZipError> {
        let real = self
            .resolve_name(name)
            .ok_or_else(|| ZipError::NotFound(name.to_string()))?;
        let file = self.inner.by_name(&real)?;
        let mut buf = Vec::with_capacity(n);
        file.take(n as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// 流式解压条目到 `dest`（自动创建父目录）。
    /// 条目名或目标路径含 `..` 时拒绝，防止 zip-slip 写出预期目录之外。
    pub fn extract_to(&mut self, name: &str, dest: impl AsRef<Path>) -> Result<(), ZipError> {
        let dest = dest.as_ref();
        if has_parent_component(Path::new(name)) || has_parent_component(dest) {
            return Err(ZipError::UnsafePath(format!(
                "{name} -> {}",
                dest.display()
            )));
        }
        let real = self
            .resolve_name(name)
            .ok_or_else(|| ZipError::NotFound(name.to_string()))?;
        let mut file = self.inner.by_name(&real)?;
        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut out = std::io::BufWriter::new(File::create(dest)?);
        std::io::copy(&mut file, &mut out)?;
        std::io::Write::flush(&mut out)?;
        Ok(())
    }
}

/// 打开 zip，替代 `zip::ZipArchive::new`。
///
/// zip 9 默认 `ArchiveOffset::Detect`：为了支持前面拼了数据的 zip，会在文件里大范围扫描
/// 中央目录签名，200MB 的 APK 要几十万次 read/seek、一秒多。APK 与常见归档的起点都是 0，
/// 这里先看 EOCD 记的中央目录偏移处是不是中央目录头：是就按 `Known(0)` 直接读，
/// 不是（带注释、zip64、前置数据等）再交给 `Detect`，行为与原来一致。
pub fn open_archive<R: Read + Seek>(mut reader: R) -> zip::result::ZipResult<zip::ZipArchive<R>> {
    use zip::read::{ArchiveOffset, Config};
    let archive_offset = if starts_at_zero(&mut reader).unwrap_or(false) {
        ArchiveOffset::Known(0)
    } else {
        ArchiveOffset::Detect
    };
    reader.seek(std::io::SeekFrom::Start(0))?;
    zip::ZipArchive::with_config(Config { archive_offset }, reader)
}

/// 无注释的 EOCD（文件末尾 22 字节）指向的偏移处恰好是中央目录头签名。
fn starts_at_zero<R: Read + Seek>(r: &mut R) -> std::io::Result<bool> {
    use std::io::SeekFrom;
    const EOCD: u32 = 0x0605_4b50;
    const CDFH: u32 = 0x0201_4b50;
    if r.seek(SeekFrom::End(0))? < 22 {
        return Ok(false);
    }
    r.seek(SeekFrom::End(-22))?;
    let mut eocd = [0u8; 22];
    r.read_exact(&mut eocd)?;
    let le = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if le(&eocd[0..4]) != EOCD {
        return Ok(false);
    }
    let cd_offset = le(&eocd[16..20]);
    if cd_offset == u32::MAX {
        return Ok(false); // zip64
    }
    r.seek(SeekFrom::Start(cd_offset as u64))?;
    let mut sig = [0u8; 4];
    r.read_exact(&mut sig)?;
    Ok(le(&sig) == CDFH)
}

fn has_parent_component(p: &Path) -> bool {
    // 条目名可能用反斜杠分隔（Windows 打包工具），统一按两种分隔符检查
    p.components().any(|c| matches!(c, Component::ParentDir))
        || p.to_string_lossy()
            .split(['/', '\\'])
            .any(|seg| seg == "..")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn make_zip() -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.add_directory("res/", opts).unwrap();
            w.start_file("res/a.txt", opts).unwrap();
            w.write_all(b"hello").unwrap();
            w.start_file("AndroidManifest.xml", opts).unwrap();
            w.write_all(b"mf").unwrap();
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn lists_files_and_reads_with_fallbacks() {
        let mut a = Archive::from_bytes(make_zip()).unwrap();
        assert_eq!(a.file_names(), vec!["res/a.txt", "AndroidManifest.xml"]);
        assert_eq!(a.read("res/a.txt").unwrap(), b"hello");
        assert_eq!(a.read("/res/a.txt").unwrap(), b"hello");
        assert_eq!(a.read("androidmanifest.XML").unwrap(), b"mf");
        assert!(a.contains("RES/A.TXT"));
        assert_eq!(a.entry_size("res/a.txt"), Some(5));
        assert_eq!(
            a.file_sizes(),
            vec![
                ("res/a.txt".to_string(), 5),
                ("AndroidManifest.xml".to_string(), 2)
            ]
        );
        assert!(matches!(a.read("nope"), Err(ZipError::NotFound(_))));
    }

    #[test]
    fn open_archive_handles_prefix_and_comment() {
        let plain = make_zip();
        let mut c = Cursor::new(plain.clone());
        assert!(starts_at_zero(&mut c).unwrap());
        // 前面拼了数据（自解压包那种）：EOCD 记的偏移不再指向中央目录，回退到 Detect 仍能打开
        let mut prefixed = b"junk-prefix".to_vec();
        prefixed.extend_from_slice(&plain);
        let mut c = Cursor::new(prefixed.clone());
        assert!(!starts_at_zero(&mut c).unwrap());
        let mut a = Archive::from_bytes(prefixed).unwrap();
        assert_eq!(a.read("res/a.txt").unwrap(), b"hello");
        // 带注释：末尾 22 字节不是 EOCD，同样走 Detect
        let mut buf = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            w.set_comment("note").unwrap();
            w.start_file("x", zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"1").unwrap();
            w.finish().unwrap();
        }
        let bytes = buf.into_inner();
        assert!(!starts_at_zero(&mut Cursor::new(bytes.clone())).unwrap());
        assert_eq!(Archive::from_bytes(bytes).unwrap().read("x").unwrap(), b"1");
        assert!(!starts_at_zero(&mut Cursor::new(vec![0u8; 5])).unwrap());
    }

    #[test]
    fn extract_rejects_parent_dir() {
        let mut a = Archive::from_bytes(make_zip()).unwrap();
        let dir = std::env::temp_dir().join(format!("apkinfo-zip-test-{}", std::process::id()));
        let bad = dir.join("..").join("x.txt");
        assert!(matches!(
            a.extract_to("res/a.txt", &bad),
            Err(ZipError::UnsafePath(_))
        ));
        let good = dir.join("sub").join("a.txt");
        a.extract_to("res/a.txt", &good).unwrap();
        assert_eq!(std::fs::read(&good).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
