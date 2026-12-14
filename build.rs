//! Rasterizes the Lucide icons in assets/icons/ into 64×64 alpha masks in
//! OUT_DIR, which src/ui/icons.rs builds into the app, and the app icon
//! (assets/app-icon.svg) into raw RGBA for the window. On Windows that same
//! drawing is also written as an .ico and embedded in yumuzip.exe, so Explorer
//! and the taskbar show it. Doing it here keeps SVG parsing off the app's
//! UI thread and out of the binary entirely.

use std::path::{Path, PathBuf};

/// Pixels per side: sharp up to an 18-point icon on a 3× display.
const SIDE: u32 = 64;

/// Pixels per side of the app icon: the Dock draws it at up to 128 points on
/// a 2× display.
const APP_ICON_SIDE: u32 = 256;

fn main() {
    emit_git_sha();
    app_icon();
    // The egui window icon is set at runtime. Windows also wants the icon
    // stored in the executable, which is what a folder and the taskbar use
    // before the window exists.
    if std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() == Some("windows") {
        embed_windows_icon();
    }
    let icons = Path::new("assets/icons");
    println!("cargo:rerun-if-changed={}", icons.display());
    let out = Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("icons");
    // Start empty, so an icon whose SVG was removed or renamed fails the
    // build at its include_bytes! instead of keeping a stale mask.
    if out.exists() {
        std::fs::remove_dir_all(&out).expect("clear OUT_DIR/icons");
    }
    std::fs::create_dir_all(&out).expect("create OUT_DIR/icons");
    let mut entries: Vec<_> = std::fs::read_dir(icons)
        .expect("assets/icons exists")
        .map(|entry| entry.expect("readable entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "svg"))
        .collect();
    entries.sort();
    for path in entries {
        println!("cargo:rerun-if-changed={}", path.display());
        let data = std::fs::read(&path).expect("readable svg");
        let tree = resvg::usvg::Tree::from_data(
            &data,
            &resvg::usvg::Options::default(),
            &resvg::usvg::Resolvers::default(),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let mut pixmap = resvg::tiny_skia::Pixmap::new(SIDE, SIDE).expect("non-zero size");
        let size = tree.size();
        let transform = resvg::tiny_skia::Transform::from_scale(
            SIDE as f32 / size.width(),
            SIDE as f32 / size.height(),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        // The icons are white, so coverage is all that is kept.
        let alpha: Vec<u8> = pixmap.pixels().iter().map(|p| p.alpha()).collect();
        let name = path.file_stem().expect("file name").to_string_lossy();
        std::fs::write(out.join(format!("{name}.alpha")), alpha).expect("write mask");
    }
}

/// Renders assets/app-icon.svg to straight (not premultiplied) RGBA, the form
/// the window icon takes, as OUT_DIR/app-icon.rgba.
fn app_icon() {
    let path = Path::new("assets/app-icon.svg");
    println!("cargo:rerun-if-changed={}", path.display());
    // macOS expects Apple's 824/1024 Dock padding baked into app-icon.svg;
    // Windows and Linux taskbar/window icons fill the full square.
    let full_bleed = std::env::var("CARGO_CFG_TARGET_OS").ok().as_deref() != Some("macos");
    let rgba = render_icon(APP_ICON_SIDE, full_bleed);
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    std::fs::write(Path::new(&out).join("app-icon.rgba"), rgba).expect("write app icon");
}

/// Exposes the full git commit SHA (`YUMUZIP_GIT_SHA`) when available so the
/// Nightly update channel can tell whether the running build already matches
/// the latest nightly release.
fn emit_git_sha() {
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    watch_git_head();
    let sha = std::env::var("GITHUB_SHA")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .or_else(|| {
            let out = std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let s = String::from_utf8(out.stdout)
                .ok()?
                .trim()
                .to_ascii_lowercase();
            (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
        });
    if let Some(sha) = sha {
        println!("cargo:rustc-env=YUMUZIP_GIT_SHA={sha}");
    }
}

/// Tells Cargo to rerun this build script when the local Git `HEAD` moves.
fn watch_git_head() {
    let dot_git = Path::new(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git.to_path_buf()
    } else if dot_git.is_file() {
        let Ok(content) = std::fs::read_to_string(dot_git) else {
            return;
        };
        let Some(rest) = content.trim().strip_prefix("gitdir:") else {
            return;
        };
        let path = Path::new(rest.trim());
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            Path::new(".").join(path)
        }
    } else {
        return;
    };

    let head = git_dir.join("HEAD");
    if head.exists() {
        println!("cargo:rerun-if-changed={}", head.display());
        if let Ok(content) = std::fs::read_to_string(&head)
            && let Some(ref_path) = content.trim().strip_prefix("ref:")
        {
            let ref_file = git_dir.join(ref_path.trim());
            if ref_file.exists() {
                println!("cargo:rerun-if-changed={}", ref_file.display());
            }
            let packed = git_dir.join("packed-refs");
            if packed.exists() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
        }
    }
}

/// Draws assets/app-icon.svg at `side` pixels, straight RGBA.
/// When `full_bleed` is true, zooms onto the 824×824 rounded tile (leaving a
/// small anti-aliasing margin) so Windows/Linux taskbar icons match native app
/// icon sizes instead of carrying macOS's extra Dock padding.
fn render_icon(side: u32, full_bleed: bool) -> Vec<u8> {
    let path = Path::new("assets/app-icon.svg");
    let data = std::fs::read(path).expect("readable app icon");
    let tree = resvg::usvg::Tree::from_data(
        &data,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut pixmap = resvg::tiny_skia::Pixmap::new(side, side).expect("non-zero size");
    let size = tree.size();
    let transform = if full_bleed {
        const TILE_INSET: f32 = 92.0;
        const TILE_SPAN: f32 = 1024.0 - 2.0 * TILE_INSET;
        let scale = side as f32 / TILE_SPAN;
        resvg::tiny_skia::Transform::from_scale(scale, scale)
            .pre_translate(-TILE_INSET, -TILE_INSET)
    } else {
        resvg::tiny_skia::Transform::from_scale(
            side as f32 / size.width(),
            side as f32 / size.height(),
        )
    };
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect()
}

/// Sizes Windows actually asks the executable for: lists, the taskbar, large
/// icons, and the 256 jumbo size Explorer scales the others from.
const EXE_ICON_SIDES: [u32; 4] = [16, 32, 48, 256];

/// Renders the app icon to an .ico and compiles it into the executable.
fn embed_windows_icon() {
    let images: Vec<(u32, Vec<u8>)> = EXE_ICON_SIDES
        .into_iter()
        .map(|side| (side, render_icon(side, true)))
        .collect();
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let ico = out.join("yumu.ico");
    std::fs::write(&ico, encode_ico(&images)).expect("write yumu.ico");
    // A bare name, not an absolute path, so a non-ASCII OUT_DIR cannot trip a
    // resource compiler that reads the script in a legacy code page.
    // embed-resource puts OUT_DIR on every compiler's search path.
    let rc = out.join("yumu.rc");
    std::fs::write(&rc, "1 ICON \"yumu.ico\"\n").expect("write yumu.rc");
    embed_resource::compile(&rc, embed_resource::NONE)
        .manifest_required()
        .expect("embed the app icon in the executable");
}

/// An .ico of 32-bit images. Each image is a BMP without its file header,
/// which is the form Windows has accepted since the first icon resources.
fn encode_ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut file = Vec::new();
    file.extend_from_slice(&0u16.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut blobs = Vec::with_capacity(images.len());
    let mut offset = 6 + images.len() * 16;
    for (side, rgba) in images {
        let bmp = ico_dib(*side, rgba);
        let dim = if *side >= 256 { 0 } else { *side as u8 };
        file.push(dim);
        file.push(dim);
        file.push(0);
        file.push(0);
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        file.extend_from_slice(&(bmp.len() as u32).to_le_bytes());
        file.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += bmp.len();
        blobs.push(bmp);
    }
    for blob in blobs {
        file.extend_from_slice(&blob);
    }
    file
}

/// BITMAPINFOHEADER plus bottom-up BGRA pixels and the 1-bit mask Windows
/// still stores beside 32-bit icons. The mask is empty: the alpha channel
/// already says which pixels are clear.
fn ico_dib(side: u32, rgba: &[u8]) -> Vec<u8> {
    let xor_bytes = side * side * 4;
    let mask_stride = side.div_ceil(32) * 4;
    let mask_bytes = mask_stride * side;
    let mut dib = Vec::with_capacity(40 + xor_bytes as usize + mask_bytes as usize);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&side.to_le_bytes());
    dib.extend_from_slice(&(side * 2).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&(xor_bytes + mask_bytes).to_le_bytes());
    for _ in 0..4 {
        dib.extend_from_slice(&0u32.to_le_bytes());
    }
    for y in (0..side).rev() {
        for x in 0..side {
            let index = ((y * side + x) * 4) as usize;
            dib.extend_from_slice(&[
                rgba[index + 2],
                rgba[index + 1],
                rgba[index],
                rgba[index + 3],
            ]);
        }
    }
    dib.resize(dib.len() + mask_bytes as usize, 0);
    dib
}
