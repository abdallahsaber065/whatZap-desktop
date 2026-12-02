//! Releases egui's per-URI image caches for images that leave the screen.
//!
//! egui caches the bytes, the decoded pixels, and the GPU texture of every URI
//! it has loaded. It only ever evicts the textures of `.svg` files, so left
//! alone a session that scrolls through photos holds every one of them for
//! good. Each draw site registers its URI here, and [`sweep`] forgets the ones
//! that fall out of the resident window.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::task::Poll;

/// Maximum pixel side for any static raster texture uploaded to OpenGL.
/// Caps VRAM/RAM usage for multi-megapixel photos while staying well under
/// every desktop GPU's `GL_MAX_TEXTURE_SIZE`.
const MAX_TEXTURE_SIDE: usize = 2048;

/// Decodes static raster image bytes and downscales when either side exceeds
/// `max_side`, preventing OpenGL `max_texture_side` panics and multi-hundred-MB
/// uncompressed texture uploads for large photos.
pub(crate) fn decode_bounded_image_bytes(
    bytes: &[u8],
    max_side: u32,
) -> Result<egui::ColorImage, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = image::Limits::no_limits();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|error| error.to_string())?;
    let bound = max_side.max(1);
    let bounded = if decoded.width() > bound || decoded.height() > bound {
        decoded.thumbnail(bound, bound)
    } else {
        decoded
    };
    let rgba = bounded.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(
        size,
        rgba.as_raw(),
    ))
}

fn uri_extension_is(uri: &str, ext: &str) -> bool {
    let without_query = uri.split('?').next().unwrap_or(uri);
    std::path::Path::new(without_query)
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(ext))
}

type DecodedEntry = Poll<Result<Arc<egui::ColorImage>, String>>;

/// Static raster [`egui::load::ImageLoader`] that bounds decoded dimensions to
/// the GPU's `max_texture_side` (and at most [`MAX_TEXTURE_SIDE`]). Installed
/// after `egui_extras::install_image_loaders` so it runs before
/// `ImageCrateLoader` while deferring SVGs, GIFs, and animated WebPs to their
/// dedicated loaders.
#[derive(Default)]
struct BoundedImageLoader {
    cache: Arc<Mutex<HashMap<String, DecodedEntry>>>,
}

impl BoundedImageLoader {
    const ID: &'static str = "zapfast::image_cache::BoundedImageLoader";
}

impl egui::load::ImageLoader for BoundedImageLoader {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(
        &self,
        ctx: &egui::Context,
        uri: &str,
        _size_hint: egui::load::SizeHint,
    ) -> egui::load::ImageLoadResult {
        use egui::load::{BytesPoll, ImagePoll, LoadError};

        if uri.contains('#') || uri_extension_is(uri, "svg") || uri_extension_is(uri, "gif") {
            return Err(LoadError::NotSupported);
        }

        if let Some(entry) = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(uri)
            .cloned()
        {
            return match entry {
                Poll::Ready(Ok(image)) => Ok(ImagePoll::Ready { image }),
                Poll::Ready(Err(err)) => Err(LoadError::Loading(err)),
                Poll::Pending => Ok(ImagePoll::Pending { size: None }),
            };
        }

        match ctx.try_load_bytes(uri) {
            Ok(BytesPoll::Pending { size }) => Ok(ImagePoll::Pending { size }),
            Ok(BytesPoll::Ready { bytes, mime, .. }) => {
                if mime
                    .as_deref()
                    .is_some_and(|value| value.contains("svg") || value.contains("gif"))
                {
                    return Err(LoadError::NotSupported);
                }
                if (mime.as_deref().is_some_and(|value| value.contains("webp"))
                    || uri_extension_is(uri, "webp"))
                    && crate::animation::webp_moves(&bytes)
                {
                    return Err(LoadError::NotSupported);
                }

                let max_side = ctx
                    .input(|input| input.max_texture_side)
                    .clamp(256, MAX_TEXTURE_SIDE) as u32;
                let uri_owned = uri.to_owned();
                {
                    let mut cache = self
                        .cache
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(existing) = cache.get(uri).cloned() {
                        return match existing {
                            Poll::Ready(Ok(image)) => Ok(ImagePoll::Ready { image }),
                            Poll::Ready(Err(err)) => Err(LoadError::Loading(err)),
                            Poll::Pending => Ok(ImagePoll::Pending { size: None }),
                        };
                    }
                    cache.insert(uri_owned.clone(), Poll::Pending);
                }

                let ctx_clone = ctx.clone();
                let cache = Arc::clone(&self.cache);
                let _ = std::thread::Builder::new()
                    .name("zapfast-image-decode".into())
                    .spawn(move || {
                        let result = decode_bounded_image_bytes(&bytes, max_side).map(Arc::new);
                        let repaint = {
                            let mut guard = cache
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if let std::collections::hash_map::Entry::Occupied(mut entry) =
                                guard.entry(uri_owned)
                            {
                                *entry.get_mut() = Poll::Ready(result);
                                true
                            } else {
                                false
                            }
                        };
                        if repaint {
                            ctx_clone.request_repaint();
                        }
                    });
                Ok(ImagePoll::Pending { size: None })
            }
            Err(err) => Err(err),
        }
    }

    fn forget(&self, uri: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(uri);
    }

    fn forget_all(&self) {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|entry| match entry {
                Poll::Ready(Ok(image)) => image.pixels.len() * std::mem::size_of::<egui::Color32>(),
                Poll::Ready(Err(err)) => err.len(),
                Poll::Pending => 0,
            })
            .sum()
    }

    fn has_pending(&self) -> bool {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .any(Poll::is_pending)
    }
}

/// Installs [`BoundedImageLoader`] so static raster images are always bounded
/// to `max_texture_side` before GPU upload.
pub fn install_bounded_image_loader(ctx: &egui::Context) {
    if !ctx.is_loader_installed(BoundedImageLoader::ID) {
        ctx.add_image_loader(Arc::new(BoundedImageLoader::default()));
    }
}

/// Image URIs kept resident. Anything the current frame drew is always kept,
/// so this only bounds what has scrolled away.
const RESIDENT: usize = 96;

struct Entry {
    /// Frame the image was last drawn on.
    frame: u64,
    /// Whether its bytes are registered with egui's byte loader. egui drops
    /// them once the texture is uploaded, so this is what says a later draw
    /// has to register them again.
    registered: bool,
}

#[derive(Clone, Default)]
struct Registry(Arc<Mutex<HashMap<String, Entry>>>);

fn registry(ctx: &egui::Context) -> Registry {
    ctx.data_mut(|data| {
        data.get_temp_mut_or_default::<Registry>(egui::Id::unique("image-cache"))
            .clone()
    })
}

/// Registers `bytes` under `uri`, and marks the image as drawn this frame.
///
/// Re-registers them after [`sweep`] has forgotten the image, or after egui
/// has dropped them once the texture was uploaded.
pub fn include(ctx: &egui::Context, uri: &str, bytes: &[u8]) {
    let frame = ctx.cumulative_frame_nr();
    let registry = registry(ctx);
    let mut entries = registry.0.lock().unwrap_or_else(|p| p.into_inner());
    let fresh = match entries.get_mut(uri) {
        Some(entry) => {
            entry.frame = frame;
            !std::mem::replace(&mut entry.registered, true)
        }
        None => {
            entries.insert(
                uri.to_owned(),
                Entry {
                    frame,
                    registered: true,
                },
            );
            true
        }
    };
    drop(entries);
    if fresh {
        ctx.include_bytes(uri.to_owned(), bytes.to_vec());
    }
}

/// Marks an image URI as drawn this frame.
pub fn touch(ctx: &egui::Context, uri: &str) {
    let frame = ctx.cumulative_frame_nr();
    let registry = registry(ctx);
    let mut entries = registry.0.lock().unwrap_or_else(|p| p.into_inner());
    match entries.get_mut(uri) {
        Some(entry) => entry.frame = frame,
        None => {
            entries.insert(
                uri.to_owned(),
                Entry {
                    frame,
                    registered: false,
                },
            );
        }
    }
}

/// Forgets one image now rather than once it falls out of the resident
/// window: the info panel frees its thumbnails when it closes. A later draw
/// registers the bytes again.
pub fn forget(ctx: &egui::Context, uri: &str) {
    let registry = registry(ctx);
    registry
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(uri);
    ctx.forget_image(uri);
}

/// Forgets the images that have not been drawn for the longest.
///
/// Images the current frame drew are never forgotten, so a frame that shows
/// more than `RESIDENT` images does not reload them on the next one.
pub fn sweep(ctx: &egui::Context) {
    let frame = ctx.cumulative_frame_nr();
    let stale: Vec<String> = {
        let registry = registry(ctx);
        let mut entries = registry.0.lock().unwrap_or_else(|p| p.into_inner());
        let over = entries.len().saturating_sub(RESIDENT);
        if over == 0 {
            return;
        }
        let mut idle: Vec<(u64, String)> = entries
            .iter()
            .filter(|(_, entry)| entry.frame < frame)
            .map(|(uri, entry)| (entry.frame, uri.clone()))
            .collect();
        idle.sort_unstable();
        idle.truncate(over);
        for (_, uri) in &idle {
            entries.remove(uri);
        }
        idle.into_iter().map(|(_, uri)| uri).collect()
    };
    for uri in stale {
        ctx.forget_image(&uri);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        ctx
    }

    /// Advances the frame counter the way a repaint would.
    fn frame(ctx: &egui::Context) {
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
    }

    fn registered(ctx: &egui::Context, uri: &str) -> bool {
        ctx.try_load_bytes(uri).is_ok()
    }

    fn uri(index: usize) -> String {
        format!("bytes://test-{index:04}")
    }

    /// Answers in the same frame, so a test can watch a texture being
    /// allocated without waiting on a decoding thread.
    struct ReadyLoader;

    impl egui::load::ImageLoader for ReadyLoader {
        fn id(&self) -> &str {
            "zapfast::image_cache::tests::ReadyLoader"
        }

        fn load(
            &self,
            _ctx: &egui::Context,
            _uri: &str,
            _size_hint: egui::load::SizeHint,
        ) -> egui::load::ImageLoadResult {
            Ok(egui::load::ImagePoll::Ready {
                image: std::sync::Arc::new(egui::ColorImage::example()),
            })
        }

        fn forget(&self, _uri: &str) {}

        fn forget_all(&self) {}

        fn byte_size(&self) -> usize {
            0
        }
    }

    /// Draws `shown` and then sweeps, the way a frame of the app does.
    fn draw(ctx: &egui::Context, shown: &[String]) -> egui::FullOutput {
        ctx.run_ui(egui::RawInput::default(), |ui| {
            for uri in shown {
                ui.add(egui::Image::from_uri(uri.clone()));
            }
            sweep(ui.ctx());
        })
    }

    fn allocated(ctx: &egui::Context) -> usize {
        let manager = ctx.tex_manager();
        manager.read().num_allocated()
    }

    #[test]
    fn a_forgotten_image_is_released_and_registers_again_when_drawn() {
        let ctx = context();
        include(&ctx, &uri(1), b"image bytes");
        assert!(registered(&ctx, &uri(1)));
        forget(&ctx, &uri(1));
        assert!(
            !registered(&ctx, &uri(1)),
            "forgotten at once, not swept later"
        );
        include(&ctx, &uri(1), b"image bytes");
        assert!(registered(&ctx, &uri(1)), "a later draw registers it again");
    }

    #[test]
    fn images_the_current_frame_drew_are_never_released() {
        let ctx = context();
        let total = RESIDENT + 40;
        for index in 0..total {
            include(&ctx, &uri(index), b"image bytes");
        }
        // A frame that shows more images than the window holds must not drop
        // the ones it is showing right now.
        sweep(&ctx);
        for index in 0..total {
            assert!(registered(&ctx, &uri(index)), "{} was released", uri(index));
        }
    }

    #[test]
    fn images_that_scroll_away_are_released() {
        let ctx = context();
        let total = RESIDENT + 40;
        for index in 0..total {
            include(&ctx, &uri(index), b"image bytes");
        }
        frame(&ctx);
        sweep(&ctx);
        let kept = (0..total)
            .filter(|index| registered(&ctx, &uri(*index)))
            .count();
        assert_eq!(kept, RESIDENT, "the window should hold exactly its budget");
    }

    #[test]
    fn a_released_image_is_registered_again_when_it_comes_back() {
        let ctx = context();
        for index in 0..RESIDENT + 40 {
            include(&ctx, &uri(index), b"image bytes");
        }
        frame(&ctx);
        sweep(&ctx);
        // The oldest URI lost its bytes. Drawing it again must put them back,
        // because egui has no other way to resolve a `bytes://` image.
        include(&ctx, &uri(0), b"image bytes");
        assert!(registered(&ctx, &uri(0)));
    }

    #[test]
    fn images_that_scroll_away_free_their_texture() {
        let ctx = context();
        ctx.add_image_loader(std::sync::Arc::new(ReadyLoader));
        let uris: Vec<String> = (0..RESIDENT + 8).map(uri).collect();
        for uri in &uris {
            include(&ctx, uri, b"image bytes");
        }
        let mut showing = draw(&ctx, &uris);
        let shown = allocated(&ctx);
        assert!(
            shown >= uris.len(),
            "a drawn image should own a texture, saw {shown} for {} images",
            uris.len()
        );
        showing.textures_delta.clear();

        // Nothing on screen: the images past the window go, and the frame that
        // released them is the one that tells the painter to delete them.
        let mut empty = draw(&ctx, &[]);
        assert_eq!(
            empty.textures_delta.free.len(),
            8,
            "the swept textures should be freed by the painter"
        );
        assert_eq!(allocated(&ctx), shown - 8);
        empty.textures_delta.clear();
    }

    #[test]
    fn decode_bounded_image_bytes_downscales_oversized_photos() {
        let big = image::RgbImage::from_pixel(3000, 1500, image::Rgb([12, 34, 56]));
        let mut encoded = Vec::new();
        image::DynamicImage::ImageRgb8(big)
            .write_to(&mut Cursor::new(&mut encoded), image::ImageFormat::Jpeg)
            .expect("encode jpeg");

        let decoded = decode_bounded_image_bytes(&encoded, 1024).expect("decode bounded");
        assert!(decoded.width() <= 1024 && decoded.height() <= 1024);
        assert_eq!(decoded.size, [1024, 512]);
    }
}
