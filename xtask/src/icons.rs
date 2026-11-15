//! Compile the owner's Icon Composer source and a macOS 11.0 bitmap fallback.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::shell::{Shell, System, cmd};

pub const ICON_NAME: &str = "AppIcon";
pub const PROJECT_NAME: &str = "twitter-dl.icon";
pub const MINIMUM_TARGET: &str = "11.0";

/// Returns the Icon Composer project after checking that every layer image
/// exists inside its `Assets` folder.
pub fn validate_source(root: &Path) -> Result<PathBuf> {
    let project = root.join("packaging/macos").join(PROJECT_NAME);
    let model: Value = serde_json::from_str(&fs::read_to_string(project.join("icon.json"))?)?;
    let assets = fs::canonicalize(project.join("Assets"))?;
    let mut references = Vec::new();
    for group in model["groups"].as_array().into_iter().flatten() {
        for layer in group["layers"].as_array().into_iter().flatten() {
            if let Some(name) = layer.get("image-name") {
                references.push(name.as_str().context("Icon layer image name is not text")?);
            }
            for variant in layer["image-name-specializations"].as_array().into_iter().flatten() {
                if let Some(name) = variant["value"].as_str() {
                    references.push(name);
                }
            }
        }
    }
    if references.is_empty() {
        bail!("Icon Composer project has no artwork");
    }
    for name in references {
        match fs::canonicalize(assets.join(name)) {
            Ok(candidate) if candidate.starts_with(&assets) && candidate.is_file() => {}
            _ => bail!("Missing or invalid Icon Composer artwork: {name}"),
        }
    }
    Ok(project)
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), destination)?;
        }
    }
    Ok(())
}

fn flag(name: &str, path: &Path) -> OsString {
    let mut value = OsString::from(name);
    value.push(path);
    value
}

/// Writes `AppIcon.icns` and `Assets.car` into `resources` and returns the
/// Info.plist keys that reference them.
pub fn build(
    shell: &mut dyn Shell,
    root: &Path,
    resources: &Path,
    work: &Path,
) -> Result<BTreeMap<&'static str, &'static str>> {
    let source = validate_source(root)?;
    let xcode = shell.output(cmd!["xcodebuild", "-version"])?;
    let major = xcode
        .strip_prefix("Xcode ")
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|digits| digits.parse::<u32>().ok());
    if !major.is_some_and(|major| major >= 26) {
        bail!("Adaptive macOS icons require full Xcode 26 or newer");
    }
    // Give actool a stable logical name shared with the legacy appiconset.
    let project = work.join(format!("{ICON_NAME}.icon"));
    copy_tree(&source, &project)?;
    // Retain the existing padded bitmap for systems predating Icon Composer.
    let fallback = root.join("packaging/macos/app-icon.png");
    let iconset = work.join("AppIcon.iconset");
    fs::create_dir(&iconset)?;
    let catalog = work.join("LegacyIcons.xcassets");
    let appicons = catalog.join(format!("{ICON_NAME}.appiconset"));
    fs::create_dir_all(&appicons)?;
    let mut images = Vec::new();
    for size in [16, 32, 128, 256, 512] {
        for (scale, suffix) in [(1, ""), (2, "@2x")] {
            let filename = format!("icon_{size}x{size}{suffix}.png");
            let raster = iconset.join(&filename);
            let pixels = (size * scale).to_string();
            shell.run(cmd!["sips", "-z", &pixels, &pixels, &fallback, "--out", &raster])?;
            fs::copy(&raster, appicons.join(&filename))?;
            images.push(json!({
                "idiom": "mac",
                "size": format!("{size}x{size}"),
                "scale": format!("{scale}x"),
                "filename": filename,
            }));
        }
    }
    let info = json!({"author": "xcode", "version": 1});
    fs::write(catalog.join("Contents.json"), json!({"info": info}).to_string())?;
    fs::write(appicons.join("Contents.json"), json!({"images": images, "info": info}).to_string())?;
    shell.run(cmd!["iconutil", "-c", "icns", &iconset, "-o", &resources.join("AppIcon.icns")])?;
    let compiled = work.join("compiled-icons");
    fs::create_dir(&compiled)?;
    shell.run(cmd![
        "xcrun",
        "actool",
        "--output-format=human-readable-text",
        "--notices",
        "--warnings",
        "--errors",
        "--platform=macosx",
        "--target-device=mac",
        &format!("--minimum-deployment-target={MINIMUM_TARGET}"),
        "--lightweight-asset-runtime-mode=enabled",
        "--enable-icon-stack-fallback-generation=disabled",
        "--include-all-app-icons",
        &format!("--app-icon={ICON_NAME}"),
        &flag("--output-partial-info-plist=", &work.join("icon-info.plist")),
        &flag("--compile=", &compiled),
        &catalog,
        &project,
    ])?;
    let car = compiled.join("Assets.car");
    if !fs::metadata(&car).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        bail!("actool did not produce the adaptive icon catalog; Xcode 26 or newer is required");
    }
    fs::copy(&car, resources.join("Assets.car"))?;
    Ok(BTreeMap::from([("CFBundleIconFile", "AppIcon"), ("CFBundleIconName", ICON_NAME)]))
}

pub fn run(resources: &Path, work: &Path, plist_path: &Path) -> Result<()> {
    let mut info = plist::Value::from_file(plist_path)?
        .into_dictionary()
        .context("Info.plist is not a dictionary")?;
    if info.get("LSMinimumSystemVersion").and_then(plist::Value::as_string) != Some(MINIMUM_TARGET) {
        bail!("Icon deployment target must match the app's existing macOS minimum");
    }
    for (key, value) in build(&mut System, crate::root(), resources, work)? {
        info.insert(key.into(), value.into());
    }
    plist::Value::Dictionary(info).to_file_xml(plist_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use sha2::{Digest, Sha256};

    use super::*;
    use crate::shell::Fake;

    fn files(directory: &Path, base: &Path, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, base, found);
            } else {
                let relative = path.strip_prefix(base).unwrap();
                let parts: Vec<_> = relative.iter().map(|p| p.to_string_lossy()).collect();
                found.insert(parts.join("/"));
            }
        }
    }

    #[test]
    fn original_project_references_existing_local_artwork() {
        let source = validate_source(crate::root()).unwrap();
        assert_eq!(source.file_name().unwrap(), "twitter-dl.icon");
        assert!(source.join("Assets/logo.png").is_file());
    }

    #[test]
    fn original_import_matches_recorded_hashes() {
        let manifest: Value = serde_json::from_str(
            &fs::read_to_string(crate::root().join("packaging/macos/icon-source.json")).unwrap(),
        )
        .unwrap();
        let source = validate_source(crate::root()).unwrap();
        assert_eq!(source.file_name().unwrap().to_str(), manifest["project"].as_str());
        let digests = manifest["sha256"].as_object().unwrap();
        let mut found = BTreeSet::new();
        files(&source, &source, &mut found);
        assert_eq!(found, digests.keys().cloned().collect());
        for (name, digest) in digests {
            let actual = hex::encode(Sha256::digest(fs::read(source.join(name)).unwrap()));
            assert_eq!(Some(actual.as_str()), digest.as_str(), "{name}");
        }
    }

    #[test]
    fn missing_or_escaping_artwork_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("packaging/macos/twitter-dl.icon");
        fs::create_dir_all(project.join("Assets")).unwrap();
        fs::write(root.path().join("outside.svg"), "outside").unwrap();
        for name in ["missing.svg", "../../../../outside.svg"] {
            let model = json!({"groups": [{"layers": [{"image-name": name}]}]});
            fs::write(project.join("icon.json"), model.to_string()).unwrap();
            assert!(validate_source(root.path()).is_err(), "{name}");
        }
    }

    #[test]
    fn older_xcode_cannot_silently_produce_a_static_only_release() {
        let directory = tempfile::tempdir().unwrap();
        let mut shell = Fake::new(|_: &[String]| Ok("Xcode 16.4\nBuild version fixture".into()));
        let error = build(&mut shell, crate::root(), directory.path(), directory.path()).unwrap_err();
        assert!(error.to_string().contains("Xcode 26"));
        assert_eq!(shell.commands, [["xcodebuild", "-version"]]);
    }

    #[test]
    fn compiler_output_preserves_legacy_support_and_bundle_icon_name() {
        let root = tempfile::tempdir().unwrap();
        let resources = root.path().join("Resources");
        let work = root.path().join("work");
        fs::create_dir(&resources).unwrap();
        fs::create_dir(&work).unwrap();
        let expected_project = work.join("AppIcon.icon").to_string_lossy().into_owned();
        let catalog = work.join("LegacyIcons.xcassets/AppIcon.appiconset/Contents.json");
        let compiled = work.join("compiled-icons/Assets.car");
        let mut shell = Fake::new(|command: &[String]| {
            match command[0].as_str() {
                "xcodebuild" => return Ok("Xcode 26.1\nBuild version fixture".into()),
                "sips" => fs::write(command.last().unwrap(), "fixture raster")?,
                "iconutil" => fs::write(command.last().unwrap(), "fixture icns")?,
                "xcrun" => {
                    let entries: Value = serde_json::from_str(&fs::read_to_string(&catalog)?)?;
                    let entries = entries["images"].as_array().unwrap();
                    assert_eq!(entries.len(), 10);
                    assert!(entries.iter().all(|entry| entry["idiom"] == "mac"));
                    assert!(command.iter().any(|arg| arg == "--minimum-deployment-target=11.0"));
                    assert!(command.iter().any(|arg| arg == "--app-icon=AppIcon"));
                    assert_eq!(command.last().unwrap(), &expected_project);
                    fs::write(&compiled, "fixture compiled catalog")?;
                }
                other => panic!("unexpected command {other}"),
            }
            Ok(String::new())
        });
        let info = build(&mut shell, crate::root(), &resources, &work).unwrap();
        assert_eq!(
            info,
            BTreeMap::from([("CFBundleIconFile", "AppIcon"), ("CFBundleIconName", "AppIcon")])
        );
        assert_eq!(fs::read(resources.join("Assets.car")).unwrap(), b"fixture compiled catalog");
        assert!(resources.join("AppIcon.icns").is_file());
        let original = validate_source(crate::root()).unwrap();
        assert_eq!(
            fs::read(work.join("AppIcon.icon/icon.json")).unwrap(),
            fs::read(original.join("icon.json")).unwrap()
        );
    }
}
