# macOS packaging

The packaging tools are Rust, in the [`xtask`](../../xtask) crate, and run with
`cargo xtask <command>` (`cargo xtask help` lists them).

The app uses the owner's original `twitter-dl.icon` project, copied byte-for-byte
from the MacBook export. `icon-source.json` records the imported file hashes.
Packaging compiles it with full Xcode 26+ into `Assets.car`, under the shared
`AppIcon` bundle name, before signing the app. The existing padded `.icns` and
legacy catalog remain available on older macOS versions; the deployment floor
stays at 11.0. The running app preserves the bundle icon.

```sh
cargo xtask macos-icons <app>/Contents/Resources <work-dir> <app>/Contents/Info.plist
```

Only the macOS build runner requires Xcode 26+. Native compilation and appearance
selection are handled by Apple's tools; no layers, scales or appearance settings
in the supplied project are rewritten. Update the `.icon` source in Icon Composer
and replace the package here to change the native design.

The DMG has a 720 x 460 point layout, a 1x/2x background using the bundled
Cera Round font, a centre arrow without icon backplates, and the system's
`/Applications` shortcut. Finder chooses that folder's icon on the user's Mac.

```sh
cargo xtask macos-dmg <signed TwitterXMediaBatchDownloader.app> out/TwitterXMediaBatchDownloader.dmg
```

The image is built without Finder automation: `hdiutil` creates an HFS+ volume,
`tiffutil` joins the 1x/2x backgrounds into one HiDPI TIFF, and the window
layout (bounds, hidden chrome, icon size and positions, background alias) is
written straight into the volume's `.DS_Store`.

After creation, the packaging runner verifies the image, mounts it read-only,
and checks the bundled executable, native icon catalog and legacy icon, the
Applications symlink, background, Finder window bounds and icon positions, then
verifies the app signature. The verification mount is detached even when
validation fails.

Regenerate artwork after editing the SVG or app logo:

```sh
cargo xtask macos-assets
```

The SVG is rendered with only the bundled Cera Round fonts, so release artwork
does not depend on host fonts. `app-icon.png` fits the original artwork within
824 px of a transparent 1024 px canvas, preserving aspect ratio and consistent
Dock margins. The original logo stays unchanged for Windows, Linux and the
interface.

Portable packaging contract checks (no macOS tools required):

```sh
cargo test --package xtask
```

Native DMG generation, signing and Finder appearance require a macOS runner;
they cannot be exercised on Windows.
