//! Release packaging tools, run with `cargo xtask <command>`.

mod assets;
mod dmg;
mod icons;
mod shell;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

const USAGE: &str = "\
Usage: cargo xtask <command>

Commands:
  macos-icons <resources> <work> <plist>
      Compile the Icon Composer project and the bitmap fallback into an app bundle.
  macos-dmg <app> <asset>
      Build and verify the drag-to-install disk image for a signed app bundle.
  macos-assets
      Regenerate the padded app icon and the 1x/2x DMG background.";

/// The repository root, which holds the packaging sources.
pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside the repository")
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next().unwrap_or_default();
    let rest: Vec<PathBuf> = args.map(PathBuf::from).collect();
    match (command.to_str().unwrap_or_default(), rest.as_slice()) {
        ("macos-icons", [resources, work, plist]) => icons::run(resources, work, plist),
        ("macos-dmg", [app, asset]) => dmg::run(app, asset),
        ("macos-assets", []) => assets::run(root()),
        ("" | "help" | "-h" | "--help", _) => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("Unknown command or arguments: {}\n\n{USAGE}", show(&command)),
    }
}

fn show(value: &OsString) -> String {
    value.to_string_lossy().into_owned()
}
