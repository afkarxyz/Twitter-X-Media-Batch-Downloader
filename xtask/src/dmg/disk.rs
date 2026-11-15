//! Creates the drag-to-install disk image without Finder automation: the
//! window layout is written straight into the volume's `.DS_Store`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use super::alias::{Alias, MAC_EPOCH_OFFSET};
use super::ds_store::{self, Data, Record};
use super::{APP_NAME, ICON_LOCATIONS, ICON_SIZE, Layout, TEXT_SIZE, VOLUME_NAME, WINDOW_ORIGIN, WINDOW_SIZE};
use crate::shell::{Shell, cmd};

/// FinderInfo for a folder with the kHasCustomIcon flag, so the volume shows `.VolumeIcon.icns`.
const CUSTOM_ICON_FINDER_INFO: &str = "0000000000000000040000000000000000000000000000000000000000000000";

pub fn create(shell: &mut dyn Shell, layout: &Layout, asset: &Path, work: &Path) -> Result<()> {
    let scratch = work.join("writable.dmg");
    // Headroom for HFS+ metadata, the background and the volume icon.
    let megabytes = tree_size(&layout.app)? / (1 << 20) * 6 / 5 + 32;
    shell.run(cmd![
        "hdiutil", "create", "-ov", "-volname", VOLUME_NAME, "-fs", "HFS+",
        "-fsargs", "-c c=64,a=16,e=16", "-size", &format!("{megabytes}m"), &scratch,
    ])?;
    let attached = shell.output(cmd![
        "hdiutil", "attach", "-plist", "-nobrowse", "-noautoopen", "-noverify", "-owners", "off", &scratch,
    ])?;
    let mount = mount_point(&attached)?;
    let populated = populate(shell, layout, &mount);
    let detached = shell
        .run(cmd!["hdiutil", "detach", &mount])
        .or_else(|_| shell.run(cmd!["hdiutil", "detach", "-force", &mount]));
    populated?;
    detached?;
    shell.run(cmd![
        "hdiutil", "convert", &scratch, "-ov", "-format", "UDZO", "-imagekey", "zlib-level=9", "-o", asset,
    ])
}

fn tree_size(path: &Path) -> Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    fs::read_dir(path)?.try_fold(0, |total, entry| Ok(total + tree_size(&entry?.path())?))
}

fn mount_point(attach_plist: &str) -> Result<PathBuf> {
    let output = plist::Value::from_reader_xml(attach_plist.as_bytes())?;
    output
        .as_dictionary()
        .and_then(|info| info.get("system-entities"))
        .and_then(plist::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|entity| entity.as_dictionary()?.get("mount-point")?.as_string())
        .map(PathBuf::from)
        .context("hdiutil attach reported no mount point")
}

fn populate(shell: &mut dyn Shell, layout: &Layout, mount: &Path) -> Result<()> {
    // ditto keeps the signed bundle's permissions, symlinks and extended attributes.
    shell.run(cmd!["ditto", &layout.app, &mount.join(APP_NAME)])?;
    shell.run(cmd!["ln", "-s", "/Applications", &mount.join("Applications")])?;
    // One HiDPI TIFF holding the 1x background and its @2x sibling.
    let background = mount.join(".background.tiff");
    shell.run(cmd![
        "tiffutil", "-cathidpicheck", &layout.background, &layout.retina_background, "-out", &background,
    ])?;
    fs::copy(&layout.icon, mount.join(".VolumeIcon.icns"))?;
    shell.run(cmd!["xattr", "-wx", "com.apple.FinderInfo", CUSTOM_ICON_FINDER_INFO, mount])?;
    let alias = background_alias(mount, &background)?;
    fs::write(mount.join(".DS_Store"), ds_store::encode(finder_records(alias)?)?)?;
    Ok(())
}

fn mac_time(time: SystemTime) -> Result<f64> {
    Ok(time.duration_since(UNIX_EPOCH)?.as_secs_f64() + MAC_EPOCH_OFFSET)
}

#[cfg(unix)]
fn catalog_id(path: &Path) -> Result<u32> {
    use std::os::unix::fs::MetadataExt;
    // HFS+ reports each item's catalog node ID as its inode number.
    Ok(u32::try_from(fs::symlink_metadata(path)?.ino())?)
}

#[cfg(not(unix))]
fn catalog_id(_: &Path) -> Result<u32> {
    anyhow::bail!("HFS+ catalog IDs are only available on macOS")
}

fn background_alias(mount: &Path, background: &Path) -> Result<Vec<u8>> {
    let utf8 = |path: &Path| path.to_str().map(str::to_owned).context("Mount paths must be UTF-8");
    let mount_point = utf8(mount)?;
    let volume_name = mount.file_name().map(Path::new).map(utf8).transpose()?.context("Volume has no name")?;
    let alias = Alias {
        volume_name: &volume_name,
        mount_point: &mount_point,
        volume_created: mac_time(fs::metadata(mount)?.created()?)?,
        file_name: ".background.tiff",
        cnid: catalog_id(background)?,
        folder_cnid: catalog_id(mount)?,
        created: mac_time(fs::metadata(background)?.created()?)?,
    };
    Ok(alias.encode())
}

/// The Finder window and icon view settings for the volume root.
pub fn finder_records(background_alias: Vec<u8>) -> Result<Vec<Record>> {
    let mut window = plist::Dictionary::new();
    let bounds = format!(
        "{{{{{}, {}}}, {{{}, {}}}}}",
        WINDOW_ORIGIN.0, WINDOW_ORIGIN.1, WINDOW_SIZE.0, WINDOW_SIZE.1
    );
    window.insert("WindowBounds".into(), bounds.into());
    window.insert("SidebarWidth".into(), 180.into());
    for key in [
        "ShowStatusBar", "ShowTabView", "ShowToolbar", "ShowPathbar", "ShowSidebar",
        "ContainerShowSidebar", "PreviewPaneVisibility",
    ] {
        window.insert(key.into(), false.into());
    }

    let mut view = plist::Dictionary::new();
    view.insert("viewOptionsVersion".into(), 1.into());
    view.insert("backgroundType".into(), 2.into());
    view.insert("backgroundImageAlias".into(), plist::Value::Data(background_alias));
    for key in ["backgroundColorRed", "backgroundColorGreen", "backgroundColorBlue"] {
        view.insert(key.into(), 1.0.into());
    }
    for (key, value) in [
        ("gridOffsetX", 0.0),
        ("gridOffsetY", 0.0),
        ("gridSpacing", 100.0),
        ("textSize", f64::from(TEXT_SIZE)),
        ("iconSize", f64::from(ICON_SIZE)),
        ("scrollPositionX", 0.0),
        ("scrollPositionY", 0.0),
    ] {
        view.insert(key.into(), value.into());
    }
    view.insert("arrangeBy".into(), "none".into());
    view.insert("showIconPreview".into(), false.into());
    view.insert("showItemInfo".into(), false.into());
    view.insert("labelOnBottom".into(), true.into());

    let mut records = vec![
        Record::plist(".", b"bwsp", &window.into())?,
        Record::plist(".", b"icvp", &view.into())?,
        Record::new(".", b"icvl", Data::Type(*b"icv4")),
        Record::new(".", b"vSrn", Data::Long(1)),
    ];
    records.extend(ICON_LOCATIONS.iter().map(|&(name, position)| Record::icon_location(name, position)));
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_point_comes_from_the_attach_plist() {
        let output = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>system-entities</key><array>
<dict><key>dev-entry</key><string>/dev/disk4</string></dict>
<dict><key>dev-entry</key><string>/dev/disk4s1</string>
<key>mount-point</key><string>/Volumes/Twitter:X Media Batch Downloader</string></dict>
</array></dict></plist>"#;
        assert_eq!(mount_point(output).unwrap(), Path::new("/Volumes/Twitter:X Media Batch Downloader"));
        assert!(mount_point("<plist version=\"1.0\"><dict/></plist>").is_err());
    }

    #[test]
    fn finder_records_describe_the_install_window() {
        let records = ds_store::decode(&ds_store::encode(finder_records(vec![1, 2, 3]).unwrap()).unwrap()).unwrap();
        for (name, position) in ICON_LOCATIONS {
            assert_eq!(ds_store::icon_location(&records, name), Some(position));
        }
        let window = ds_store::plist(&records, ".", b"bwsp").unwrap();
        assert_eq!(window["WindowBounds"].as_string(), Some("{{120, 120}, {720, 460}}"));
        let view = ds_store::plist(&records, ".", b"icvp").unwrap();
        assert_eq!(view["backgroundImageAlias"].as_data(), Some(&[1, 2, 3][..]));
        assert_eq!(view["arrangeBy"].as_string(), Some("none"));
    }
}
