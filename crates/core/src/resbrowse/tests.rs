use super::export::sanitize_path;
use super::*;

const PLAIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/resbrowse/plain.apk");
const OBFUSCATED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/testdata/resbrowse/obfuscated.apk"
);

fn open(path: &str) -> ResBrowser {
    let path = Path::new(path);
    let sources = sources(path).expect("sources");
    ResBrowser::open(path, &sources[0]).expect("open")
}

fn item<'a>(b: &'a ResBrowser, name: &str) -> &'a ResItem {
    b.index
        .items
        .iter()
        .find(|i| i.display_name() == name)
        .unwrap_or_else(|| panic!("no item {name}"))
}

/// 每个测试自己的临时目录（先清空）。
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("apkinfo-resbrowse-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

use std::path::PathBuf;

fn dir_counts(l: &DirListing) -> Vec<(String, usize)> {
    l.dirs.iter().map(|(n, v)| (n.clone(), v.len())).collect()
}

#[test]
fn plain_apk_lists_resources_by_name_with_variants() {
    let b = open(PLAIN);
    let logo = item(&b, "@drawable/logo");
    assert_eq!(logo.kind, ResKind::Image);
    let qualifiers: Vec<&str> = logo.variants.iter().map(|v| v.qualifier.as_str()).collect();
    assert_eq!(qualifiers, ["night-v31", "mdpi-v4", "xxhdpi-v4"]);
    assert_eq!(logo.primary().path, "res/drawable-xxhdpi-v4/logo.png");

    assert_eq!(item(&b, "@drawable/vec").kind, ResKind::Vector);
    assert_eq!(item(&b, "@drawable/box").kind, ResKind::Xml);
    assert_eq!(item(&b, "@font/sans").kind, ResKind::Font);
    assert_eq!(item(&b, "@raw/blob").kind, ResKind::Other);
}

#[test]
fn files_outside_the_table_and_assets_are_listed() {
    let b = open(PLAIN);
    let stray = item(&b, "res/stray/extra.png");
    assert_eq!(
        (stray.area, stray.kind, stray.resource_id),
        (Area::Res, ResKind::Image, None)
    );

    let assets: Vec<&str> = b
        .index
        .items
        .iter()
        .filter(|i| i.area == Area::Assets)
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(
        assets,
        [
            "data/config.json",
            "fonts/b.ttf",
            "fonts/extra/a.otf",
            "readme.txt"
        ]
    );
    assert_eq!(item(&b, "fonts/extra/a.otf").kind, ResKind::Font);
}

#[test]
fn assets_listing_walks_one_directory_level() {
    let b = open(PLAIN);
    let root = b.index.assets_listing("");
    assert_eq!(
        dir_counts(&root),
        [("data".to_string(), 1), ("fonts".to_string(), 2)]
    );
    let names = |l: &DirListing| -> Vec<String> {
        l.files
            .iter()
            .map(|&i| b.index.items[i].name.clone())
            .collect()
    };
    assert_eq!(names(&root), ["readme.txt"]);
    let fonts = b.index.assets_listing("fonts/");
    assert_eq!(dir_counts(&fonts), [("extra".to_string(), 1)]);
    assert_eq!(names(&fonts), ["fonts/b.ttf"]);
}

#[test]
fn files_area_lists_every_zip_entry_by_path() {
    let b = open(PLAIN);
    let files: Vec<&str> = b
        .index
        .items
        .iter()
        .filter(|i| i.area == Area::Files)
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(files.len(), 19, "包内 19 个条目全收：{files:?}");
    assert!(files.windows(2).all(|w| w[0] < w[1]), "按路径排序");
    for f in &files {
        assert_eq!(item(&b, f).primary().path, *f, "名字即包内路径");
    }
}

#[test]
fn files_area_reuses_resource_classification() {
    let b = open(PLAIN);
    let kind = |p: &str| item(&b, p).kind;
    // res / assets 里已经分过类的沿用结果（矢量要读根元素才认得出）。
    assert_eq!(kind("res/drawable-v21/vec.xml"), ResKind::Vector);
    assert_eq!(kind("res/drawable-mdpi-v4/logo.png"), ResKind::Image);
    assert_eq!(kind("assets/fonts/b.ttf"), ResKind::Font);
    // 其余按扩展名：清单是二进制 XML，可反编译查看。
    assert_eq!(kind("AndroidManifest.xml"), ResKind::Xml);
    assert_eq!(kind("resources.arsc"), ResKind::Other);
}

#[test]
fn files_listing_walks_from_the_zip_root() {
    let b = open(PLAIN);
    let root = b.index.listing(Area::Files, "");
    assert_eq!(
        dir_counts(&root),
        [("assets".to_string(), 4), ("res".to_string(), 13)]
    );
    // 目录带着其下（递归）全部文件的下标，勾选目录就是勾这些。
    let (_, under_assets) = &root.dirs[0];
    let mut paths: Vec<&str> = under_assets
        .iter()
        .map(|&i| b.index.items[i].name.as_str())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "assets/data/config.json",
            "assets/fonts/b.ttf",
            "assets/fonts/extra/a.otf",
            "assets/readme.txt"
        ]
    );
    let names: Vec<&str> = root
        .files
        .iter()
        .map(|&i| b.index.items[i].name.as_str())
        .collect();
    assert_eq!(names, ["AndroidManifest.xml", "resources.arsc"]);
    let fonts = b.index.listing(Area::Files, "assets/fonts/");
    assert_eq!(dir_counts(&fonts), [("extra".to_string(), 1)]);
}

#[test]
fn files_area_counts_and_exports_by_package_path() {
    let b = open(PLAIN);
    let total: usize = b.counts(Area::Files).values().sum();
    assert_eq!(total, 19);
    let manifest = item(&b, "AndroidManifest.xml");
    let opts = export::ExportOptions {
        naming: export::Naming::ResourceName,
        all_variants: false,
    };
    let plan = export::plan_export(&[manifest], opts);
    assert_eq!(plan[0].1, "AndroidManifest.xml");
    let text = b
        .decompile_xml("AndroidManifest.xml")
        .expect("清单可反编译");
    assert!(text.contains("<manifest"), "{text}");
}

#[test]
fn obfuscated_names_show_resource_ids() {
    let b = open(OBFUSCATED);
    let logo = item(&b, "@drawable/0x7f020001");
    assert_eq!(logo.kind, ResKind::Image);
    assert_eq!(logo.variants.len(), 3);
    assert_eq!(item(&b, "@drawable/0x7f020002").kind, ResKind::Vector);
}

#[test]
fn extensionless_files_are_sniffed() {
    assert_eq!(sniff_ext(b"\x89PNG\r\n\x1a\n...."), Some("png"));
    assert_eq!(sniff_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
    assert_eq!(
        sniff_ext(&[0x03, 0x00, 0x08, 0x00, 0, 0, 0, 0]),
        Some("xml")
    );
    assert_eq!(sniff_ext(b"OTTO"), Some("otf"));
    assert_eq!(sniff_ext(b"hello"), None);
}

#[test]
fn preview_and_single_exports() {
    let b = open(PLAIN);
    // 默认目录那份被 aapt2 去掉了需要新 API 的属性，完整的在 v21：预览默认就选它。
    let vec = item(&b, "@drawable/vec").primary().path.clone();
    assert_eq!(vec, "res/drawable-v21/vec.xml");
    let xml = b.decompile_xml(&vec).expect("decompile");
    assert!(xml.contains("<vector"), "{xml}");
    assert!(xml.contains("@color/brand"), "{xml}");
    assert!(b.render(&vec, 48).is_some());
    assert!(b.export_svg(&vec).is_some_and(|s| s.contains("<svg")));
    let raw = b.read("res/drawable-xxhdpi-v4/logo.png").unwrap();
    assert_eq!(
        b.export_png("res/drawable-xxhdpi-v4/logo.png", 512),
        Some(raw)
    );
    assert_eq!(b.decompile_xml("assets/data/config.json"), None);
    let text = b.file_bytes(&vec, true).unwrap();
    assert!(text.starts_with(b"<?xml"), "decompiled");
    assert!(crate::axml::is_binary_xml(
        &b.file_bytes(&vec, false).unwrap()
    ));
    assert_eq!(b.file_bytes("assets/readme.txt", true).unwrap(), b"root");
    // 批量读取共用一个渲染器，结果与逐个读取一致。
    for decompile in [true, false] {
        let paths = [vec.as_str(), "assets/readme.txt", "assets/missing"];
        let batch: Vec<_> =
            b.with_file_bytes(decompile, |read| paths.iter().map(|p| read(p)).collect());
        let single: Vec<_> = paths.iter().map(|p| b.file_bytes(p, decompile)).collect();
        assert_eq!(batch, single);
    }
    assert_eq!(b.counts(Area::Assets).get(&ResKind::Font), Some(&2));
}

#[test]
fn export_plan_restores_resource_directories() {
    let b = open(OBFUSCATED);
    // 文件区与 res / assets 指向同一批文件，界面上不会混在一起导出。
    let items: Vec<&ResItem> = b
        .index
        .items
        .iter()
        .filter(|i| i.area != Area::Files)
        .collect();
    let plan = plan_export(
        &items,
        ExportOptions {
            naming: Naming::ResourceName,
            all_variants: true,
        },
    );
    let targets: Vec<&str> = plan.iter().map(|(_, t)| t.as_str()).collect();
    assert!(
        targets.contains(&"drawable-night-v31/0x7f020001.png"),
        "{targets:?}"
    );
    assert!(
        targets.contains(&"drawable-xxhdpi-v4/0x7f020001.png"),
        "{targets:?}"
    );
    assert!(targets.contains(&"font/0x7f030000.ttf"), "{targets:?}");
    assert!(targets.contains(&"assets/fonts/extra/a.otf"), "{targets:?}");

    let primary_only = plan_export(
        &items,
        ExportOptions {
            naming: Naming::OriginalPath,
            all_variants: false,
        },
    );
    assert_eq!(primary_only.len(), items.len());
    assert!(primary_only.iter().all(|(src, dst)| src == dst));
}

#[test]
fn export_plan_dedups_case_insensitively() {
    let mk = |name: &str| ResItem {
        area: Area::Res,
        kind: ResKind::Image,
        resource_id: None,
        type_name: String::new(),
        name: name.into(),
        variants: vec![Variant {
            qualifier: String::new(),
            density: 0,
            path: name.into(),
            size: 1,
            kind: ResKind::Image,
            ext: "png".into(),
        }],
        ext: "png".into(),
    };
    let (a, b, c) = (mk("res/A.png"), mk("res/a.png"), mk("res/a.9.png"));
    let plan = plan_export(
        &[&a, &b, &c, &c],
        ExportOptions {
            naming: Naming::OriginalPath,
            all_variants: true,
        },
    );
    let targets: Vec<&str> = plan.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(
        targets,
        ["res/A.png", "res/a-1.png", "res/a.9.png", "res/a-1.9.png"]
    );
}

#[test]
fn package_paths_cannot_escape_the_target() {
    assert_eq!(sanitize_path("../../etc/passwd"), "etc/passwd");
    assert_eq!(sanitize_path("/abs/../x.png"), "abs/x.png");
    assert_eq!(sanitize_path("a\\..\\b.png"), "a/b.png");
    assert_eq!(sanitize_path("C:/x"), "C_/x");
    assert_eq!(sanitize_path("../.."), "file");
    assert_eq!(sanitize_path("assets/con/nul.png"), "assets/con_/nul_.png");
    assert_eq!(sanitize_path("res/COM1.tar.gz"), "res/COM1_.tar.gz");
    assert_eq!(sanitize_path("res/console.png"), "res/console.png");
}

#[test]
fn export_to_directory_never_overwrites() {
    let b = open(PLAIN);
    let dir = temp_dir("dir");
    std::fs::create_dir_all(dir.join("drawable")).unwrap();
    std::fs::write(dir.join("drawable/vec.xml"), b"keep").unwrap();
    let vec = item(&b, "@drawable/vec");
    let plan = plan_export(
        &[vec],
        ExportOptions {
            naming: Naming::ResourceName,
            all_variants: false,
        },
    );
    assert_eq!(
        plan,
        [(
            "res/drawable-v21/vec.xml".to_string(),
            "drawable-v21/vec.xml".to_string()
        )]
    );
    let plan = vec![(
        "res/drawable/vec.xml".to_string(),
        "drawable/vec.xml".to_string(),
    )];
    let mut ticks = Vec::new();
    let report = export_files(
        &plan,
        &Destination::Dir(dir.clone()),
        |p| b.read(p),
        |done, total| ticks.push((done, total)),
    )
    .unwrap();
    assert_eq!(
        report,
        ExportReport {
            written: 1,
            failed: vec![]
        }
    );
    assert_eq!(ticks, [(1, 1)]);
    assert_eq!(
        std::fs::read(dir.join("drawable/vec.xml")).unwrap(),
        b"keep"
    );
    assert_eq!(
        std::fs::read(dir.join("drawable/vec-1.xml")).unwrap(),
        b.read("res/drawable/vec.xml").unwrap()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn export_to_zip_and_report_missing_files() {
    let b = open(PLAIN);
    let dir = temp_dir("zip");
    let out = dir.join("out.zip");
    let plan = vec![
        (
            "assets/readme.txt".to_string(),
            "assets/readme.txt".to_string(),
        ),
        ("missing/file".to_string(), "missing/file".to_string()),
    ];
    let report = export_files(
        &plan,
        &Destination::Zip(out.clone()),
        |p| b.read(p),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(report.written, 1);
    assert_eq!(report.failed, ["missing/file"]);
    assert!(!dir.join("out.zip.part").exists(), "temp file renamed away");
    let mut zip = crate::zip::Archive::open_file(&out).unwrap();
    assert_eq!(zip.file_names(), ["assets/readme.txt"]);
    assert_eq!(zip.read("assets/readme.txt").unwrap(), b"root");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_sources_put_base_first() {
    use std::io::Write as _;
    let dir = temp_dir("xapk");
    let path = dir.join("app.apks");
    let plain = std::fs::read(PLAIN).unwrap();
    let mut w = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let opts = zip::write::SimpleFileOptions::default();
    for name in ["split_config.xxhdpi.apk", "base.apk", "toc.pb"] {
        w.start_file(name, opts).unwrap();
        w.write_all(&plain).unwrap();
    }
    w.finish().unwrap();

    let list = sources(&path).unwrap();
    let labels: Vec<&str> = list.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["base.apk", "split_config.xxhdpi.apk"]);
    let split = ResBrowser::open(&path, &list[1]).unwrap();
    assert!(split
        .index
        .items
        .iter()
        .any(|i| i.display_name() == "@drawable/logo"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn variants_keep_their_own_format() {
    let b = open(PLAIN);
    let ic = item(&b, "@mipmap/ic");
    let formats: Vec<(&str, ResKind, &str)> = ic
        .variants
        .iter()
        .map(|v| (v.qualifier.as_str(), v.kind, v.ext.as_str()))
        .collect();
    assert_eq!(
        formats,
        [
            ("xxhdpi-v4", ResKind::Image, "png"),
            ("anydpi-v26", ResKind::Xml, "xml")
        ]
    );
    // 整项跟随最优变体（anydpi），但按资源名导出时每个变体用自己的扩展名。
    assert_eq!((ic.kind, ic.ext.as_str()), (ResKind::Xml, "xml"));
    assert_eq!(ic.primary_index(), 1);
    let plan = plan_export(
        &[ic],
        ExportOptions {
            naming: Naming::ResourceName,
            all_variants: true,
        },
    );
    let targets: Vec<&str> = plan.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(
        targets,
        ["mipmap-xxhdpi-v4/ic.png", "mipmap-anydpi-v26/ic.xml"]
    );
}
