//! Boot-time wallpaper decoding — the fix for Stage 3's "wallpaper never
//! renders" gap.
//!
//! # Root cause (confirmed live, nested niri, Stage "post-3" diagnostic)
//!
//! Stage 3 handed `iced::widget::image::Handle::from_path(path)` straight to
//! the `image()` widget and left decoding to iced's own renderer. That is
//! fine in a normal windowed app, which redraws continuously (every cursor
//! move, every animation frame) — but it silently fails on a **static**
//! surface like this one, for a reason specific to `iced_wgpu` 0.14's raster
//! pipeline (confirmed by reading `iced_wgpu-0.14.0/src/image/cache.rs`,
//! not guessed):
//!
//! 1. `Handle::Path`/`Handle::Bytes` are decoded **off-thread**: the first
//!    time the renderer sees the handle it kicks off a background
//!    `Worker::load(handle)` and draws *nothing* for that frame — see
//!    `load_image`'s `else if !pending.contains_key(...) { worker.load(handle) }`
//!    branch (the comment right above it — `Handle::Rgba` gets an early
//!    `Memory::load(handle)` call inline, tagged "since it's very cheap" —
//!    is the tell that `Path`/`Bytes` are deliberately treated as
//!    expensive-and-async).
//! 2. Even once decoded, the GPU texture upload itself
//!    (`Cache::upload_raster`) is *also* asynchronous whenever the decoded
//!    RGBA buffer is 2 MiB or larger (`const MAX_SYNC_SIZE: usize = 2 *
//!    1024 * 1024`) — true for essentially any real wallpaper (a modest
//!    1920×1080 RGBA buffer alone is ~8 MiB). That path, too, returns
//!    `None` for the current frame and finishes the upload on a worker
//!    thread, picked up by a later frame's `receive()` call.
//! 3. A normal iced app has a "later frame" arriving within milliseconds
//!    (the windowing backend keeps requesting frames). This crate's lock
//!    surface does not: `iced_sessionlock` only requests a redraw when a
//!    widget's `RedrawRequest` asks for one, and this crate's only
//!    recurring one is the clock's *minute-aligned* tick
//!    (`modules::clock`). So the asynchronous decode-and-upload above can
//!    sit completed-but-never-composited for up to a minute, and Stage 3's
//!    live tests (which restarted the nested compositor between short
//!    attempts, per that stage's own "prefer a fresh nested niri instance"
//!    gotcha) never ran long enough to see it resolve itself.
//!
//! # The fix (and what it does and doesn't close)
//!
//! Do the *decode* ourselves, at boot, and hand the renderer a
//! `Handle::from_rgba` instead of `Handle::from_path`. This is not just
//! "moves the CPU work earlier" — per point 1 above, `Handle::Rgba` is the
//! one handle variant `iced_wgpu`'s own cache treats as cheap enough to
//! resolve **synchronously**, skipping the background-worker decode step
//! entirely. Confirmed live (nested niri, a real 5000×3333 wallpaper,
//! screenshots — see `.claude/handoffs/handoff_stage_3.md`'s addendum and
//! `main.rs`'s module doc comment's "Post-Stage-3" section for the full
//! account): this alone turns Stage 3's "never renders" into "renders
//! reliably, every time" — a real fix, not a guess.
//!
//! It does **not** by itself close point 2 (the GPU upload staying async
//! for buffers ≥ 2 MiB, true of essentially any real wallpaper): the first
//! frame after lock-up can still show ink while that upload finishes in the
//! background, and — since this crate's only recurring redraw trigger
//! before Stage 4 is the clock's minute tick — the wallpaper's first
//! appearance can lag up to ~60 seconds behind the lock surface itself.
//! Two follow-up fixes for *that* gap were tried live and **both failed to
//! help** (`iced_sessionlock`'s `unconditional-rendering` feature, and an
//! explicit `iced::widget::image::allocate` `Task` from boot) — see
//! `main.rs`'s doc comment for why, in detail. Neither is used here as a
//! result: this module ships the decode-only fix, which is a large,
//! honest improvement over Stage 3 and keeps the crate's actual contract
//! ("ink fallback ... never an error state") intact either way, since ink
//! is indistinguishable from "no wallpaper configured."
//!
//! # Why this lives in its own module
//!
//! `main.rs`'s `Lockscreen::boot` calls [`load`] once, before the
//! `iced_sessionlock::application` runtime exists — same "read once at
//! startup, never touch it again" shape as `config::LockscreenConfig::load`.
//! Keeping the decode logic here (rather than inline in `main.rs`, where
//! Stage 3 originally put it) makes it unit-testable without dragging in
//! `iced_sessionlock`/Wayland at all: [`decode`] and
//! [`handle_from_dynamic_image`] take plain bytes/`DynamicImage`, no
//! filesystem, no renderer.
//!
//! # Fallback contract (binding — Architecture, PLAN.md)
//!
//! Every failure mode here — unreadable file, undecodable bytes, a decoded
//! image with a zero width or height — returns `None` and logs one
//! line (`config::warn`) explaining why, exactly like Stage 3's original
//! `load_wallpaper`. `None` reaching `main.rs`'s `Lockscreen::wallpaper`
//! field means "draw ink instead," the same fallback for every failure
//! mode; `view()` does not need to (and must not) distinguish them. A
//! locker must always come up — see `CLAUDE.md`'s panic-surface rule — so
//! nothing here panics, unwraps, or expects on a path fed by a config file
//! or a file on disk (both are attacker- and typo-controlled).
//!
//! # Boot-time cost (a deliberate trade-off, not an oversight)
//!
//! Decoding a full-resolution wallpaper (disk read + JPEG/PNG/WebP decode +
//! an RGBA copy) happens synchronously on the calling thread, before
//! `Lockscreen::boot` returns and therefore before the lock surface is
//! requested at all. For a typical desktop wallpaper (a few MB, one to a
//! few thousand pixels per side) this is comfortably sub-100ms even on
//! modest hardware — but a very large source image (e.g. an
//! unusually high-resolution panorama) would add that decode time directly
//! to "how long until the screen locks," since niri does not consider the
//! session locked until this process's first lock surface appears. That is
//! judged an acceptable trade-off here: a slightly slower lock beats a
//! wallpaper that never renders, and it only affects the moment of
//! locking, never staying locked. If this ever becomes a real problem, the
//! fix is to decode on a background thread and swap the wallpaper in after
//! the ink-only lock surface is already up, not to reach back for
//! `Handle::from_path`.

// # Stage 7 (H-1, `docs/REVIEW-v0.1.md`): the boot-time cost above is no
// longer paid before the compositor is asked to lock
//
// The "Boot-time cost" section above was written when `main.rs`'s
// `Lockscreen::boot` called [`load`] directly, synchronously, and returned.
// Stage 6's security review traced `iced_sessionlock`'s own source
// (`iced_program-0.14.0/src/lib.rs`, `iced_sessionlock-0.19.1/src/
// multi_window.rs`, `sessionlockev-0.19.1/src/lib.rs`) and found that
// `boot()` runs *before* the `ext_session_lock_manager_v1.lock` request is
// even sent — so every millisecond `boot` spent decoding a wallpaper was a
// millisecond the real desktop stayed fully visible and interactive, not
// just a millisecond of "the lock surface is late". For a `contrib/
// session/` before-sleep hook racing a real suspend, that was the whole
// exposure window (H-1's full write-up has the concrete race).
//
// The fix is [`load_task`]: `boot()` now constructs `Lockscreen` with
// `wallpaper: None` (this module's own "not loaded yet" fallback, already
// correct) and returns an `iced::Task` built from this function instead of
// calling [`load`] inline — see `main.rs`'s Stage 7 doc section for the
// `Task` wiring. The compositor's lock request goes out first; the
// wallpaper fills in via `Message::WallpaperLoaded` whenever the decode
// finishes, exactly like a failed/unset wallpaper always has.
//
// # Post-Stage-7: the decoded-pixel cache ("pre-loading")
//
// Even off the UI thread, every lock used to pay the full source decode —
// for a real wallpaper (Jordan's is a 5000×3333 JPEG) that is the dominant
// share of "how long until the image appears". Both halves of that work
// produce the exact same bytes every time, so [`load`] now caches its
// *output*: after the first successful decode, the finished RGBA pixels are
// written to `$XDG_CACHE_HOME/midgard/lockscreen-wallpaper.rgba` (or
// `~/.cache/midgard/`), and every later lock reads them straight into
// `Handle::from_rgba` — a plain file read, no image codec involved at all.
//
// Two design points worth knowing before touching this:
//
// - **Invalidation is by content key, not by trusting the file.** The
//   cache header stores a hash of (source path, mtime, size); [`load`]
//   recomputes it from the configured wallpaper's metadata each boot and
//   a mismatch — new wallpaper path, edited file — simply misses and
//   re-decodes. One fixed cache file plus an in-header key means a changed
//   wallpaper *replaces* the cache rather than accumulating orphans. The
//   hash is `DefaultHasher` (not guaranteed stable across Rust releases —
//   a toolchain bump may invalidate the cache once; the cost is one silent
//   re-decode, so that trade is taken for the zero-dependency hasher).
// - **The cached image is capped at [`MAX_DIMENSION`] on its longest
//   side.** `ContentFit::Cover` crops/scales at render time anyway, so
//   pixels beyond ~4K density never reach the screen — downscaling once at
//   cache-build time shrinks the cache file, the boot-time read, *and*
//   every subsequent GPU upload (the 5000×3333 source is a 66 MiB RGBA
//   buffer; capped it is ~37 MiB). The cap only ever shrinks (a smaller
//   image passes through untouched).
//
// Every cache failure mode — unreadable, truncated, wrong magic, stale
// key, impossible dimensions — falls through to the full decode path
// ([`decode_cache`] returns `None`, never an error), and a failed cache
// *write* only costs the next lock a re-decode. The fallback contract
// above is unchanged: nothing here panics, and the worst case is still
// just ink.
use std::ffi::OsString;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::SystemTime;

use iced::widget::image::Handle;
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};

/// Cache-format magic + version, the first 8 bytes of the cache file. Bump
/// the trailing digit if the header layout below ever changes, or if the same
/// source would now give different pixels — old files then fail the magic
/// check and re-decode, instead of being misread. The key alone cannot tell:
/// it only sees the source file. `2`: the orientation tag is followed.
const CACHE_MAGIC: &[u8; 8] = b"SAOLAWP2";

/// Header layout: magic (8) + key hash (u64 LE) + width (u32 LE) + height
/// (u32 LE), then exactly `width * height * 4` RGBA bytes.
const CACHE_HEADER_LEN: usize = 24;

/// The longest side the cached wallpaper is downscaled to — see the cache
/// section of the module doc comment. 3840 matches a 4K output; Jordan's
/// panel is 2560 physical pixels wide, so this cap is quality-neutral
/// there with headroom for a denser future monitor.
const MAX_DIMENSION: u32 = 3840;

/// Loads and decodes the wallpaper at `path`, boot-time, into an RGBA
/// [`Handle`] — see the module doc comment for why `Handle::from_rgba`
/// specifically (not `Handle::from_path`) is the fix, and why every error
/// path here degrades to `None` rather than propagating a `Result`: there
/// is no caller above `main.rs`'s `Lockscreen::boot` that could do anything
/// with an `Err` except turn it into the same ink fallback, so `None` *is*
/// this function's error type.
pub fn load(path: &Path) -> Option<Handle> {
    load_from(path, cache_file())
}

/// [`load`] with the cache file's path passed in, so that a test can use a
/// scratch file instead of the user's cache.
fn load_from(path: &Path, cache_path: Option<PathBuf>) -> Option<Handle> {
    // Metadata first, not the file contents: on a cache hit the source
    // image's bytes are never read at all — its (path, mtime, size) key is
    // all that's needed to know the cache is still current.
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(err) => {
            crate::config::warn(format_args!(
                "wallpaper {} is not readable ({err}) — falling back to the plain background",
                path.display()
            ));
            return None;
        }
    };
    // Only a regular file is ever opened. Reading a named pipe waits for a
    // writer that may never come, and `/dev/zero` never ends.
    if !metadata.is_file() {
        crate::config::warn(format_args!(
            "wallpaper {} is not a file — falling back to the plain background",
            path.display()
        ));
        return None;
    }

    // The fast path: previously decoded pixels, read straight off disk.
    // Either `Option` being `None` (no resolvable cache dir, no usable
    // mtime) just means "this machine can't cache" — the decode below
    // still works, it's only slower.
    let key = cache_key(path, &metadata);
    if let (Some(cache_path), Some(key)) = (&cache_path, key) {
        if let Ok(bytes) = std::fs::read(cache_path) {
            if let Some((width, height, pixels)) = decode_cache(bytes, key) {
                return Some(Handle::from_rgba(width, height, pixels));
            }
        }
    }

    // The slow path: full decode, downscale to the cap, then remember the
    // result for next time.
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            crate::config::warn(format_args!(
                "wallpaper {} is not readable ({err}) — falling back to the plain background",
                path.display()
            ));
            return None;
        }
    };

    let Some(image) = open_upright(&bytes) else {
        crate::config::warn(format_args!(
            "wallpaper {} could not be decoded as an image — falling back to the plain background",
            path.display()
        ));
        return None;
    };

    let rgba = scale_to_cap(image, MAX_DIMENSION).into_rgba8();
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        crate::config::warn(format_args!(
            "wallpaper {} decoded to an empty image — falling back to the plain background",
            path.display()
        ));
        return None;
    }
    let pixels = rgba.into_raw();

    if let (Some(cache_path), Some(key)) = (cache_path, key) {
        write_cache(&cache_path, &encode_cache(key, width, height, &pixels));
    }

    Some(Handle::from_rgba(width, height, pixels))
}

/// The cache's freshness key: a hash of the source's path, mtime, and byte
/// size — the same three things `make` would look at. `None` when the
/// filesystem can't produce an mtime (some exotic mounts), which just
/// disables caching rather than failing the load. See the module doc
/// comment on why `DefaultHasher` is acceptable here.
fn cache_key(path: &Path, metadata: &std::fs::Metadata) -> Option<u64> {
    let modified = metadata.modified().ok()?;
    let nanos = modified
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    nanos.hash(&mut hasher);
    metadata.len().hash(&mut hasher);
    Some(hasher.finish())
}

/// Where the decoded-pixel cache lives: the resolved cache **directory**
/// joined with a fixed file name. `$XDG_CACHE_HOME/midgard`, else
/// `~/.cache/midgard` (no `$MIDGARD_CONFIG_DIR` rung: that var names where to
/// *read* configuration, and pointing machine-generated cache bytes at it
/// would be a category mistake). A cache left in the old `saola` folder is
/// neither read nor removed.
fn cache_file() -> Option<PathBuf> {
    cache_dir_from(std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("HOME"))
        .map(|dir| dir.join("lockscreen-wallpaper.rgba"))
}

/// The testable core of [`cache_file`], same shape (and same
/// empty-means-unset rule) as `config::old_config_dir`. The env vars are plain
/// arguments so that precedence is testable without changing the process's
/// environment.
fn cache_dir_from(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    if let Some(xdg) = xdg {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("midgard"));
        }
    }
    home.filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".cache/midgard"))
}

/// Serializes decoded pixels into the cache-file byte layout (see
/// [`CACHE_HEADER_LEN`]). Pure, so the roundtrip is unit-testable without
/// touching a filesystem.
fn encode_cache(key: u64, width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(CACHE_HEADER_LEN + pixels.len());
    bytes.extend_from_slice(CACHE_MAGIC);
    bytes.extend_from_slice(&key.to_le_bytes());
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(pixels);
    bytes
}

/// Validates and unpacks a cache file's bytes: `None` for anything that
/// isn't a well-formed, current cache — wrong magic (old format), stale
/// `expected_key` (wallpaper changed), zero dimensions, or a byte count
/// that doesn't match `width × height × 4` (truncated write). All of them
/// mean "re-decode", never an error. Takes `bytes` by value so the pixel
/// payload can reuse the read buffer's allocation (`drain`) instead of
/// copying ~40 MiB.
fn decode_cache(mut bytes: Vec<u8>, expected_key: u64) -> Option<(u32, u32, Vec<u8>)> {
    let header = bytes.get(..CACHE_HEADER_LEN)?;
    if &header[..8] != CACHE_MAGIC {
        return None;
    }
    let key = u64::from_le_bytes(header[8..16].try_into().ok()?);
    if key != expected_key {
        return None;
    }
    let width = u32::from_le_bytes(header[16..20].try_into().ok()?);
    let height = u32::from_le_bytes(header[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if bytes.len() - CACHE_HEADER_LEN != expected_len {
        return None;
    }
    bytes.drain(..CACHE_HEADER_LEN);
    Some((width, height, bytes))
}

/// Best-effort cache write: temp file + rename so a crash mid-write can
/// never leave a half-length file at the real path (the length check in
/// [`decode_cache`] would catch one anyway — this just avoids paying a
/// wasted read of a file that can't validate). Failure costs the next
/// lock a re-decode, nothing more, so it's logged and swallowed.
fn write_cache(path: &Path, bytes: &[u8]) {
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("rgba.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(err) = result {
        crate::config::warn(format_args!(
            "could not write the wallpaper cache {} ({err}) — the next lock will decode from scratch again",
            path.display()
        ));
    }
}

/// Downscales `image` so its longest side is at most `cap`, preserving
/// aspect ratio; anything already within the cap passes through untouched
/// (this function never upscales). `CatmullRom` rather than `Lanczos3`:
/// visually equivalent at these mild ratios, meaningfully cheaper on a
/// one-time cache build; rather than `Triangle`: this output is the
/// permanent cached copy, so it's worth the better filter once.
fn scale_to_cap(image: DynamicImage, cap: u32) -> DynamicImage {
    if image.width() <= cap && image.height() <= cap {
        return image;
    }
    image.resize(cap, cap, image::imageops::FilterType::CatmullRom)
}

/// Runs [`load`] off the UI thread, for `main.rs`'s `Lockscreen::boot` to
/// hand to `iced::Task::perform` — see this module's doc comment's Stage 7
/// section for why the decode must not run inline in `boot` any more.
///
/// Teaching note: this is a plain OS thread that answers over a oneshot
/// channel, **not** tokio's `spawn_blocking` (which `auth.rs` uses for PAM).
/// When the app exits, the tokio runtime waits for everything on its blocking
/// pool, so a read that hangs (an image on a dead network mount) would hold
/// the process open after the unlock. Nobody waits for a plain thread. If it
/// cannot be started, or panics, the sender is dropped and the answer is
/// `None`: the plain background.
pub fn load_task(path: PathBuf) -> Pin<Box<dyn Future<Output = Option<Handle>> + Send>> {
    Box::pin(async move {
        let (tx, rx) = tokio::sync::oneshot::channel();
        // `Builder::spawn` returns an error where `thread::spawn` would panic.
        let started = std::thread::Builder::new()
            .name("wallpaper".into())
            .spawn(move || {
                let _ = tx.send(load(&path));
            });
        if let Err(err) = started {
            crate::config::warn(format_args!(
                "cannot load the wallpaper ({err}) — falling back to the plain background"
            ));
        }
        rx.await.unwrap_or(None)
    })
}

/// The testable core of [`load`]: decodes raw file bytes (any format the
/// `image` crate's default codecs handle — jpg/png/webp/gif/bmp/... — this
/// crate deliberately does not restrict the format list, since the
/// codecs are already compiled into the binary via iced's own `image`
/// feature; see `Cargo.toml`'s comment on the `image` dependency) into an
/// RGBA [`Handle`], or `None` on any decode failure. Split out from [`load`]
/// so the "garbage bytes" unit test below doesn't need a real file on disk.
///
/// `pub(crate)` since Stage 4: `modules::reveal::resolve_avatar` hands this
/// function to `midgard::avatar::Avatar::resolve` as its decoder (the
/// design-system crate has no `image` dependency and must not grow one)
/// rather than re-deriving one, because the
/// `Handle::from_rgba` choice documented above (the one handle variant
/// `iced_wgpu`'s cache resolves synchronously) matters for the avatar too —
/// it appears the instant the user interacts, where a frame's delay would
/// read as a flash.
pub(crate) fn decode(bytes: &[u8]) -> Option<Handle> {
    handle_from_dynamic_image(open_upright(bytes)?)
}

/// Decodes `bytes` and turns the image the way its orientation tag (Exif)
/// says. Cameras store a photo as the sensor saw it and only note how it was
/// held. A tag that is missing or cannot be read leaves the image as it is;
/// only a failure to decode the image itself gives `None`.
///
/// This is `image::load_from_memory` taken apart, because the tag can only be
/// asked of the decoder, before the decoder is used up. It keeps that
/// function's default memory limit. A quarter turn needs a second buffer as
/// large as the first, for as long as the turn takes.
fn open_upright(bytes: &[u8]) -> Option<DynamicImage> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format();
    let mut decoder = reader.into_decoder().ok()?;
    let mut limits = Limits::default();
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;

    let orientation = orientation_of(format, bytes, &mut decoder);
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    Some(image)
}

/// The orientation that the file asks for, `NoTransforms` when it asks for
/// none or cannot be read.
///
/// `decoder.orientation()` is not safe for every format: it may allocate a
/// size that the file only claims, and a refused allocation ends the process.
/// So only the two decoders that were checked are asked (`image` 0.25.10):
///
/// - JPEG and PNG copy bytes that were already read, so never more than the
///   file holds.
/// - WebP (`image-webp` 0.2.4) allocates the Exif chunk's declared size, up to
///   4 GiB, before reading it. The chunk is found here instead.
/// - TIFF (`tiff` 0.11.3) reserves room for the declared number of values, up
///   to the memory limit. A TIFF file has the layout of an Exif block, so the
///   tag is read from the file itself.
/// - The other formats have no orientation in `image`.
///
/// Check this list again when the `image` crate is updated.
fn orientation_of(
    format: Option<ImageFormat>,
    bytes: &[u8],
    decoder: &mut impl ImageDecoder,
) -> Orientation {
    let found = match format {
        Some(ImageFormat::Jpeg | ImageFormat::Png) => decoder.orientation().ok(),
        Some(ImageFormat::WebP) => webp_exif(bytes).and_then(Orientation::from_exif_chunk),
        Some(ImageFormat::Tiff) => Orientation::from_exif_chunk(bytes),
        _ => None,
    };
    found.unwrap_or(Orientation::NoTransforms)
}

/// The Exif chunk of a WebP file, as a slice of `bytes`: `None` when there is
/// none, or when a chunk claims to be longer than what is left of the file.
///
/// A WebP file is `RIFF`, a size, `WEBP`, then chunks: a four-letter name, the
/// length as 4 bytes, the content, and one padding byte after an odd length.
fn webp_exif(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    let mut rest = bytes.get(12..)?;
    loop {
        let name = rest.get(..4)?;
        let length = u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?);
        let length = usize::try_from(length).ok()?;
        let content = rest.get(8..)?;
        if name == b"EXIF" {
            return content.get(..length);
        }
        rest = content.get(length.checked_add(length % 2)?..)?;
    }
}

/// Converts an already-decoded [`DynamicImage`] into an RGBA [`Handle`],
/// rejecting a zero-width or zero-height result. Split out from [`decode`]
/// purely so the zero-dimension fallback can be unit-tested by constructing
/// a `DynamicImage` directly, without depending on whether any real codec
/// in the `image` crate actually produces a 0×0 result in practice (most
/// refuse to encode one, which would make that path untestable through
/// [`decode`] alone).
fn handle_from_dynamic_image(image: DynamicImage) -> Option<Handle> {
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();

    if width == 0 || height == 0 {
        return None;
    }

    Some(Handle::from_rgba(width, height, rgba.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    /// A tiny (2×2) valid PNG, built in memory with the same `image` crate
    /// we're testing the decode side of — no fixture file committed to the
    /// repo, per this task's "no giant binaries committed" instruction.
    fn tiny_png_bytes() -> Vec<u8> {
        let pixels = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        let mut bytes = Vec::new();
        DynamicImage::ImageRgba8(pixels)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encoding a 2x2 RGBA buffer as PNG cannot fail");
        bytes
    }

    /// The happy path: valid, small PNG bytes decode to a `Some` handle.
    /// `Handle` has no public accessor for width/height/format (and no
    /// `Debug`/`PartialEq` — see the Stage 3 handoff's gotchas section), so
    /// `is_some()` is as far as this test can assert without reaching into
    /// iced internals; the live nested-niri screenshot is what actually
    /// proves pixels land on screen (see the Stage 3 handoff addendum).
    #[test]
    fn valid_png_decodes_to_a_handle() {
        assert!(decode(&tiny_png_bytes()).is_some());
    }

    /// Bytes that aren't any recognized image format degrade to `None`,
    /// not a panic — the "undecodable" case from this task's brief.
    #[test]
    fn garbage_bytes_fail_to_decode() {
        assert!(decode(b"not an image, just some bytes").is_none());
    }

    /// A `DynamicImage` that decoded but has a zero dimension (this task's
    /// third explicit failure mode) is rejected rather than handed to
    /// `Handle::from_rgba`, which would otherwise build a handle iced's own
    /// raster pipeline treats as `raster::Error::Empty` deeper in its
    /// pipeline (see `iced_tiny_skia`'s `Cache::allocate`) — reject it here
    /// instead, where this crate can log why.
    #[test]
    fn zero_dimension_image_is_rejected() {
        let empty = DynamicImage::ImageRgba8(image::RgbaImage::new(0, 0));
        assert!(handle_from_dynamic_image(empty).is_none());
    }

    /// A path that doesn't exist at all falls back to `None` — the
    /// "unreadable" case from this task's brief, exercised through the
    /// real filesystem (unlike the two decode tests above) since that's
    /// the one thing [`load`] adds over [`decode`].
    #[test]
    fn missing_file_falls_back_to_none() {
        let path = std::env::temp_dir().join("gleipnir-test-wallpaper-definitely-missing.png");
        std::fs::remove_file(&path).ok();

        assert!(load(&path).is_none());
    }

    /// A named pipe never ends and `/dev/zero` never stops: neither may be
    /// read. The config file can name either.
    #[test]
    fn a_path_that_is_not_a_regular_file_is_not_read() {
        let path =
            std::env::temp_dir().join(format!("gleipnir-wallpaper-pipe-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let (sender, receiver) = std::sync::mpsc::channel();
        let read = path.clone();
        std::thread::spawn(move || sender.send(load(&read).is_none()));
        let refused = receiver.recv_timeout(std::time::Duration::from_secs(2));

        // Let a reader that is stuck on the pipe finish: opening it for
        // reading and writing never blocks, and closing it ends the file.
        let _ = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(refused, Ok(true));
    }

    /// The runtime waits for its blocking pool when the app exits, so a read
    /// that hangs there would hold the exit up after the unlock. The pool here
    /// is full: the load has to finish without it.
    #[test]
    fn loading_does_not_use_the_runtimes_blocking_pool() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("a runtime");
        let (release, busy) = std::sync::mpsc::channel::<()>();
        runtime.spawn_blocking(move || busy.recv());

        let path = std::env::temp_dir().join("gleipnir-test-wallpaper-definitely-missing.png");
        let (sender, receiver) = std::sync::mpsc::channel();
        let task = load_task(path);
        std::thread::scope(|scope| {
            scope.spawn(|| sender.send(runtime.block_on(task).is_none()));
            let done = receiver.recv_timeout(std::time::Duration::from_secs(2));
            // Free the pool, so that the scope can end either way.
            drop(release);
            assert_eq!(done, Ok(true));
        });
    }

    /// The cache roundtrip: what `encode_cache` writes, `decode_cache`
    /// reads back byte-identically under the same key.
    #[test]
    fn cache_roundtrips() {
        let pixels = vec![1u8, 2, 3, 4, 5, 6, 7, 8]; // 2×1 RGBA
        let encoded = encode_cache(42, 2, 1, &pixels);

        assert_eq!(decode_cache(encoded, 42), Some((2, 1, pixels)));
    }

    /// A stale key — the wallpaper file changed since the cache was
    /// written — misses rather than serving the old pixels.
    #[test]
    fn cache_with_wrong_key_misses() {
        let encoded = encode_cache(42, 1, 1, &[0, 0, 0, 255]);
        assert_eq!(decode_cache(encoded, 43), None);
    }

    /// Garbage or old-format bytes (wrong magic) miss instead of being
    /// misread as pixels.
    #[test]
    fn cache_with_wrong_magic_misses() {
        let mut encoded = encode_cache(42, 1, 1, &[0, 0, 0, 255]);
        encoded[0] = b'X';
        assert_eq!(decode_cache(encoded, 42), None);
    }

    /// A truncated payload — the length no longer matches width × height
    /// × 4 — misses; this is the crash-mid-write case `write_cache`'s
    /// rename already guards against, validated independently here.
    #[test]
    fn truncated_cache_misses() {
        let mut encoded = encode_cache(42, 1, 1, &[0, 0, 0, 255]);
        encoded.pop();
        assert_eq!(decode_cache(encoded, 42), None);
    }

    /// The app can exit part way through a write, which leaves a partial
    /// temporary file. It is not at the path the cache is read from, and the
    /// next write replaces it.
    #[test]
    fn a_partial_temporary_cache_file_is_never_read_and_is_replaced() {
        let dir =
            std::env::temp_dir().join(format!("gleipnir-wallpaper-tmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the scratch dir");
        let cache = dir.join("lockscreen-wallpaper.rgba");
        let tmp = cache.with_extension("rgba.tmp");
        let whole = encode_cache(42, 1, 1, &[1, 2, 3, 255]);
        // Longer than the next write, so that a write that did not truncate
        // would leave some of it behind.
        std::fs::write(&tmp, vec![7u8; whole.len() * 2]).expect("write the partial file");
        assert!(!cache.exists());

        write_cache(&cache, &whole);

        let written = std::fs::read(&cache).expect("read the cache");
        let tmp_left = tmp.exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(decode_cache(written, 42), Some((1, 1, vec![1, 2, 3, 255])));
        assert!(!tmp_left);
    }

    /// A file shorter than the header itself misses without panicking.
    #[test]
    fn undersized_cache_misses() {
        assert_eq!(decode_cache(vec![1, 2, 3], 42), None);
    }

    /// A header claiming zero dimensions misses — same reject rule as
    /// [`handle_from_dynamic_image`]'s, applied to the cache path.
    #[test]
    fn zero_dimension_cache_misses() {
        let encoded = encode_cache(42, 0, 0, &[]);
        assert_eq!(decode_cache(encoded, 42), None);
    }

    /// An oversized image is downscaled to the cap on its longest side,
    /// preserving aspect ratio.
    #[test]
    fn oversized_image_is_scaled_to_cap() {
        let big = DynamicImage::ImageRgba8(image::RgbaImage::new(100, 50));
        let scaled = scale_to_cap(big, 50);
        assert_eq!((scaled.width(), scaled.height()), (50, 25));
    }

    /// An image already within the cap passes through untouched — the cap
    /// never upscales.
    #[test]
    fn small_image_is_not_upscaled() {
        let small = DynamicImage::ImageRgba8(image::RgbaImage::new(30, 20));
        let scaled = scale_to_cap(small, 50);
        assert_eq!((scaled.width(), scaled.height()), (30, 20));
    }

    /// `$XDG_CACHE_HOME/midgard` wins over `~/.cache/midgard`, and an empty
    /// env var falls through — the same empty-means-unset rule as
    /// `config::old_config_dir`, tested the same injected-argument way.
    #[test]
    fn cache_dir_prefers_xdg_and_treats_empty_as_unset() {
        assert_eq!(
            cache_dir_from(Some("/xdg".into()), Some("/home/jordan".into())),
            Some(PathBuf::from("/xdg/midgard"))
        );
        assert_eq!(
            cache_dir_from(Some("".into()), Some("/home/jordan".into())),
            Some(PathBuf::from("/home/jordan/.cache/midgard"))
        );
        assert_eq!(cache_dir_from(None, None), None);
    }

    /// A 3×2 image in which every pixel is different: the red channel is the
    /// column and the green channel the row, so a corner says where it came
    /// from.
    fn marked_image() -> DynamicImage {
        DynamicImage::ImageRgba8(image::RgbaImage::from_fn(3, 2, |x, y| {
            image::Rgba([x as u8 * 100, y as u8 * 100, 0, 255])
        }))
    }

    /// The smallest Exif block that holds only an orientation tag.
    fn exif_orientation(value: u16) -> Vec<u8> {
        let mut exif = b"II*\0".to_vec();
        exif.extend_from_slice(&8u32.to_le_bytes()); // where the entries start
        exif.extend_from_slice(&1u16.to_le_bytes()); // one entry
        exif.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation
        exif.extend_from_slice(&3u16.to_le_bytes()); // type SHORT
        exif.extend_from_slice(&1u32.to_le_bytes()); // one value
        exif.extend_from_slice(&value.to_le_bytes());
        exif.extend_from_slice(&[0; 6]); // padding, then no next block
        exif
    }

    fn png_with_exif(image: &DynamicImage, exif: Vec<u8>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::png::PngEncoder::new(&mut bytes);
        encoder.set_exif_metadata(exif).expect("PNG holds Exif");
        image.write_with_encoder(encoder).expect("encode a PNG");
        bytes
    }

    /// Width, height and the top-left pixel.
    type Corner = (u32, u32, [u8; 4]);

    fn corner(handle: Option<Handle>) -> Corner {
        match handle {
            Some(Handle::Rgba {
                width,
                height,
                pixels,
                ..
            }) => (width, height, [pixels[0], pixels[1], pixels[2], pixels[3]]),
            _ => panic!("expected decoded RGBA pixels"),
        }
    }

    /// Every orientation this crate's tests cover, with the size and the
    /// top-left pixel that [`marked_image`] must have afterwards.
    fn cases() -> [(&'static str, Vec<u8>, Corner); 6] {
        [
            (
                "mirrored, sides swapped (7)",
                exif_orientation(7),
                (2, 3, [200, 100, 0, 255]),
            ),
            (
                "90 degrees (6)",
                exif_orientation(6),
                (2, 3, [0, 100, 0, 255]),
            ),
            (
                "270 degrees (8)",
                exif_orientation(8),
                (2, 3, [200, 0, 0, 255]),
            ),
            (
                "180 degrees (3)",
                exif_orientation(3),
                (3, 2, [200, 100, 0, 255]),
            ),
            (
                "a value outside 1 to 8",
                exif_orientation(9),
                (3, 2, [0, 0, 0, 255]),
            ),
            (
                "an unreadable tag",
                b"not Exif at all".to_vec(),
                (3, 2, [0, 0, 0, 255]),
            ),
        ]
    }

    /// The user's picture is decoded by [`decode`], which follows the tag.
    #[test]
    fn a_picture_follows_its_orientation_tag() {
        for (name, exif, expected) in cases() {
            let bytes = png_with_exif(&marked_image(), exif);
            assert_eq!(corner(decode(&bytes)), expected, "{name}");
        }
    }

    #[test]
    fn a_picture_with_no_orientation_tag_is_left_as_it_is() {
        let mut bytes = Vec::new();
        marked_image()
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encode a PNG");
        assert_eq!(corner(decode(&bytes)), (3, 2, [0, 0, 0, 255]));
    }

    /// Cameras write JPEG, which carries the tag in its own segment. The
    /// stored image is red on the left and blue on the right; a quarter turn
    /// clockwise puts the red at the top. The halves are much wider than a
    /// JPEG block, so compression does not mix the two where they are read.
    #[test]
    fn a_jpeg_follows_its_orientation_tag() {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_fn(64, 32, |x, _| {
            image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] })
        }));
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        encoder
            .set_exif_metadata(exif_orientation(6))
            .expect("JPEG holds Exif");
        image.write_with_encoder(encoder).expect("encode a JPEG");

        let turned = open_upright(&bytes).expect("decode").into_rgb8();
        assert_eq!(turned.dimensions(), (32, 64));
        let (top, bottom) = (turned.get_pixel(16, 8), turned.get_pixel(16, 56));
        assert!(top[0] > 200 && top[2] < 50, "top is {top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 50, "bottom is {bottom:?}");
    }

    /// [`marked_image`] as a lossless WebP with an Exif chunk.
    fn webp_with_exif(exif: Vec<u8>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut bytes);
        encoder.set_exif_metadata(exif).expect("WebP holds Exif");
        marked_image()
            .write_with_encoder(encoder)
            .expect("encode a WebP");
        bytes
    }

    /// Overwrites the size that the WebP's Exif chunk claims to have.
    fn claim_exif_size(webp: &mut [u8], size: u32) {
        let at = webp
            .windows(4)
            .position(|name| name == b"EXIF")
            .expect("an Exif chunk");
        webp[at + 4..at + 8].copy_from_slice(&size.to_le_bytes());
    }

    #[test]
    fn a_webp_follows_its_orientation_tag() {
        let bytes = webp_with_exif(exif_orientation(6));
        assert_eq!(corner(decode(&bytes)), (2, 3, [0, 100, 0, 255]));
    }

    /// The `image` crate's WebP decoder allocates whatever size the chunk
    /// claims, before it finds that the file is shorter. A refused allocation
    /// ends the process, and the user's picture is decoded before the lock. So
    /// the chunk is only ever a slice of the bytes that are there. This checks
    /// that function itself: with memory overcommit the large allocation
    /// usually succeeds, so decoding alone would not show it.
    #[test]
    fn a_webp_exif_chunk_that_claims_more_than_the_file_holds_is_ignored() {
        let exif = exif_orientation(6);
        let mut bytes = webp_with_exif(exif.clone());
        assert_eq!(webp_exif(&bytes), Some(&exif[..]));

        for size in [u32::MAX, u32::MAX - 1, exif.len() as u32 + 100] {
            claim_exif_size(&mut bytes, size);
            assert_eq!(webp_exif(&bytes), None, "{size}");
            // The image itself is whole, so it shows, unturned.
            assert_eq!(corner(decode(&bytes)), (3, 2, [0, 0, 0, 255]), "{size}");
        }
    }

    /// Cut short anywhere, a WebP gives no Exif chunk or the whole one.
    #[test]
    fn a_truncated_webp_does_not_give_a_partial_exif_chunk() {
        let exif = exif_orientation(6);
        let bytes = webp_with_exif(exif.clone());
        for end in 0..bytes.len() {
            let found = webp_exif(&bytes[..end]);
            assert!(found.is_none() || found == Some(&exif[..]), "{end}");
        }
    }

    /// A 3×2 grey TIFF, each pixel different, with an orientation entry that
    /// claims to hold `count` values.
    fn tiff_with_orientation(value: u32, count: u32) -> Vec<u8> {
        const SHORT: u16 = 3;
        const LONG: u16 = 4;
        let entries: [(u16, u16, u32, u32); 10] = [
            (256, SHORT, 1, 3), // width
            (257, SHORT, 1, 2), // height
            (258, SHORT, 1, 8), // bits per sample
            (259, SHORT, 1, 1), // no compression
            (262, SHORT, 1, 1), // grey, black is zero
            (273, LONG, 1, 8),  // where the pixels are
            (274, SHORT, count, value),
            (277, SHORT, 1, 1), // samples per pixel
            (278, SHORT, 1, 2), // rows in the strip
            (279, LONG, 1, 6),  // bytes in the strip
        ];
        let mut bytes = b"II*\0".to_vec();
        bytes.extend_from_slice(&14u32.to_le_bytes()); // where the entries start
        bytes.extend_from_slice(&[10, 20, 30, 40, 50, 60]);
        bytes.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in entries {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&kind.to_le_bytes());
            bytes.extend_from_slice(&count.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&[0; 4]); // no next block
        bytes
    }

    #[test]
    fn a_tiff_follows_its_orientation_tag() {
        let turned = corner(decode(&tiff_with_orientation(6, 1)));
        assert_eq!(turned, (2, 3, [40, 40, 40, 255]));
    }

    /// The `tiff` crate reserves room for as many values as an entry claims,
    /// up to the decode limit. The entry is read here without doing that.
    #[test]
    fn a_tiff_orientation_that_claims_many_values_is_ignored() {
        let unturned = corner(decode(&tiff_with_orientation(8, 10_000_000)));
        assert_eq!(unturned, (3, 2, [10, 10, 10, 255]));
    }

    /// A scratch folder for one test, empty at the start.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("gleipnir-wallpaper-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the scratch dir");
        dir
    }

    /// The wallpaper follows the tag, both when it is decoded and when the
    /// next lock reads it back from the cache.
    #[test]
    fn the_wallpaper_follows_its_orientation_tag() {
        let dir = scratch("orientation");
        for (name, exif, expected) in cases() {
            let source = dir.join("wallpaper.png");
            let cache = dir.join("cache.rgba");
            let _ = std::fs::remove_file(&cache);
            std::fs::write(&source, png_with_exif(&marked_image(), exif)).expect("write");

            let decoded = corner(load_from(&source, Some(cache.clone())));
            let cached = corner(load_from(&source, Some(cache)));
            assert_eq!((decoded, cached), (expected, expected), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The cap applies to the turned image.
    #[test]
    fn a_turned_wallpaper_is_scaled_to_the_cap() {
        let dir = scratch("turned-cap");
        let source = dir.join("wallpaper.png");
        let wide = DynamicImage::ImageRgba8(image::RgbaImage::new(MAX_DIMENSION * 2, 4));
        std::fs::write(&source, png_with_exif(&wide, exif_orientation(6))).expect("write");

        let (width, height, _) = corner(load_from(&source, None));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((width, height), (2, MAX_DIMENSION));
    }

    /// Releases before the tag was followed wrote their cache with the magic
    /// `SAOLAWP1`, and the source file has not changed since, so its key still
    /// matches. Those pixels may be the wrong way up: they are not shown.
    #[test]
    fn a_cache_from_before_the_turn_is_not_shown() {
        let dir = scratch("old-cache");
        let source = dir.join("wallpaper.png");
        let cache = dir.join("cache.rgba");
        std::fs::write(&source, png_with_exif(&marked_image(), exif_orientation(6)))
            .expect("write");
        let metadata = std::fs::metadata(&source).expect("metadata");
        let key = cache_key(&source, &metadata).expect("a key");

        let mut old = b"SAOLAWP1".to_vec();
        old.extend_from_slice(&key.to_le_bytes());
        old.extend_from_slice(&3u32.to_le_bytes());
        old.extend_from_slice(&2u32.to_le_bytes());
        old.extend_from_slice(&[9; 3 * 2 * 4]);
        std::fs::write(&cache, old).expect("write the old cache");

        let shown = corner(load_from(&source, Some(cache)));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(shown, (2, 3, [0, 100, 0, 255]));
    }
}
