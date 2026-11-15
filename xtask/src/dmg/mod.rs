//! Finder-independent, Retina-aware macOS drag-to-install disk image layout.

mod alias;
mod disk;
mod ds_store;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::shell::{Cmd, Shell, System, cmd};

pub const APP_NAME: &str = "TwitterXMediaBatchDownloader.app";
pub const VOLUME_NAME: &str = "Twitter/X Media Batch Downloader";
pub const WINDOW_ORIGIN: (u32, u32) = (120, 120);
pub const WINDOW_SIZE: (u32, u32) = (720, 460);
pub const ICON_SIZE: u32 = 112;
pub const TEXT_SIZE: u32 = 13;
pub const ICON_LOCATIONS: [(&str, (u32, u32)); 2] = [(APP_NAME, (192, 236)), ("Applications", (528, 236))];

/// The validated inputs of the disk image.
#[derive(Debug)]
pub struct Layout {
    pub app: PathBuf,
    pub icon: PathBuf,
    pub background: PathBuf,
    pub retina_background: PathBuf,
}

pub fn png_size(path: &Path) -> Result<(u32, u32)> {
    let mut header = Vec::with_capacity(24);
    fs::File::open(path)?.take(24).read_to_end(&mut header)?;
    if header.len() != 24 || &header[..8] != b"\x89PNG\r\n\x1a\n" || &header[12..16] != b"IHDR" {
        bail!("Invalid DMG background PNG: {}", path.display());
    }
    let read = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    Ok((read(16), read(20)))
}

pub fn settings(root: &Path, app: &Path) -> Result<Layout> {
    let background = root.join("packaging/macos/dmg-background.png");
    let retina_background = background.with_file_name("dmg-background@2x.png");
    if png_size(&background)? != WINDOW_SIZE
        || png_size(&retina_background)? != (WINDOW_SIZE.0 * 2, WINDOW_SIZE.1 * 2)
    {
        bail!("DMG background dimensions do not match the logical window size");
    }
    if app.file_name().is_none_or(|name| name != APP_NAME) || !app.is_dir() {
        bail!("Expected the signed {APP_NAME} bundle");
    }
    Ok(Layout {
        app: app.to_path_buf(),
        icon: app.join("Contents/Resources/AppIcon.icns"),
        background,
        retina_background,
    })
}

/// The steps of a build that touch the disk image.
pub trait Host: Shell {
    fn create_image(&mut self, layout: &Layout, asset: &Path, work: &Path) -> Result<()>;
    fn verify_mounted_layout(&mut self, mount: &Path) -> Result<()>;
}

impl Host for System {
    fn create_image(&mut self, layout: &Layout, asset: &Path, work: &Path) -> Result<()> {
        disk::create(self, layout, asset, work)
    }

    fn verify_mounted_layout(&mut self, mount: &Path) -> Result<()> {
        verify_mounted_layout(self, mount)
    }
}

fn is_nonempty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn number(value: Option<&plist::Value>) -> Option<f64> {
    let value = value?;
    value.as_real().or_else(|| value.as_signed_integer().map(|n| n as f64))
}

/// Validates the actual mounted artifact on the macOS packaging runner.
pub fn verify_mounted_layout(shell: &mut dyn Shell, mount: &Path) -> Result<()> {
    let app = mount.join(APP_NAME);
    let applications = mount.join("Applications");
    let info = plist::Value::from_file(app.join("Contents/Info.plist"))?
        .into_dictionary()
        .context("DMG app Info.plist is not a dictionary")?;
    let text = |key: &str| info.get(key).and_then(plist::Value::as_string).unwrap_or_default();
    let icon_file = text("CFBundleIconFile");
    ensure!(icon_file.strip_suffix(".icns").unwrap_or(icon_file) == "AppIcon", "DMG app does not reference its bundled icon");
    ensure!(text("CFBundleIconName") == "AppIcon", "DMG app does not reference its native icon catalog");
    let resources = app.join("Contents/Resources");
    ensure!(is_nonempty_file(&resources.join("Assets.car")), "DMG native icon catalog is missing");
    ensure!(resources.join("AppIcon.icns").is_file(), "DMG app icon is missing");
    ensure!(
        app.is_dir() && app.join("Contents/MacOS/TwitterXMediaBatchDownloader").is_file(),
        "DMG does not contain the Twitter/X Media Batch Downloader app"
    );
    let is_link = fs::symlink_metadata(&applications).is_ok_and(|meta| meta.file_type().is_symlink());
    ensure!(
        is_link && fs::read_link(&applications)? == Path::new("/Applications"),
        "DMG Applications shortcut is missing or incorrect"
    );
    ensure!(
        mount.join(".background.tiff").is_file() && mount.join(".VolumeIcon.icns").is_file(),
        "DMG background or volume icon is missing"
    );
    let store = ds_store::decode(&fs::read(mount.join(".DS_Store"))?)?;
    for (name, position) in ICON_LOCATIONS {
        ensure!(ds_store::icon_location(&store, name) == Some(position), "Incorrect DMG icon location: {name}");
    }
    let view = ds_store::plist(&store, ".", b"icvp")?;
    let window = ds_store::plist(&store, ".", b"bwsp")?;
    ensure!(
        number(view.get("backgroundType")) == Some(2.0)
            && number(view.get("iconSize")) == Some(f64::from(ICON_SIZE))
            && view.get("arrangeBy").and_then(plist::Value::as_string) == Some("none"),
        "DMG icon view settings were not saved"
    );
    ensure!(
        view.get("backgroundImageAlias").and_then(plist::Value::as_data).is_some_and(|alias| !alias.is_empty()),
        "DMG background image alias is missing"
    );
    let chrome = ["ShowToolbar", "ShowStatusBar", "ShowSidebar", "ShowPathbar", "ShowTabView"];
    ensure!(
        chrome.iter().all(|key| window.get(key).and_then(plist::Value::as_boolean) == Some(false)),
        "DMG window chrome does not match the install layout"
    );
    ensure!(
        window.get("WindowBounds").and_then(plist::Value::as_string) == Some("{{120, 120}, {720, 460}}"),
        "DMG window bounds do not match the background"
    );
    shell.run(cmd!["codesign", "--verify", "--deep", "--strict", &app])
}

fn detach(host: &mut impl Host, mount: &Path) -> Result<()> {
    let detach: Cmd = cmd!["hdiutil", "detach", mount];
    host.run(detach).or_else(|_| {
        // Only the read-only verification image at our private mountpoint.
        host.run(cmd!["hdiutil", "detach", "-force", mount])
    })
}

pub fn build(host: &mut impl Host, root: &Path, app: &Path, asset: &Path, work: &Path) -> Result<()> {
    let layout = settings(root, app)?;
    host.create_image(&layout, asset, work)?;
    host.run(cmd!["hdiutil", "verify", asset])?;
    let mount = work.join("verify-dmg");
    fs::create_dir(&mount)?;
    host.run(cmd!["hdiutil", "attach", asset, "-readonly", "-nobrowse", "-noautoopen", "-mountpoint", &mount])?;
    let verified = host.verify_mounted_layout(&mount);
    let detached = detach(host, &mount);
    verified?;
    detached
}

pub fn run(app: &Path, asset: &Path) -> Result<()> {
    let parent = asset.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let asset = fs::canonicalize(parent)?.join(asset.file_name().context("DMG path has no file name")?);
    let work = tempfile::Builder::new().prefix("macos-dmg-").tempdir()?;
    build(&mut System, crate::root(), &fs::canonicalize(app)?, &asset, work.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeHost {
        commands: Vec<Vec<String>>,
        create_error: Option<&'static str>,
        verify_error: Option<&'static str>,
        fail_plain_detach: bool,
    }

    impl FakeHost {
        fn new() -> Self {
            Self { commands: Vec::new(), create_error: None, verify_error: None, fail_plain_detach: false }
        }
    }

    impl Shell for FakeHost {
        fn run(&mut self, command: Cmd) -> Result<()> {
            self.output(command).map(drop)
        }

        fn output(&mut self, command: Cmd) -> Result<String> {
            let command: Vec<String> = command.iter().map(|a| a.to_string_lossy().into_owned()).collect();
            let plain_detach = command[..2] == ["hdiutil", "detach"] && !command.iter().any(|a| a == "-force");
            self.commands.push(command);
            if self.fail_plain_detach && plain_detach {
                bail!("fixture detach failed");
            }
            Ok(String::new())
        }
    }

    impl Host for FakeHost {
        fn create_image(&mut self, _: &Layout, _: &Path, _: &Path) -> Result<()> {
            self.create_error.map_or(Ok(()), |error| bail!(error))
        }

        fn verify_mounted_layout(&mut self, _: &Path) -> Result<()> {
            self.verify_error.map_or(Ok(()), |error| bail!(error))
        }
    }

    struct Fixture {
        directory: tempfile::TempDir,
        app: PathBuf,
        asset: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::Builder::new().prefix("macos-dmg-test-").tempdir().unwrap();
            let app = directory.path().join(APP_NAME);
            fs::create_dir_all(app.join("Contents/Resources")).unwrap();
            fs::write(app.join("Contents/Resources/AppIcon.icns"), "fixture icon").unwrap();
            let asset = directory.path().join("TwitterXMediaBatchDownloader-test.dmg");
            Self { directory, app, asset }
        }

        fn root(&self) -> &Path {
            self.directory.path()
        }

        fn mount(&self) -> String {
            self.root().join("verify-dmg").to_string_lossy().into_owned()
        }
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        header.extend(width.to_be_bytes());
        header.extend(height.to_be_bytes());
        header
    }

    #[test]
    fn layout_uses_logical_retina_size_and_only_the_signed_application() {
        let fixture = Fixture::new();
        fs::write(fixture.root().join("unrelated-private-file"), "must not be included").unwrap();
        let layout = settings(crate::root(), &fixture.app).unwrap();
        assert_eq!(layout.app, fixture.app);
        assert_eq!(WINDOW_SIZE, (720, 460));
        assert_eq!(png_size(&layout.background).unwrap(), (720, 460));
        assert_eq!(png_size(&layout.retina_background).unwrap(), (1440, 920));
        assert_eq!(layout.retina_background.file_name().unwrap(), "dmg-background@2x.png");
        let names: Vec<_> = ICON_LOCATIONS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, [APP_NAME, "Applications"]);
        let half = ICON_SIZE / 2;
        for (_, (x, y)) in ICON_LOCATIONS {
            assert!(x > half && x + half < WINDOW_SIZE.0);
            assert!(y - half > 150);
            assert!(y + half + TEXT_SIZE * 2 < 380);
        }
    }

    #[test]
    fn mismatched_background_size_is_rejected_before_disk_operations() {
        let fixture = Fixture::new();
        let artwork = fixture.root().join("packaging/macos");
        fs::create_dir_all(&artwork).unwrap();
        fs::write(artwork.join("dmg-background.png"), png_header(1440, 920)).unwrap();
        fs::write(artwork.join("dmg-background@2x.png"), png_header(1440, 920)).unwrap();
        let error = settings(fixture.root(), &fixture.app).unwrap_err();
        assert!(error.to_string().contains("dimensions"));
    }

    #[test]
    fn mounted_verification_failure_still_detaches_the_owned_image() {
        let fixture = Fixture::new();
        let mut host = FakeHost { verify_error: Some("fixture invalid layout"), ..FakeHost::new() };
        let error = build(&mut host, crate::root(), &fixture.app, &fixture.asset, fixture.root()).unwrap_err();
        assert!(error.to_string().contains("invalid layout"));
        let asset = fixture.asset.to_string_lossy();
        assert_eq!(host.commands[0], ["hdiutil", "verify", &*asset]);
        assert_eq!(host.commands.last().unwrap(), &["hdiutil", "detach", fixture.mount().as_str()]);
        assert!(host.commands[1].iter().any(|a| a == "-readonly"));
        assert!(host.commands[1].iter().any(|a| a == "-noautoopen"));
    }

    #[test]
    fn failed_disk_creation_never_attempts_to_mount_or_detach() {
        let fixture = Fixture::new();
        let mut host = FakeHost { create_error: Some("fixture build failed"), ..FakeHost::new() };
        let error = build(&mut host, crate::root(), &fixture.app, &fixture.asset, fixture.root()).unwrap_err();
        assert!(error.to_string().contains("build failed"));
        assert!(host.commands.is_empty());
    }

    #[test]
    fn invalid_bundle_name_and_truncated_png_are_rejected() {
        let fixture = Fixture::new();
        let error = settings(crate::root(), fixture.root()).unwrap_err();
        assert!(error.to_string().contains("signed"));
        let truncated = fixture.root().join("truncated.png");
        fs::write(&truncated, b"\x89PNG\r\n\x1a\n").unwrap();
        assert!(png_size(&truncated).unwrap_err().to_string().contains("Invalid"));
    }

    #[test]
    fn detach_failure_only_force_detaches_the_owned_verification_mount() {
        let fixture = Fixture::new();
        let mut host = FakeHost { fail_plain_detach: true, ..FakeHost::new() };
        build(&mut host, crate::root(), &fixture.app, &fixture.asset, fixture.root()).unwrap();
        assert_eq!(host.commands.last().unwrap(), &["hdiutil", "detach", "-force", fixture.mount().as_str()]);
    }
}
