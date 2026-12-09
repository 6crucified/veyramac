// SPDX-License-Identifier: GPL-3.0-only
//! Store artwork: fetched once per URL on a background thread (memory cache
//! plus an on-disk cache in ~/Library/Caches/Pixel/art), shown with a quiet
//! placeholder until it arrives.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use gpui::*;

use crate::theme::surface_bg;

enum Slot {
    Loading,
    Ready(Arc<Image>, Arc<Vec<u8>>),
    Failed,
}

static CACHE: LazyLock<Mutex<HashMap<String, Slot>>> = LazyLock::new(Default::default);
/// Set by the app: called (from a background thread) when an image arrives.
pub static ON_READY: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

fn disk_path(url: &str) -> std::path::PathBuf {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in url.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::PathBuf::from(home).join("Library/Caches/Pixel/art").join(format!("{h:016x}"))
}

pub fn format_of(b: &[u8]) -> ImageFormat {
    if b.starts_with(&[0x89, b'P', b'N', b'G']) {
        ImageFormat::Png
    } else if b.len() > 12 && &b[8..12] == b"WEBP" {
        ImageFormat::Webp
    } else {
        ImageFormat::Jpeg
    }
}

fn fetch(url: String) {
    std::thread::spawn(move || {
        let path = disk_path(&url);
        let bytes = std::fs::read(&path).ok().or_else(|| {
            let mut r = ureq::get(&url).call().ok()?;
            let b = r.body_mut().with_config().limit(32 << 20).read_to_vec().ok()?;
            let _ = std::fs::create_dir_all(path.parent()?);
            let _ = std::fs::write(&path, &b);
            Some(b)
        });
        let slot = match bytes {
            Some(b) if !b.is_empty() => Slot::Ready(Arc::new(Image::from_bytes(format_of(&b), b.clone())), Arc::new(b)),
            _ => Slot::Failed,
        };
        CACHE.lock().unwrap().insert(url, slot);
        if let Some(f) = &*ON_READY.lock().unwrap() {
            f();
        }
    });
}

/// The image if loaded; starts loading it otherwise.
pub fn get(url: &str) -> Option<Arc<Image>> {
    let mut c = CACHE.lock().unwrap();
    match c.get(url) {
        Some(Slot::Ready(i, _)) => Some(i.clone()),
        Some(_) => None,
        None => {
            c.insert(url.to_string(), Slot::Loading);
            drop(c);
            fetch(url.to_string());
            None
        }
    }
}

/// Raw bytes of a loaded image (palette analysis).
pub fn bytes(url: &str) -> Option<Arc<Vec<u8>>> {
    match CACHE.lock().unwrap().get(url) {
        Some(Slot::Ready(_, b)) => Some(b.clone()),
        _ => None,
    }
}

/// Art filling its box (cropped) or fitted, with a placeholder.
/// `art` with a fixed size in points (no reliance on the parent's size).
/// `fit` scales the image down to fit inside, keeping its aspect ratio and
/// centred (computed here: `ObjectFit::Contain` cropped tall logos).
pub fn sized(url: Option<&str>, fit: bool, w: f32, h: f32) -> AnyElement {
    let Some(i) = url.and_then(get) else { return div().w(px(w)).h(px(h)).into_any_element() };
    let dims = url
        .and_then(bytes)
        .and_then(|b| image::ImageReader::new(std::io::Cursor::new(b.as_slice())).with_guessed_format().ok()?.into_dimensions().ok());
    let (iw, ih) = dims.map(|(a, b)| (a.max(1) as f32, b.max(1) as f32)).unwrap_or((w, h));
    if !fit {
        return img(ImageSource::Image(i)).w(px(w)).h(px(h)).object_fit(ObjectFit::Cover).into_any_element();
    }
    let k = (w / iw).min(h / ih);
    div()
        .w(px(w))
        .h(px(h))
        .flex()
        .items_center()
        .child(img(ImageSource::Image(i)).w(px(iw * k)).h(px(ih * k)).object_fit(ObjectFit::Fill))
        .into_any_element()
}

pub fn art(url: Option<&str>, fit: bool) -> AnyElement {
    match url.and_then(get) {
        Some(i) => img(ImageSource::Image(i))
            .size_full()
            .object_fit(if fit { ObjectFit::Contain } else { ObjectFit::Cover })
            .into_any_element(),
        None => div().size_full().bg(if fit { Rgba { r: 0., g: 0., b: 0., a: 0. } } else { surface_bg() }).into_any_element(),
    }
}
