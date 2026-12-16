use pixels::{Pixels, SurfaceTexture};
use std::time::{Duration, Instant};
use winit::{
    dpi::PhysicalSize,
    event::{ElementState, Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    keyboard::{KeyCode, PhysicalKey},
    window::WindowBuilder,
};

// ==========================================
// МОДУЛЬ 1: ПОИСК ИГРЫ В STEAM И РЕЕСТРЕ
// ==========================================
mod locator {
    use std::path::{Path, PathBuf};

    const GAME_DIR: &str = "Stardew Valley";

    fn content_if_valid(game_root: &Path) -> Option<PathBuf> {
        let c = game_root.join("Content");
        c.join("Maps").is_dir().then_some(c)
    }

    fn parse_library_paths(vdf: &str) -> Vec<PathBuf> {
        vdf.lines()
            .filter_map(|line| {
                let mut parts = line.trim().split('"').filter(|s| !s.trim().is_empty());
                let key = parts.next()?;
                if !key.eq_ignore_ascii_case("path") {
                    return None;
                }
                Some(PathBuf::from(parts.next()?.replace("\\\\", "\\")))
            })
            .collect()
    }

    #[cfg(windows)]
    fn steam_path_from_registry() -> Option<PathBuf> {
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let key = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(r"Software\Valve\Steam")
            .ok()?;
        let p: String = key.get_value("SteamPath").ok()?;
        Some(PathBuf::from(p))
    }

    #[cfg(not(windows))]
    fn steam_path_from_registry() -> Option<PathBuf> {
        None
    }

    pub fn find_content_dir() -> Option<PathBuf> {
        if let Ok(p) = std::env::var("STARDEW_VALLEY_DIR") {
            if let Some(c) = content_if_valid(Path::new(&p)) {
                return Some(c);
            }
        }

        for base in [r"C:\Program Files (x86)\Steam", r"C:\Program Files\Steam"] {
            let root = Path::new(base).join("steamapps").join("common").join(GAME_DIR);
            if let Some(c) = content_if_valid(&root) {
                return Some(c);
            }
        }

        if let Some(steam) = steam_path_from_registry() {
            let mut libs = vec![steam.clone()];
            if let Ok(vdf) = std::fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")) {
                libs.extend(parse_library_paths(&vdf));
            }
            for lib in libs {
                let root = lib.join("steamapps").join("common").join(GAME_DIR);
                if let Some(c) = content_if_valid(&root) {
                    return Some(c);
                }
            }
        }

        let mut candidates = vec![PathBuf::from(".")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                candidates.push(dir.to_path_buf());
            }
        }
        for dir in candidates {
            if let Some(c) = content_if_valid(&dir) {
                return Some(c);
            }
        }
        None
    }
}

// ==========================================
// МОДУЛЬ 2: ПАРСЕР XNB ФАЙЛОВ XNA/MONOGAME
// ==========================================
mod xnb {
    use byteorder::{LittleEndian, ReadBytesExt};
    use std::{fmt, io::{self, Cursor, Read}, path::Path};

    const HEADER_LEN: usize = 14;
    const FLAG_LZ4: u8 = 0x40;
    const FLAG_LZX: u8 = 0x80;

    #[derive(Debug)]
    pub enum XnbError {
        Io(io::Error),
        BadMagic,
        UnsupportedVersion(u8),
        Decompress(String),
        UnsupportedType(String),
        UnsupportedSurfaceFormat(i32),
        Truncated,
    }

    impl fmt::Display for XnbError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Io(e) => write!(f, "I/O error: {e}"),
                Self::BadMagic => write!(f, "not an XNB file"),
                Self::UnsupportedVersion(v) => write!(f, "unsupported XNB version {v}"),
                Self::Decompress(s) => write!(f, "decompression failed: {s}"),
                Self::UnsupportedType(t) => write!(f, "unsupported primary type: {t}"),
                Self::UnsupportedSurfaceFormat(s) => write!(f, "unsupported surface format {s}"),
                Self::Truncated => write!(f, "truncated XNB data"),
            }
        }
    }
    impl std::error::Error for XnbError {}
    impl From<io::Error> for XnbError {
        fn from(e: io::Error) -> Self {
            if e.kind() == io::ErrorKind::UnexpectedEof { Self::Truncated } else { Self::Io(e) }
        }
    }

    pub struct XnbTexture {
        pub width: u32,
        pub height: u32,
        pub pixels: Vec<u8>,
    }

    impl XnbTexture {
        #[inline]
        pub fn pixel(&self, x: i32, y: i32) -> Option<&[u8]> {
            if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
                return None;
            }
            let i = ((y as u32 * self.width + x as u32) * 4) as usize;
            self.pixels.get(i..i + 4)
        }
    }

    pub fn load_texture(path: &Path) -> Result<XnbTexture, XnbError> {
        let data = std::fs::read(path)?;
        parse_texture(&data)
    }

    pub fn parse_texture(file: &[u8]) -> Result<XnbTexture, XnbError> {
        if file.len() < HEADER_LEN {
            return Err(XnbError::Truncated);
        }
        if &file[0..3] != b"XNB" {
            return Err(XnbError::BadMagic);
        }
        let version = file[4];
        if version != 5 && version != 4 {
            return Err(XnbError::UnsupportedVersion(version));
        }
        let flags = file[5];
        let mut hdr = Cursor::new(&file[6..HEADER_LEN]);
        let _file_size = hdr.read_u32::<LittleEndian>()?;

        let body: Vec<u8> = if flags & (FLAG_LZX | FLAG_LZ4) != 0 {
            let decompressed_size = Cursor::new(&file[HEADER_LEN..]).read_u32::<LittleEndian>()? as usize;
            let comp = file.get(HEADER_LEN + 4..).ok_or(XnbError::Truncated)?;
            if flags & FLAG_LZ4 != 0 {
                lz4_flex::block::decompress(comp, decompressed_size)
                    .map_err(|e| XnbError::Decompress(e.to_string()))?
            } else {
                decompress_lzx(comp, decompressed_size)?
            }
        } else {
            file[HEADER_LEN..].to_vec()
        };

        read_object(&body)
    }

    fn decompress_lzx(data: &[u8], out_size: usize) -> Result<Vec<u8>, XnbError> {
        use lzxd::{Lzxd, WindowSize};
        let mut dec = Lzxd::new(WindowSize::KB64);
        let mut out = Vec::with_capacity(out_size);
        let mut pos = 0usize;

        while pos < data.len() && out.len() < out_size {
            let (frame_size, block_size);
            if data[pos] == 0xFF {
                let h = data.get(pos..pos + 5).ok_or(XnbError::Truncated)?;
                frame_size = u16::from_be_bytes([h[1], h[2]]) as usize;
                block_size = u16::from_be_bytes([h[3], h[4]]) as usize;
                pos += 5;
            } else {
                let h = data.get(pos..pos + 2).ok_or(XnbError::Truncated)?;
                frame_size = 0x8000;
                block_size = u16::from_be_bytes([h[0], h[1]]) as usize;
                pos += 2;
            }
            if block_size == 0 || frame_size == 0 {
                break;
            }
            let chunk = data.get(pos..pos + block_size).ok_or(XnbError::Truncated)?;
            pos += block_size;
            let frame = dec
                .decompress_next(chunk, frame_size)
                .map_err(|e| XnbError::Decompress(format!("{e:?}")))?;
            out.extend_from_slice(frame);
        }
        out.truncate(out_size);
        Ok(out)
    }

    fn read_7bit(c: &mut Cursor<&[u8]>) -> Result<u32, XnbError> {
        let (mut result, mut shift) = (0u32, 0);
        loop {
            let b = c.read_u8()?;
            result |= ((b & 0x7F) as u32) << shift;
            if b & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
            if shift > 35 {
                return Err(XnbError::Truncated);
            }
        }
    }

    fn read_string(c: &mut Cursor<&[u8]>) -> Result<String, XnbError> {
        let len = read_7bit(c)? as usize;
        let mut buf = vec![0u8; len];
        c.read_exact(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    fn read_object(body: &[u8]) -> Result<XnbTexture, XnbError> {
        let mut c = Cursor::new(body);
        let reader_count = read_7bit(&mut c)?;
        let mut readers = Vec::with_capacity(reader_count as usize);
        for _ in 0..reader_count {
            let name = read_string(&mut c)?;
            let _version = c.read_i32::<LittleEndian>()?;
            readers.push(name);
        }
        let _shared_count = read_7bit(&mut c)?;

        let type_id = read_7bit(&mut c)? as usize;
        let type_name = readers
            .get(type_id.wrapping_sub(1))
            .ok_or_else(|| XnbError::UnsupportedType("<null>".into()))?;
        if !type_name.starts_with("Microsoft.Xna.Framework.Content.Texture2DReader") {
            return Err(XnbError::UnsupportedType(type_name.clone()));
        }

        let surface = c.read_i32::<LittleEndian>()?;
        if surface != 0 {
            return Err(XnbError::UnsupportedSurfaceFormat(surface));
        }
        let width = c.read_u32::<LittleEndian>()?;
        let height = c.read_u32::<LittleEndian>()?;
        let _mips = c.read_u32::<LittleEndian>()?;

        let size = c.read_u32::<LittleEndian>()? as usize;
        if size != (width as usize) * (height as usize) * 4 {
            return Err(XnbError::Truncated);
        }
        let start = c.position() as usize;
        let pixels = body.get(start..start + size).ok_or(XnbError::Truncated)?.to_vec();

        Ok(XnbTexture { width, height, pixels })
    }
}

// ==========================================
// МОДУЛЬ 3: КАМЕРА С ОРИГИНАЛЬНЫМ 4X ЗУМОМ
// ==========================================
mod game {
    pub mod camera {
        pub const ZOOM: u32 = 4;

        pub struct Camera {
            pub x: f32,
            pub y: f32,
            view_w: f32,
            view_h: f32,
            world_w: f32,
            world_h: f32,
        }

        impl Camera {
            pub fn new(view_w: u32, view_h: u32, world_w: u32, world_h: u32) -> Self {
                Self {
                    x: 0.0,
                    y: 0.0,
                    view_w: view_w as f32,
                    view_h: view_h as f32,
                    world_w: world_w as f32,
                    world_h: world_h as f32,
                }
            }

            pub fn follow(&mut self, tx: f32, ty: f32) {
                const LERP: f32 = 0.15;
                let target_x = tx - self.view_w / 2.0;
                let target_y = ty - self.view_h / 2.0;
                self.x += (target_x - self.x) * LERP;
                self.y += (target_y - self.y) * LERP;
                self.x = self.x.clamp(0.0, (self.world_w - self.view_w).max(0.0));
                self.y = self.y.clamp(0.0, (self.world_h - self.view_h).max(0.0));
            }

            pub fn origin(&self) -> (i32, i32) {
                (self.x.round() as i32, self.y.round() as i32)
            }
        }
    }
}

// ==========================================
// ТОЧКА ВХОДА И ИГРОВОЙ ЦИКЛ
// ==========================================
use game::camera::{Camera, ZOOM};
use xnb::XnbTexture;

const VIEW_W: u32 = 320;
const VIEW_H: u32 = 180;
const TICK: Duration = Duration::from_nanos(16_666_667); // 60 FPS
const SPEED: f32 = 3.0;

#[derive(Default)]
struct Input {
    up: bool,
    down: bool,
    left: bool,
    right: bool,
}

fn blit(frame: &mut [u8], tex: &XnbTexture, cam_x: i32, cam_y: i32) {
    for sy in 0..VIEW_H as i32 {
        for sx in 0..VIEW_W as i32 {
            let (wx, wy) = (cam_x + sx, cam_y + sy);
            let bg: u32 = if ((wx >> 3) + (wy >> 3)) & 1 == 0 { 52 } else { 62 };
            let d = ((sy as u32 * VIEW_W + sx as u32) * 4) as usize;
            let out = &mut frame[d..d + 4];
            match tex.pixel(wx, wy) {
                Some(p) => {
                    let inv = 255 - p[3] as u32;
                    for i in 0..3 {
                        out[i] = (p[i] as u32 + bg * inv / 255).min(255) as u8;
                    }
                }
                None => out[..3].fill(20),
            }
            out[3] = 255;
        }
    }
}

fn die(msg: &str) -> ! {
    eprintln!("RaspberryVillage: {msg}");
    std::process::exit(1);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let content = locator::find_content_dir().unwrap_or_else(|| {
        die("Stardew Valley not found. Install it via Steam, or set STARDEW_VALLEY_DIR.")
    });
    println!("Content directory: {}", content.display());

    let rel = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "Maps/spring_outdoorsTileSheet.xnb".to_string());
    let candidates = [rel.as_str(), "Characters/Farmer/farmer_base.xnb"];
    let texture = candidates
        .iter()
        .find_map(|r| {
            let p = content.join(r);
            match xnb::load_texture(&p) {
                Ok(t) => {
                    println!("Loaded {} ({}x{})", p.display(), t.width, t.height);
                    Some(t)
                }
                Err(e) => {
                    eprintln!("Cannot load {}: {e}", p.display());
                    None
                }
            }
        })
        .unwrap_or_else(|| die("no loadable texture asset found"));

    let event_loop = EventLoop::new()?;
    let size = PhysicalSize::new(VIEW_W * ZOOM, VIEW_H * ZOOM);
    let window = WindowBuilder::new()
        .with_title("Raspberry Village")
        .with_inner_size(size)
        .with_resizable(false)
        .build(&event_loop)?;
    let surface = SurfaceTexture::new(size.width, size.height, &window);
    let mut pixels = Pixels::new(VIEW_W, VIEW_H, surface)?;

    let mut camera = Camera::new(VIEW_W, VIEW_H, texture.width, texture.height);
    let (mut px, mut py) = (VIEW_W as f32 / 2.0, VIEW_H as f32 / 2.0);
    let mut input = Input::default();
    let mut last = Instant::now();
    let mut acc = Duration::ZERO;

    event_loop.set_control_flow(ControlFlow::Poll);
    event_loop.run(move |event, elwt| match event {
        Event::WindowEvent { event, .. } => match event {
            WindowEvent::CloseRequested => elwt.exit(),
            WindowEvent::KeyboardInput { event: key, .. } => {
                let down = key.state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = key.physical_key {
                    match code {
                        KeyCode::ArrowUp | KeyCode::KeyW => input.up = down,
                        KeyCode::ArrowDown | KeyCode::KeyS => input.down = down,
                        KeyCode::ArrowLeft | KeyCode::KeyA => input.left = down,
                        KeyCode::ArrowRight | KeyCode::KeyD => input.right = down,
                        KeyCode::Escape if down => elwt.exit(),
                        _ => {}
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let (cx, cy) = camera.origin();
                blit(pixels.frame_mut(), &texture, cx, cy);
                if pixels.render().is_err() {
                    elwt.exit();
                }
            }
            _ => {}
        },
        Event::AboutToWait => {
            let now = Instant::now();
            acc += now - last;
            last = now;
            while acc >= TICK {
                acc -= TICK;
                let dx = input.right as i32 - input.left as i32;
                let dy = input.down as i32 - input.up as i32;
                px = (px + dx as f32 * SPEED).clamp(0.0, texture.width as f32);
                py = (py + dy as f32 * SPEED).clamp(0.0, texture.height as f32);
                camera.follow(px, py);
            }
            window.request_redraw();
            std::thread::sleep(Duration::from_millis(1));
        }
        _ => {}
    })?;
    Ok(())
}
