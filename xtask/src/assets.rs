//! Regenerate macOS icon padding and DMG artwork from existing app assets.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use image::imageops::{self, FilterType};
use image::{Rgba32FImage, RgbaImage};
use resvg::{tiny_skia, usvg};

const ICON_CANVAS: u32 = 1024;
const ICON_ARTWORK: u32 = 824;
const BACKGROUND_SIZE: (u32, u32) = (720, 460);

pub fn run(root: &Path) -> Result<()> {
    render_icon(root)?;
    render_background(root)?;
    println!("Rendered the DMG background at 1x/2x with the bundled fonts and a padded standard app icon.");
    Ok(())
}

/// Fits the logo's visible pixels within 824 px of a transparent 1024 px canvas.
fn render_icon(root: &Path) -> Result<()> {
    let image = image::open(root.join("assets/logo/logo.png"))?.into_rgba8();
    let visible = image.enumerate_pixels().filter(|(_, _, pixel)| pixel[3] > 0);
    let bounds = visible.fold(None, |bounds: Option<(u32, u32, u32, u32)>, (x, y, _)| {
        Some(match bounds {
            None => (x, y, x, y),
            Some((left, top, right, bottom)) => (left.min(x), top.min(y), right.max(x), bottom.max(y)),
        })
    });
    let Some((left, top, right, bottom)) = bounds else {
        bail!("App icon is empty");
    };
    let cropped = imageops::crop_imm(&image, left, top, right - left + 1, bottom - top + 1).to_image();
    let (width, height) = cropped.dimensions();
    let scale = (ICON_ARTWORK as f64 / width.max(height) as f64).min(1.0);
    let artwork = if scale < 1.0 {
        let target = |side: u32| ((side as f64 * scale).round() as u32).max(1);
        resize_premultiplied(&cropped, target(width), target(height))
    } else {
        cropped
    };
    let mut canvas = RgbaImage::new(ICON_CANVAS, ICON_CANVAS);
    let x = (ICON_CANVAS - artwork.width()) / 2;
    let y = (ICON_CANVAS - artwork.height()) / 2;
    imageops::replace(&mut canvas, &artwork, x.into(), y.into());
    canvas.save(root.join("packaging/macos/app-icon.png"))?;
    Ok(())
}

/// Lanczos resampling on premultiplied colour, so transparent edges keep no fringe.
fn resize_premultiplied(image: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let mut linear: Rgba32FImage = image::DynamicImage::ImageRgba8(image.clone()).into_rgba32f();
    for pixel in linear.pixels_mut() {
        let alpha = pixel[3];
        for channel in &mut pixel.0[..3] {
            *channel *= alpha;
        }
    }
    let mut resized = imageops::resize(&linear, width, height, FilterType::Lanczos3);
    for pixel in resized.pixels_mut() {
        let alpha = pixel[3].clamp(0.0, 1.0);
        pixel[3] = alpha;
        for channel in &mut pixel.0[..3] {
            *channel = if alpha > 0.0 { (*channel / alpha).clamp(0.0, 1.0) } else { 0.0 };
        }
    }
    image::DynamicImage::ImageRgba32F(resized).into_rgba8()
}

/// Renders the SVG with only the bundled Cera Round fonts, so release artwork
/// never depends on fonts installed on the host.
fn render_background(root: &Path) -> Result<()> {
    let directory = root.join("packaging/macos");
    let mut options = usvg::Options {
        resources_dir: Some(directory.clone()),
        ..usvg::Options::default()
    };
    let fonts = options.fontdb_mut();
    for face in ["Regular", "Medium", "Bold"] {
        fonts.load_font_data(fs::read(root.join(format!("assets/fonts/Cera_Round_{face}.ttf")))?);
    }
    let family = fonts
        .faces()
        .next()
        .and_then(|face| face.families.first())
        .map(|(name, _)| name.clone())
        .context("Bundled fonts could not be loaded")?;
    fonts.set_sans_serif_family(family.clone());
    options.font_family = family;
    let tree = usvg::Tree::from_data(&fs::read(directory.join("dmg-background.svg"))?, &options)?;
    for (scale, suffix) in [(1, ""), (2, "@2x")] {
        let (width, height) = (BACKGROUND_SIZE.0 * scale, BACKGROUND_SIZE.1 * scale);
        let mut pixmap = tiny_skia::Pixmap::new(width, height).context("Invalid background size")?;
        let transform = tiny_skia::Transform::from_scale(scale as f32, scale as f32);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        pixmap.save_png(directory.join(format!("dmg-background{suffix}.png")))?;
    }
    Ok(())
}
