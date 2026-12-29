//! Native surface for PythRust.
#![forbid(unsafe_code)]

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
    width: usize,
    height: usize,
    fonts: Vec<Font>,
    mono: Option<Font>,
    down: bool,
    auxiliary: Option<MouseButton>,
    pointer: (i32, i32),
    glyphs: HashMap<(char, u8, bool), (fontdue::Metrics, Vec<u8>)>,
    clipboard: Option<arboard::Clipboard>,
    active: bool,
}

thread_local! {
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
        pixels: vec![0; width * height],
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
    CURRENT.set(None);
}

fn draw(f: impl FnOnce(&mut Surface)) {
    CURRENT.with_borrow_mut(|slot| {
        if let Some(surface) = slot.as_mut() {
            f(surface)
        }
    });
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
    paint(x, y, width, size, color, label, 0)
}

pub fn mono(x: i64, y: i64, width: i64, color: i64, label: &str) {
    paint(x, y, width, 15, color, label, 9)
}

fn paint(x: i64, y: i64, width: i64, size: i64, color: i64, label: &str, cell: i64) {
    draw(|s| {
        let size = size.clamp(1, 128);
        let mut pen = x;
        for ch in label.chars() {
            if s.glyphs.len() >= 1024 {
                s.glyphs.clear();
            }
            let (m, mask) = s
                .glyphs
                .entry((ch, size as u8, cell > 0))
                .or_insert_with(|| {
                    if cell > 0 {
                        if let Some(mono) = s.mono.as_ref().filter(|font| font.has_glyph(ch)) {
                            return mono.rasterize(ch, size as f32);
                        }
                    }
                    let font = s
                        .fonts
                        .iter()
                        .find(|f| f.has_glyph(ch))
                        .unwrap_or(&s.fonts[0]);
                    font.rasterize(ch, size as f32)
                });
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
                if px < 0 || py < 0 || px >= s.width as i64 || py >= s.height as i64 {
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
