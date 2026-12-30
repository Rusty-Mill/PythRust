//! Native surface for PythRust.
#![forbid(unsafe_code)]

mod svg;
pub use svg::vector_shape;

use base64::{engine::general_purpose::STANDARD, Engine};
use fontdue::Font;
use minifb::{InputCallback, Key, MouseButton, MouseMode, Window, WindowOptions};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use std::{cell::RefCell, io, path::PathBuf, sync::mpsc};

// A press and release can arrive in one pump. Preserve the original order
// and modifier state instead of sampling keys once at the end of the frame.
struct Keyboard {
    events: mpsc::SyncSender<String>,
    left_shift: bool,
    right_shift: bool,
    ctrl: [bool; 2],
    surrogate: Option<u32>,
    alt_gr: bool,
}

impl InputCallback for Keyboard {
    fn add_char(&mut self, code: u32) {
        if self.ctrl.contains(&true) && !self.alt_gr {
            return;
        }
        if (0xd800..=0xdbff).contains(&code) {
            self.surrogate = Some(code);
            return;
        }
        let code = match (self.surrogate.take(), code) {
            (Some(hi), lo @ 0xdc00..=0xdfff) => 0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00),
            _ => code,
        };
        if let Some(ch) = char::from_u32(code).filter(|c| !c.is_control()) {
            let _ = self.events.try_send(format!("text:{ch}"));
        }
    }

    fn set_key_state(&mut self, key: Key, down: bool) {
        let event = match key {
            Key::LeftShift => {
                self.left_shift = down;
                return;
            }
            Key::RightShift => {
                self.right_shift = down;
                return;
            }
            Key::RightAlt => {
                self.alt_gr = down;
                return;
            }
            Key::LeftCtrl => {
                self.ctrl[0] = down;
                return;
            }
            Key::RightCtrl => {
                self.ctrl[1] = down;
                return;
            }
            _ if !down => return,
            _ if self.ctrl.contains(&true) && !self.alt_gr => format!("Ctrl+{key:?}"),
            Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
                if self.left_shift || self.right_shift =>
            {
                format!("Shift+{key:?}")
            }
            Key::Tab if self.left_shift || self.right_shift => "BackTab".to_owned(),
            Key::Backspace
            | Key::Delete
            | Key::Insert
            | Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::Home
            | Key::End
            | Key::PageUp
            | Key::PageDown
            | Key::Enter
            | Key::Tab
            | Key::Space
            | Key::Escape
            | Key::F1
            | Key::F2
            | Key::F3
            | Key::F4
            | Key::F9
            | Key::F10
            | Key::F11
            | Key::F12
            | Key::F5
            | Key::F6
            | Key::F7
            | Key::F8 => format!("{key:?}"),
            _ => return,
        };
        // Never block the window thread on an input burst.
        let _ = self.events.try_send(event);
    }
}

struct Surface {
    window: Window,
    scale: usize,
    keys: mpsc::Receiver<String>,
    pixels: Vec<u32>,
    saved: Option<(Vec<u32>, usize, usize)>,
    reference: Option<Reference>,
    width: usize,
    height: usize,
    fonts: Vec<Font>,
    mono: Option<Font>,
    faces: HashMap<u8, Option<Font>>,
    down: bool,
    auxiliary: Option<MouseButton>,
    pointer: (i32, i32),
    glyphs: HashMap<(char, u8, u8), (fontdue::Metrics, Vec<u8>)>,
    clipboard: Option<arboard::Clipboard>,
    active: bool,
}

thread_local! {
    static IMAGES: RefCell<Vec<(String, Reference)>> = const { RefCell::new(Vec::new()) };
    static CURRENT: RefCell<Option<Surface>> = const { RefCell::new(None) };
}

fn fonts() -> io::Result<Vec<Font>> {
    #[cfg(windows)]
    let paths = {
        let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()))
            .join("Fonts");
        vec![dir.join("segoeui.ttf"), dir.join("msgothic.ttc")]
    };
    #[cfg(not(windows))]
    let paths = vec![
        PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"),
        PathBuf::from("/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf"),
        PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"),
        PathBuf::from("/usr/share/fonts/google-noto-vf/NotoSans[wght].ttf"),
        PathBuf::from("/usr/share/fonts/google-droid-sans-fonts/DroidSansFallbackFull.ttf"),
    ];
    let fonts: Vec<_> = paths
        .into_iter()
        .filter_map(|p| Font::from_bytes(std::fs::read(p).ok()?, Default::default()).ok())
        .collect();
    if fonts.is_empty() {
        return Err(io::Error::other("no supported system font"));
    }
    Ok(fonts)
}

fn code_font() -> Option<Font> {
    #[cfg(windows)]
    let paths = [PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts/consola.ttf")];
    #[cfg(not(windows))]
    let paths = [
        PathBuf::from("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"),
        PathBuf::from("/usr/share/fonts/adobe-source-code-pro-fonts/SourceCodePro-Regular.otf"),
        PathBuf::from("/usr/share/fonts/truetype/liberation2/LiberationMono-Regular.ttf"),
    ];
    paths
        .into_iter()
        .find_map(|p| Font::from_bytes(std::fs::read(p).ok()?, Default::default()).ok())
}

fn logical_size((w, h): (usize, usize), scale: usize) -> (usize, usize) {
    (w.div_ceil(scale), h.div_ceil(scale))
}

// Match the stretched framebuffer, including odd sizes during a resize.
fn pointer(
    pos: Option<(f32, f32)>,
    physical: (usize, usize),
    logical: (usize, usize),
) -> (i32, i32) {
    match pos {
        Some((x, y)) if physical.0 > 0 && physical.1 > 0 => (
            (x * logical.0 as f32 / physical.0 as f32).floor() as i32,
            (y * logical.1 as f32 / physical.1 as f32).floor() as i32,
        ),
        _ => (-1, -1),
    }
}

pub fn start(title: &str, width: i64, height: i64) -> io::Result<()> {
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) || title.contains('\0') {
        return Err(io::Error::other("invalid window dimensions or title"));
    }
    let (width, height) = (width as usize, height as usize);
    let scale = if std::env::var("PYTHRUST_UI_SCALE").as_deref() == Ok("2") {
        2
    } else {
        1
    };
    let fonts = fonts()?;
    let mut window = Window::new(
        title,
        width * scale,
        height * scale,
        WindowOptions {
            resize: true,
            ..WindowOptions::default()
        },
    )
    .map_err(io::Error::other)?;
    let (events, keys) = mpsc::sync_channel(256);
    window.set_input_callback(Box::new(Keyboard {
        events,
        left_shift: false,
        right_shift: false,
        ctrl: [false; 2],
        surrogate: None,
        alt_gr: false,
    }));
    window.set_target_fps(60);
    CURRENT.set(Some(Surface {
        window,
        scale,
        keys,
        width,
        height,
        fonts,
        mono: code_font(),
        faces: HashMap::new(),
        pixels: vec![0; width * height],
        saved: None,
        reference: None,
        down: false,
        auxiliary: None,
        pointer: (-1, -1),
        active: true,
        glyphs: HashMap::new(),
        clipboard: None,
    }));
    Ok(())
}

pub fn close() {
    IMAGES.with_borrow_mut(Vec::clear);
    CURRENT.set(None);
}

fn draw(f: impl FnOnce(&mut Surface)) {
    CURRENT.with_borrow_mut(|slot| {
        if let Some(surface) = slot.as_mut() {
            f(surface)
        }
    });
}

// One bounded offscreen drawing pass. The window buffer is never presented
// until its original dimensions have been restored.
pub fn begin_canvas(width: i64, height: i64) {
    draw(|s| {
        if s.saved.is_some() {
            return;
        }
        let w = width.clamp(1, 1600) as usize;
        let h = height.clamp(1, 1000) as usize;
        s.saved = Some((
            std::mem::replace(&mut s.pixels, vec![0; w * h]),
            s.width,
            s.height,
        ));
        s.width = w;
        s.height = h;
    });
}

struct Reference {
    pixels: Vec<u32>,
    width: usize,
}

impl Reference {
    fn size(&self) -> String {
        format!("{} x {}", self.width, self.pixels.len() / self.width)
    }

    fn load_png(path: &std::path::Path) -> io::Result<Self> {
        Self::decode_png(&Self::read_png(path)?)
    }

    fn read_png(path: &std::path::Path) -> io::Result<Vec<u8>> {
        use std::io::Read;
        const LIMIT: u64 = 16 << 20;
        let info = path.symlink_metadata()?;
        if !info.is_file() || info.len() > LIMIT {
            return Err(io::Error::other("Choose a regular PNG up to 16 MiB"));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::Error::other("PNG exceeds 16 MiB"));
        }
        Ok(bytes)
    }

    fn decode_png(bytes: &[u8]) -> io::Result<Self> {
        Self::decode_pixels(bytes, false)
    }

    fn decode_pixels(bytes: &[u8], keep_alpha: bool) -> io::Result<Self> {
        let mut decoder =
            png::Decoder::new_with_limits(io::Cursor::new(bytes), png::Limits { bytes: 32 << 20 });
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().map_err(io::Error::other)?;
        let info = reader.info();
        if info.width > 1600 || info.height > 1000 || info.animation_control.is_some() {
            return Err(io::Error::other("Choose a static PNG up to 1600 x 1000"));
        }
        let mut raw = vec![
            0;
            reader
                .output_buffer_size()
                .ok_or_else(|| io::Error::other("Invalid PNG size"))?
        ];
        let frame = reader.next_frame(&mut raw).map_err(io::Error::other)?;
        reader.finish().map_err(io::Error::other)?;
        let mut pixels = Vec::with_capacity(frame.width as usize * frame.height as usize);
        for pixel in raw[..frame.buffer_size()].chunks_exact(frame.color_type.samples()) {
            let (rgb, alpha) = match pixel {
                [gray] => (u32::from(*gray) * 0x010101, 255),
                [gray, a] => (u32::from(*gray) * 0x010101, *a),
                [r, g, b] => (u32::from_be_bytes([0, *r, *g, *b]), 255),
                [r, g, b, a] => (u32::from_be_bytes([0, *r, *g, *b]), *a),
                _ => return Err(io::Error::other("Unsupported PNG format")),
            };
            pixels.push(if keep_alpha {
                rgb | (u32::from(alpha) << 24)
            } else {
                tint_pixel(0xffffff, rgb, alpha.into())
            });
        }
        Ok(Self {
            pixels,
            width: frame.width as usize,
        })
    }

    fn save_png(&self, path: &std::path::Path) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(
            path.parent().unwrap_or_else(|| std::path::Path::new(".")),
        )?;
        self.write_png(file.as_file_mut())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path).map_err(|e| e.error)?;
        Ok(())
    }

    fn write_png(&self, output: impl io::Write) -> io::Result<()> {
        self.write_pixels(output, false)
    }

    fn write_pixels(&self, output: impl io::Write, alpha: bool) -> io::Result<()> {
        let mut encoder = png::Encoder::new(
            output,
            self.width as u32,
            (self.pixels.len() / self.width) as u32,
        );
        encoder.set_color(if alpha {
            png::ColorType::Rgba
        } else {
            png::ColorType::Rgb
        });
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        let mut bytes = Vec::with_capacity(self.pixels.len() * 3);
        for pixel in &self.pixels {
            bytes.extend_from_slice(&pixel.to_be_bytes()[1..]);
            if alpha {
                bytes.push((pixel >> 24) as u8);
            }
        }
        writer.write_image_data(&bytes).map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)
    }

    fn embedded(&self) -> io::Result<String> {
        let mut bytes = Vec::new();
        self.write_png(&mut bytes)?;
        if bytes.len() > 786_432 {
            return Err(io::Error::other(
                "Image too large to embed. Use a linked PNG.",
            ));
        }
        Ok(STANDARD.encode(bytes))
    }
}

fn png_path(path: &str) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return Err(io::Error::other("Choose a .png filename"));
    }
    Ok(path)
}

// Validate the comment payload without decompressing any pixels on document open.
fn embedded_bytes(data: &str) -> io::Result<Vec<u8>> {
    if data.len() <= 1_048_576 {
        if let Ok(bytes) = STANDARD.decode(data) {
            if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.ends_with(b"IEND\xaeB\x60\x82") {
                return Ok(bytes);
            }
        }
    }
    Err(io::Error::other("Invalid embedded PNG"))
}

pub fn image_svg(path: &str) -> io::Result<String> {
    svg::load(path)
}

pub fn image_png(path: &str) -> io::Result<String> {
    let image = Reference::decode_pixels(&Reference::read_png(&png_path(path)?)?, true)?;
    let mut encoded = Vec::new();
    image.write_pixels(&mut encoded, true)?;
    if encoded.len() > 786_432 {
        return Err(io::Error::other(
            "Image too large for a design. Use a smaller PNG.",
        ));
    }
    Ok(format!(
        "{}|{}|{}",
        image.width,
        image.pixels.len() / image.width,
        STANDARD.encode(encoded)
    ))
}

// Keep a bounded cache of decoded RGBA layers. A render never opens a file.
fn with_image(data: &str, paint: impl FnOnce(&Reference)) -> bool {
    cached_image(data, None, paint)
}

fn cached_image(
    data: &str,
    target: Option<(i64, i64, i64)>,
    paint: impl FnOnce(&Reference),
) -> bool {
    let key = match target {
        Some((w, h, fit)) => std::borrow::Cow::Owned(format!(":{w}:{h}:{fit}:{data}")),
        None => std::borrow::Cow::Borrowed(data),
    };
    if target.is_none() && data.starts_with(':') {
        return false;
    }
    IMAGES.with_borrow_mut(|cache| {
        if let Some(i) = cache.iter().position(|(name, _)| name == &key) {
            let hit = cache.remove(i);
            cache.push(hit);
        } else {
            let decoded = match data.strip_prefix("svg:") {
                Some(payload) => svg::render(payload, target),
                None => {
                    embedded_bytes(data).and_then(|bytes| Reference::decode_pixels(&bytes, true))
                }
            };
            let Ok(image) = decoded else {
                return false;
            };
            if cache.len() == 8 {
                cache.remove(0);
            }
            cache.push((key.into_owned(), image));
        }
        paint(&cache.last().unwrap().1);
        true
    })
}

pub fn image_size(data: &str) -> String {
    let mut size = String::new();
    with_image(data, |src| {
        size = format!("{},{}", src.width, src.pixels.len() / src.width);
    });
    size
}

// Source-pixel coordinates. An empty result signals a malformed rectangle or image.
pub fn crop_png(data: &str, region: &str) -> String {
    if region.len() > 19 {
        return String::new();
    }
    let mut parts = region.split(',').map(|n| n.parse::<usize>().ok());
    let (Some(Some(x)), Some(Some(y)), Some(Some(w)), Some(Some(h)), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return String::new();
    };
    let mut result = String::new();
    with_image(data, |src| {
        if w == 0
            || h == 0
            || x.saturating_add(w) > src.width
            || y.saturating_add(h) > src.pixels.len() / src.width
        {
            return;
        }
        let mut pixels = Vec::with_capacity(w * h);
        for row in src.pixels.chunks_exact(src.width).skip(y).take(h) {
            pixels.extend_from_slice(&row[x..x + w]);
        }
        let mut encoded = Vec::new();
        if (Reference { width: w, pixels })
            .write_pixels(&mut encoded, true)
            .is_ok()
            && encoded.len() <= 786_432
        {
            result = STANDARD.encode(encoded);
        }
    });
    result
}

pub fn valid_image(data: &str) -> bool {
    with_image(data, |_| {})
}

impl Reference {
    fn paint_image(&self, pixels: &mut [u32], stride: usize, bounds: [i64; 4], fit: i64) {
        let [x, y, w, h] = bounds;
        if !(1..=1600).contains(&w) || !(1..=1000).contains(&h) {
            return;
        }
        let sw = self.width as i64;
        let sh = (self.pixels.len() / self.width) as i64;
        let (dw, dh) = if fit == 2 {
            (w, h)
        } else if (w * sh <= h * sw) == (fit == 0) {
            (w, ((w * sh + sw / 2) / sw).max(1))
        } else {
            (((h * sw + sh / 2) / sh).max(1), h)
        };
        let ox = (w - dw).div_euclid(2);
        let oy = (h - dh).div_euclid(2);
        for dy in y.max(0)..y.saturating_add(h).min((pixels.len() / stride) as i64) {
            let v = dy - y - oy;
            if !(0..dh).contains(&v) {
                continue;
            }
            let sy = (2 * v + 1) * sh / (2 * dh);
            for dx in x.max(0)..x.saturating_add(w).min(stride as i64) {
                let u = dx - x - ox;
                if !(0..dw).contains(&u) {
                    continue;
                }
                let sx = (2 * u + 1) * sw / (2 * dw);
                let src = self.pixels[(sy * sw + sx) as usize];
                let dst = &mut pixels[dy as usize * stride + dx as usize];
                *dst = tint_pixel(*dst, src, src >> 24);
            }
        }
    }
}

pub fn image(x: i64, y: i64, w: i64, h: i64, fit: i64, data: &str) {
    draw(|s| {
        let target = data.starts_with("svg:").then_some((w, h, fit));
        cached_image(data, target, |src| {
            src.paint_image(&mut s.pixels, s.width, [x, y, w, h], fit)
        });
    });
}

#[test]
fn image_modes_clip_and_preserve_transparency() {
    let image = Reference {
        width: 2,
        pixels: vec![0x80ff0000, 0xff00ff00],
    };
    let mut encoded = Vec::new();
    image.write_pixels(&mut encoded, true).unwrap();
    let data = STANDARD.encode(encoded);
    assert!(valid_image(&data));
    assert!(!valid_image("bad"));
    assert_eq!(image_size(&data), "2,1");
    for invalid in ["0,0,0,1", "1,0,2,1", "0,1,1,1", "-1,0,1,1", "0,0,1,1,9"] {
        assert!(crop_png(&data, invalid).is_empty());
    }
    for (rect, expected) in [("0,0,1,1", 0x80ff0000), ("1,0,1,1", 0xff00ff00)] {
        let cropped = crop_png(&data, rect);
        assert_eq!(image_size(&cropped), "1,1");
        assert!(with_image(&cropped, |part| assert_eq!(
            part.pixels,
            [expected]
        )));
    }
    with_image(&data, |src| {
        let mut frame = [0x0000ff; 9];
        src.paint_image(&mut frame, 3, [0, 0, 2, 3], 0);
        assert_eq!(
            frame,
            [255, 255, 255, 0x80007f, 0x00ff00, 255, 255, 255, 255]
        );
        src.paint_image(&mut frame, 3, [0, 0, 1, 2], 1);
        assert_eq!(frame[0], 0x00ff00);
        src.paint_image(&mut frame, 3, [-1, 0, 2, 3], 2);
        assert_eq!(frame[6], 0x00ff00);
        assert_eq!(frame[7], 255);
    });
}

pub fn valid_snapshot(data: &str) -> bool {
    embedded_bytes(data).is_ok()
}

pub fn snapshot_data() -> io::Result<String> {
    CURRENT.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|s| s.reference.as_ref())
            .ok_or_else(|| io::Error::other("Capture a snapshot first"))?
            .embedded()
    })
}

pub fn restore_snapshot(data: &str) -> io::Result<String> {
    let image = Reference::decode_png(&embedded_bytes(data)?)?;
    let size = image.size();
    CURRENT.with_borrow_mut(|slot| {
        let s = slot
            .as_mut()
            .ok_or_else(|| io::Error::other("Open a window first"))?;
        s.reference = Some(image);
        Ok(size)
    })
}

#[test]
fn embedded_reference_is_portable_and_bounded() {
    let image = Reference {
        width: 2,
        pixels: vec![0, 0xffffff, 0x123456, 0x456789],
    };
    let data = image.embedded().unwrap();
    assert!(valid_snapshot(&data));
    let decoded = Reference::decode_png(&embedded_bytes(&data).unwrap()).unwrap();
    assert_eq!(decoded.pixels, image.pixels);
    assert_eq!(decoded.size(), "2 x 2");
    assert!(!valid_snapshot(&format!("{data}\n")));
    assert!(!valid_snapshot(&STANDARD.encode(b"not a png")));
    assert!(!valid_snapshot(&"a".repeat(1_048_577)));
}

pub fn snapshot_png(path: &str, load: bool) -> io::Result<String> {
    let path = png_path(path)?;
    CURRENT.with_borrow_mut(|slot| {
        let s = slot
            .as_mut()
            .ok_or_else(|| io::Error::other("Open a window first"))?;
        if load {
            let image = Reference::load_png(&path)?;
            let size = image.size();
            s.reference = Some(image);
            Ok(size)
        } else {
            let image = s
                .reference
                .as_ref()
                .ok_or_else(|| io::Error::other("Capture a snapshot first"))?;
            image.save_png(&path)?;
            Ok(image.size())
        }
    })
}

// Restore the window even if comparison or file output fails.
pub fn export_canvas(
    path: &str,
    mode: i64,
    amount: i64,
    x: i64,
    y: i64,
    scale: i64,
) -> io::Result<()> {
    CURRENT.with_borrow_mut(|slot| {
        let s = slot
            .as_mut()
            .ok_or_else(|| io::Error::other("Open a window first"))?;
        let (pixels, w, h) = s
            .saved
            .take()
            .ok_or_else(|| io::Error::other("Draw a canvas first"))?;
        let mut image = Reference {
            pixels: std::mem::replace(&mut s.pixels, pixels),
            width: std::mem::replace(&mut s.width, w),
        };
        s.height = h;
        if mode != 0 {
            if !(1..=3).contains(&mode) {
                return Err(io::Error::other("Invalid comparison mode"));
            }
            s.reference
                .as_ref()
                .ok_or_else(|| io::Error::other("Capture a snapshot first"))?
                .compare(&mut image.pixels, image.width, mode, amount, (x, y, scale));
        }
        image.save_png(&png_path(path)?)
    })
}

#[test]
fn png_reference_flattens_transparency_and_limits_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rgba.png");
    let write = |width, bytes: &[u8]| {
        let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), width, 1);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(bytes).unwrap();
        writer.finish().unwrap();
    };
    write(3, &[0, 0, 0, 0, 0, 0, 0, 128, 255, 0, 0, 255]);
    assert_eq!(
        Reference::load_png(&path).unwrap().pixels,
        [0xffffff, 0x7f7f7f, 0xff0000]
    );
    write(1601, &[0; 1601 * 4]);
    assert!(Reference::load_png(&path).is_err());
}

#[test]
fn png_reference_roundtrip_and_no_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.png");
    let mut original = Reference {
        pixels: vec![0x123456, 0xff0000, 0x0000ff, 0xffffff],
        width: 2,
    };
    original.save_png(&path).unwrap();
    let saved = Reference::load_png(&path).unwrap();
    assert_eq!(saved.size(), "2 x 2");
    assert_eq!(saved.pixels, original.pixels);
    original.pixels.fill(0);
    assert!(original.save_png(&path).is_err());
    assert_eq!(Reference::load_png(&path).unwrap().pixels, saved.pixels);
    assert!(png_path("test.pyr").is_err());
    std::fs::write(&path, b"broken").unwrap();
    assert!(Reference::load_png(&path).is_err());
}

// Finish a logical canvas without presenting it. One bounded reference per window.
pub fn snapshot(clear: bool) {
    draw(|s| {
        if clear {
            s.reference = None;
        } else if let Some((pixels, w, h)) = s.saved.take() {
            s.reference = Some(Reference {
                pixels: std::mem::replace(&mut s.pixels, pixels),
                width: std::mem::replace(&mut s.width, w),
            });
            s.height = h;
        }
    });
}

impl Reference {
    fn compare(
        &self,
        live: &mut [u32],
        width: usize,
        mode: i64,
        amount: i64,
        (left, top, scale): (i64, i64, i64),
    ) -> i64 {
        let scale = scale.clamp(1, 400) as usize;
        let height = self.pixels.len() / self.width;
        let sw = (self.width * scale / 100).max(1);
        let sh = (height * scale / 100).max(1);
        // Start with the union before subtracting overlap. Off-board reference
        // pixels still count even though the exported image clips them.
        let mut changed = sw * sh;
        let opacity = (amount.clamp(0, 100) * 255 + 50) as u32 / 100;
        let split = width * amount.clamp(0, 100) as usize / 100;
        for (i, color) in live.iter_mut().enumerate() {
            let x = i % width;
            let col = (x as i64).saturating_sub(left) as usize;
            let row = ((i / width) as i64).saturating_sub(top) as usize;
            let old = if col < sw && row < sh {
                changed -= 1;
                let sx = (2 * col + 1) * self.width / (2 * sw);
                let sy = (2 * row + 1) * height / (2 * sh);
                Some(&self.pixels[sy * self.width + sx])
            } else {
                None
            };
            let differs = old != Some(color);
            changed += usize::from(differs);
            match mode {
                1 => *color = tint_pixel(*color, old.copied().unwrap_or(*color), opacity),
                2 if x < split => *color = old.copied().unwrap_or(*color),
                2 if x == split && split > 0 => *color = 0x147768,
                3 if differs => {
                    // Keep small color shifts pale so text and edges remain legible.
                    let strength = old.map_or(255, |before| {
                        let delta = |shift: u32| {
                            ((before >> shift) & 255).abs_diff((*color >> shift) & 255)
                        };
                        delta(0).max(delta(8)).max(delta(16))
                    });
                    *color = tint_pixel(0xffffff, 0xe22262, 64 + strength * 191 / 255);
                }
                3 => *color = tint_pixel(*color, 0xffffff, 140),
                _ => {}
            }
        }
        changed as i64
    }
}

pub fn compare_canvas(mode: i64, amount: i64, x: i64, y: i64, scale: i64) -> i64 {
    let mut count = -1;
    draw(|s| {
        if let (Some(_), Some(reference)) = (&s.saved, &s.reference) {
            count = reference.compare(&mut s.pixels, s.width, mode, amount, (x, y, scale));
        }
    });
    count
}

#[test]
fn reference_alignment_scales_clips_and_counts_both_edges() {
    let image = Reference {
        pixels: vec![1, 2, 3, 4],
        width: 2,
    };
    let mut live = [0, 3, 0, 0];
    assert_eq!(image.compare(&mut live, 2, 1, 100, (1, -1, 100)), 6);
    assert_eq!(live, [0, 3, 0, 0]);
    assert_eq!(image.compare(&mut live, 2, 2, 100, (-1, 0, 100)), 6);
    assert_eq!(live, [2, 3, 4, 0]);
    let mut scaled = [1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4];
    assert_eq!(image.compare(&mut scaled, 4, 3, 50, (0, 0, 200)), 0);
    assert_eq!(image.compare(&mut [4], 1, 1, 50, (0, 0, 50)), 0);
    assert_eq!(image.compare(&mut [4], 1, 1, 50, (i64::MIN, 0, 100)), 5);
}

#[test]
fn reference_compares_logical_pixels_across_resizes() {
    let baseline = Reference {
        pixels: vec![0, 0xffffff, 0xff0000, 0],
        width: 2,
    };
    let mut live = [0, 0, 0];
    assert_eq!(baseline.compare(&mut live, 3, 3, 50, (0, 0, 100)), 4);
    assert_eq!(live, [0x8c8c8c, 0xe22262, 0xe22262]);
    let mut narrow = [0, 0];
    assert_eq!(baseline.compare(&mut narrow, 1, 1, 50, (0, 0, 100)), 3);
    assert_eq!(narrow, [0, 0x800000]);
    let mut split = [1, 2, 3, 4];
    assert_eq!(baseline.compare(&mut split, 4, 2, 50, (0, 0, 100)), 6);
    assert_eq!(split, [0, 0xffffff, 0x147768, 4]);
    assert_eq!(
        baseline.compare(&mut baseline.pixels.clone(), 2, 3, 50, (0, 0, 100)),
        0
    );
}

pub fn end_canvas(x: i64, y: i64, percent: i64) {
    draw(|s| {
        let Some((pixels, w, h)) = s.saved.take() else {
            return;
        };
        let src = std::mem::replace(&mut s.pixels, pixels);
        let sw = std::mem::replace(&mut s.width, w);
        let sh = std::mem::replace(&mut s.height, h);
        let zoom = percent.clamp(1, 400) as usize;
        let right = x.saturating_add((sw * zoom / 100) as i64).min(w as i64);
        let bottom = y.saturating_add((sh * zoom / 100) as i64).min(h as i64);
        for dy in y.max(0)..bottom {
            for dx in x.max(0)..right {
                s.pixels[dy as usize * w + dx as usize] =
                    sample(&src, sw, (dx - x) as usize, (dy - y) as usize, zoom);
            }
        }
    });
}

// Average a complete source footprint so fine lines survive a small preview.
fn sample(src: &[u32], stride: usize, x: usize, y: usize, z: usize) -> u32 {
    if z >= 100 {
        return src[(y * 100 / z) * stride + x * 100 / z];
    }
    let (mut r, mut g, mut b, mut n) = (0, 0, 0, 0);
    for j in y * 100 / z..(y + 1) * 100 / z {
        for i in x * 100 / z..(x + 1) * 100 / z {
            let c = src[j * stride + i];
            r += (c >> 16) & 255;
            g += (c >> 8) & 255;
            b += c & 255;
            n += 1;
        }
    }
    ((r / n) << 16) | ((g / n) << 8) | (b / n)
}

#[test]
fn canvas_averages_pixels_at_fractional_zoom() {
    let src = [0xffffff, 0, 0, 0xff0000, 0, 0, 0, 0, 0];
    assert_eq!(sample(&src, 3, 0, 0, 50), 0x7f3f3f);
    assert_eq!(sample(&src, 3, 0, 1, 100), 0xff0000);
    assert_eq!(sample(&src, 3, 1, 1, 67), 0);
    assert_eq!(sample(&src, 3, 3, 7, 400), 0xff0000);
    assert_eq!(sample(&src, 3, 3, 3, 150), 0);
}

pub fn rect(x: i64, y: i64, w: i64, h: i64, color: i64) {
    draw(|s| {
        let left = x.max(0) as usize;
        let right = x.saturating_add(w).clamp(0, s.width as i64) as usize;
        if left >= right {
            return;
        }
        for row in y.max(0)..y.saturating_add(h).min(s.height as i64) {
            let offset = row as usize * s.width;
            s.pixels[offset + left..offset + right].fill(color as u32);
        }
    });
}

// Blur only the already painted logical pixels inside the panel. A separable
// sliding sum keeps the cost linear and independent of the blur radius.
fn blur_line(line: &mut [u32], input: &mut Vec<u32>, radius: usize) {
    input.clear();
    input.extend_from_slice(line);
    let mut sums = [0_u32; 3];
    let mut end = 0;
    let mut start = 0;
    for (i, pixel) in line.iter_mut().enumerate() {
        while end < input.len() && end <= i + radius {
            for (j, sum) in sums.iter_mut().enumerate() {
                *sum += (input[end] >> (j * 8)) & 255;
            }
            end += 1;
        }
        while start + radius < i {
            for (j, sum) in sums.iter_mut().enumerate() {
                *sum -= (input[start] >> (j * 8)) & 255;
            }
            start += 1;
        }
        let n = (end - start) as u32;
        *pixel = (sums[0] / n) | ((sums[1] / n) << 8) | ((sums[2] / n) << 16);
    }
}

fn tint_pixel(pixel: u32, tint: u32, opacity: u32) -> u32 {
    let channel = |shift: u32| {
        ((((pixel >> shift) & 255) * (255 - opacity) + ((tint >> shift) & 255) * opacity + 127)
            / 255)
            << shift
    };
    channel(0) | channel(8) | channel(16)
}

pub fn glass(x: i64, y: i64, w: i64, h: i64, tint: i64, opacity: i64, radius: i64) {
    let opacity = opacity.clamp(0, 255) as u32;
    let radius = radius.clamp(0, 32) as usize;
    if opacity == 255 {
        return rect(x, y, w, h, tint);
    }
    draw(|s| {
        let left = x.clamp(0, s.width as i64) as usize;
        let top = y.clamp(0, s.height as i64) as usize;
        let right = x.saturating_add(w).clamp(0, s.width as i64) as usize;
        let bottom = y.saturating_add(h).clamp(0, s.height as i64) as usize;
        if left >= right || top >= bottom {
            return;
        }
        let mut scratch = Vec::with_capacity((right - left).max(bottom - top));
        if radius > 0 {
            for row in top..bottom {
                let base = row * s.width;
                blur_line(
                    &mut s.pixels[base + left..base + right],
                    &mut scratch,
                    radius,
                );
            }
        }
        let mut column = Vec::with_capacity(bottom - top);
        for col in left..right {
            column.clear();
            column.extend((top..bottom).map(|row| s.pixels[row * s.width + col]));
            if radius > 0 {
                blur_line(&mut column, &mut scratch, radius);
            }
            for (row, pixel) in (top..bottom).zip(&column) {
                s.pixels[row * s.width + col] = tint_pixel(*pixel, tint as u32, opacity);
            }
        }
    });
}

pub fn text(x: i64, y: i64, width: i64, size: i64, color: i64, label: &str) {
    styled(x, y, width, size, color, label, 0)
}

pub fn mono(x: i64, y: i64, width: i64, color: i64, label: &str) {
    styled(x, y, width, 15, color, label, 1)
}

// Low bits select monospace, bold and italic. Higher bits select alignment.
fn styled_face(face: u8) -> Option<Font> {
    #[cfg(windows)]
    let path = {
        let file = [
            "segoeui", "consola", "segoeuib", "consolab", "segoeuii", "consolai", "segoeuiz",
            "consolaz",
        ][face as usize];
        PathBuf::from(std::env::var_os("WINDIR")?)
            .join("Fonts")
            .join(format!("{file}.ttf"))
    };
    #[cfg(not(windows))]
    let path = {
        let family = if face & 1 == 1 { "Mono" } else { "Sans" };
        let weight = ["Regular", "Bold", "Italic", "BoldItalic"][(face >> 1) as usize];
        let path = PathBuf::from(format!(
            "/usr/share/fonts/truetype/liberation2/Liberation{family}-{weight}.ttf"
        ));
        if path.exists() {
            path
        } else {
            let suffix = if face & 1 == 1 { "Mono" } else { "" };
            let variant = ["", "-Bold", "-Oblique", "-BoldOblique"][(face >> 1) as usize];
            PathBuf::from(format!(
                "/usr/share/fonts/truetype/dejavu/DejaVuSans{suffix}{variant}.ttf"
            ))
        }
    };
    Font::from_bytes(std::fs::read(path).ok()?, Default::default()).ok()
}

// Soft breaks use the same rounded advances as styled(). A word wider
// than the available column is split at character boundaries.
fn wrap_by(label: &str, width: i64, advance: impl Fn(char) -> i64) -> String {
    let mut output = String::new();
    for (index, paragraph) in label.split('\n').enumerate() {
        if index > 0 {
            output.push('\n');
        }
        let mut used = 0i64;
        for word in paragraph.split_whitespace() {
            let word_width = word.chars().map(&advance).sum::<i64>();
            if used > 0 {
                let gap = advance(' ');
                if used + gap + word_width > width {
                    output.push('\n');
                    used = 0;
                } else {
                    output.push(' ');
                    used += gap;
                }
            }
            for ch in word.chars() {
                let step = advance(ch);
                if used > 0 && used + step > width {
                    output.push('\n');
                    used = 0;
                }
                output.push(ch);
                used += step;
            }
        }
    }
    output
}

pub fn wrap_text(width: i64, size: i64, face: i64, label: &str) -> String {
    with_advances(size, face, |advance| wrap_by(label, width, advance))
}

pub fn text_width(size: i64, face: i64, label: &str) -> i64 {
    with_advances(size, face, |advance| {
        label
            .split('\n')
            .map(|line| line.chars().map(advance).sum::<i64>())
            .max()
            .unwrap_or(0)
    })
}

fn with_advances<T>(size: i64, face: i64, layout: impl Fn(&dyn Fn(char) -> i64) -> T) -> T {
    let size = size.clamp(1, 128);
    let face = (face & 7) as u8;
    let cell = (size * 3 + 2) / 5;
    if face & 1 == 1 {
        return layout(&|_| cell);
    }
    let measure = |base: &[Font], faces: &mut HashMap<u8, Option<Font>>| {
        let variant = if face >= 2 {
            faces
                .entry(face)
                .or_insert_with(|| styled_face(face))
                .as_ref()
        } else {
            None
        };
        layout(&|ch| {
            variant
                .filter(|font| font.has_glyph(ch))
                .or_else(|| base.iter().find(|font| font.has_glyph(ch)))
                .or_else(|| base.first())
                .map_or(cell, |font| {
                    font.metrics(ch, size as f32).advance_width.round() as i64
                })
        })
    };
    CURRENT.with_borrow_mut(|slot| {
        if let Some(s) = slot {
            return measure(&s.fonts, &mut s.faces);
        }
        thread_local! {
            static BASE: Vec<Font> = fonts().unwrap_or_default();
            static FACES: RefCell<HashMap<u8, Option<Font>>> = RefCell::new(HashMap::new());
        }
        BASE.with(|base| FACES.with_borrow_mut(|faces| measure(base, faces)))
    })
}

pub fn styled(x: i64, y: i64, width: i64, size: i64, color: i64, label: &str, style: i64) {
    draw(|s| {
        let size = size.clamp(1, 128);
        let face = (style & 7) as u8;
        let cell = if face & 1 == 1 { (size * 3 + 2) / 5 } else { 0 };
        let variant = if face >= 2 {
            s.faces
                .entry(face)
                .or_insert_with(|| styled_face(face))
                .as_ref()
        } else {
            None
        };
        let font_for = |ch: char| {
            variant
                .filter(|f| f.has_glyph(ch))
                .or_else(|| s.mono.as_ref().filter(|f| cell > 0 && f.has_glyph(ch)))
                .or_else(|| s.fonts.iter().find(|f| f.has_glyph(ch)))
                .unwrap_or(&s.fonts[0])
        };
        let mut pen = x;
        if style >= 8 {
            let mut used = 0i64;
            for ch in label.chars() {
                let advance = if cell > 0 {
                    cell
                } else {
                    font_for(ch).metrics(ch, size as f32).advance_width.round() as i64
                };
                used = used.saturating_add(advance);
                if used >= width {
                    break;
                }
            }
            let remaining = width.saturating_sub(used).max(0);
            pen = x.saturating_add(if style < 16 { remaining / 2 } else { remaining });
        }
        for ch in label.chars() {
            if s.glyphs.len() >= 1024 {
                s.glyphs.clear();
            }
            let (m, mask) = s
                .glyphs
                .entry((ch, size as u8, face))
                .or_insert_with(|| font_for(ch).rasterize(ch, size as f32));
            let advance = if cell > 0 {
                cell
            } else {
                m.advance_width.round() as i64
            };
            if pen.saturating_add(advance) > x.saturating_add(width).min(s.width as i64) {
                break;
            }
            for (i, alpha) in mask.iter().copied().enumerate() {
                let px = pen.saturating_add(m.xmin as i64 + (i % m.width) as i64);
                let py =
                    y.saturating_add(size - m.ymin as i64 - m.height as i64 + (i / m.width) as i64);
                if px < 0
                    || px < x
                    || px >= x.saturating_add(width)
                    || py < 0
                    || px >= s.width as i64
                    || py >= s.height as i64
                {
                    continue;
                }
                let dst = &mut s.pixels[py as usize * s.width + px as usize];
                let a = u32::from(alpha);
                let blend = |shift: u32| {
                    ((((color as u32 >> shift) & 255) * a + ((*dst >> shift) & 255) * (255 - a))
                        / 255)
                        << shift
                };
                *dst = blend(16) | blend(8) | blend(0);
            }
            pen = pen.saturating_add(advance);
        }
    });
}

// Keep the OS responsive while the PythRust application waits for input.
pub fn clipboard(write: bool, value: &str) -> io::Result<String> {
    CURRENT.with_borrow_mut(|slot| {
        let s = slot
            .as_mut()
            .ok_or_else(|| io::Error::other("no open surface"))?;
        if s.clipboard.is_none() {
            s.clipboard = Some(arboard::Clipboard::new().map_err(io::Error::other)?);
        }
        let board = s
            .clipboard
            .as_mut()
            .ok_or_else(|| io::Error::other("clipboard unavailable"))?;
        if write {
            board.set_text(value).map_err(io::Error::other)?;
            Ok(String::new())
        } else {
            board.get_text().map_err(io::Error::other)
        }
    })
}

pub fn present() -> io::Result<String> {
    wait(-1)
}

pub fn wait(milliseconds: i64) -> io::Result<String> {
    wait_inner(milliseconds, false, false)
}

pub fn pointer_wait(milliseconds: i64, motion: bool) -> io::Result<String> {
    wait_inner(milliseconds, true, motion)
}

fn wait_inner(milliseconds: i64, tracking: bool, motion: bool) -> io::Result<String> {
    let start = Instant::now();
    CURRENT.with_borrow_mut(|slot| {
        let s = slot
            .as_mut()
            .ok_or_else(|| io::Error::other("no open surface"))?;
        if s.saved.is_some() {
            return Err(io::Error::other("finish canvas before presenting"));
        }
        loop {
            let w = &mut s.window;
            if !w.is_open() {
                return Ok("close".into());
            }
            w.update_with_buffer(&s.pixels, s.width, s.height)
                .map_err(io::Error::other)?;
            if !w.is_open() {
                return Ok("close".into());
            }
            let physical = w.get_size();
            let (width, height) = logical_size(physical, s.scale);
            if width > 0
                && height > 0
                && width <= 8192
                && height <= 8192
                && (width, height) != (s.width, s.height)
            {
                s.width = width;
                s.height = height;
                s.pixels.resize(width * height, 0);
                return Ok(format!("resize {width} {height}"));
            }
            let active = w.is_active();
            if active != s.active {
                s.active = active;
                if !active {
                    s.down = false;
                    s.auxiliary = None;
                    return Ok("blur".into());
                }
            }
            if let Some((_, dy)) = w.get_scroll_wheel() {
                if dy != 0.0 {
                    let wheel = if dy > 0.0 { "WheelUp" } else { "WheelDown" };
                    if tracking
                        && active
                        && !w.is_key_down(Key::LeftShift)
                        && !w.is_key_down(Key::RightShift)
                    {
                        let (x, y) = pointer(
                            w.get_mouse_pos(MouseMode::Discard),
                            physical,
                            (s.width, s.height),
                        );
                        return Ok(format!("{wheel} {x} {y}"));
                    }
                    return Ok(wheel.into());
                }
            }
            let down = w.get_mouse_down(MouseButton::Left);
            if !tracking {
                s.auxiliary = None;
            } else if active && !s.down {
                let pressed = s.auxiliary.is_some();
                let button = s.auxiliary.or_else(|| {
                    [MouseButton::Middle, MouseButton::Right]
                        .into_iter()
                        .find(|&b| w.get_mouse_down(b))
                });
                if let Some(b) = button {
                    let held = w.get_mouse_down(b);
                    let point = pointer(
                        w.get_mouse_pos(MouseMode::Discard),
                        physical,
                        (s.width, s.height),
                    );
                    if !pressed || !held || point != s.pointer {
                        let prefix = if matches!(b, MouseButton::Right) {
                            "right"
                        } else {
                            "middle"
                        };
                        let action = if !held {
                            "up"
                        } else if pressed {
                            "drag"
                        } else {
                            "down"
                        };
                        s.auxiliary = held.then_some(b);
                        s.pointer = point;
                        return Ok(format!("{prefix}:{action} {} {}", point.0, point.1));
                    }
                }
            }
            let down = down && s.auxiliary.is_none();
            if motion && !down && !s.down {
                if let Ok(event) = s.keys.try_recv() {
                    return Ok(event);
                }
            }
            if down || s.down || (active && motion) {
                let point = pointer(
                    w.get_mouse_pos(MouseMode::Discard),
                    physical,
                    (s.width, s.height),
                );
                if down != s.down || point != s.pointer {
                    let kind = if !down && !s.down {
                        "move"
                    } else if down == s.down {
                        "drag"
                    } else if down {
                        "down"
                    } else {
                        "up"
                    };
                    s.pointer = point;
                    s.down = down;
                    if tracking
                        && kind == "down"
                        && (w.is_key_down(Key::LeftShift) || w.is_key_down(Key::RightShift))
                    {
                        return Ok(format!("down {} {} local", point.0, point.1));
                    }
                    if tracking
                        && kind == "down"
                        && (w.is_key_down(Key::LeftCtrl) || w.is_key_down(Key::RightCtrl))
                        && !w.is_key_down(Key::RightAlt)
                    {
                        return Ok(format!("down {} {} ctrl", point.0, point.1));
                    }
                    return Ok(format!("{kind} {} {}", point.0, point.1));
                }
            }
            if let Ok(event) = s.keys.try_recv() {
                return Ok(event);
            }
            if milliseconds >= 0 && start.elapsed() >= Duration::from_millis(milliseconds as u64) {
                return Ok("tick".into());
            }
        }
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn paragraph_breaks() {
        assert_eq!(
            super::wrap_text(36, 10, 1, "one two  three"),
            "one\ntwo\nthree"
        );
        assert_eq!(super::wrap_text(42, 10, 1, "one two"), "one two");
        assert_eq!(super::text_width(10, 1, "é魚\na  b"), 24);
        assert_eq!(super::text_width(10, 1, ""), 0);
        assert_eq!(super::wrap_text(12, 10, 1, "é魚ab\n\nc"), "é魚\nab\n\nc");
        assert_eq!(super::wrap_text(1, 10, 1, "ab"), "a\nb");
    }

    use super::*;

    #[test]
    fn resize_and_pointer_stay_in_logical_units() {
        for scale in [1, 2] {
            let physical = (1120 * scale, 720 * scale);
            assert_eq!(logical_size(physical, scale), (1120, 720));
            assert_eq!(
                pointer(
                    Some((110. * scale as f32, 50. * scale as f32)),
                    physical,
                    (1120, 720)
                ),
                (110, 50)
            );
            assert_eq!(pointer(None, physical, (1120, 720)), (-1, -1));
        }
        let resized = logical_size((1501, 911), 2);
        assert_eq!(resized, (751, 456));
        assert_eq!(
            pointer(Some((1500., 910.)), (1501, 911), resized),
            (750, 455)
        );
        assert_eq!(pointer(Some((1., 1.)), (0, 0), resized), (-1, -1));
    }

    #[test]
    fn altgr_unicode_and_shortcuts_remain_distinct() {
        let (events, rx) = mpsc::sync_channel(8);
        let mut keyboard = Keyboard {
            events,
            left_shift: false,
            right_shift: false,
            ctrl: [false; 2],
            surrogate: None,
            alt_gr: false,
        };
        keyboard.set_key_state(Key::LeftCtrl, true);
        keyboard.set_key_state(Key::RightAlt, true);
        keyboard.set_key_state(Key::Q, true);
        keyboard.add_char('@' as u32);
        keyboard.set_key_state(Key::RightAlt, false);
        keyboard.set_key_state(Key::Q, true);
        keyboard.add_char('q' as u32);
        keyboard.set_key_state(Key::LeftCtrl, false);
        keyboard.add_char('東' as u32);
        keyboard.add_char(0xd83d);
        keyboard.add_char(0xde80);
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            ["text:@", "Ctrl+Q", "text:東", "text:🚀"]
        );
    }
}

#[test]
fn glass_averages_channels_and_clips_edges() {
    let mut line = [0xff0000, 0x00ff00, 0x0000ff];
    blur_line(&mut line, &mut Vec::new(), 1);
    assert_eq!(line, [0x7f7f00, 0x555555, 0x007f7f]);
    blur_line(&mut line, &mut Vec::new(), 32);
    assert_eq!(line, [0x467146; 3]);
    assert_eq!(tint_pixel(0xff0000, 0x0000ff, 128), 0x7f0080);
    assert_eq!(tint_pixel(0xabcdef, 0xffffff, 0), 0xabcdef);
}
